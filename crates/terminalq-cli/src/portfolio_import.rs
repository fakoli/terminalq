//! `tq portfolio import` CLI subcommand for schema-validated live portfolio,
//! target-mix, and watchlist ingestion into the isolated `live/` SQLite store.
//!
//! All input files and flags are validated before any filesystem or database
//! writes occur. Synthetic mode is refused fail-closed with zero writes, and
//! output summaries strictly redact raw holdings symbols, quantities, and
//! monetary values.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::Serialize;
use sha2::{Digest, Sha256};
use terminalq_api::config::{AppConfig, Mode, env_home};
use terminalq_api::live_portfolio::load_live_adapters_config;
use terminalq_domain::ids::IdempotencyKey;
use terminalq_live::{
    BindingAccessMode, BoundedHttpClient, DEFAULT_FRED_FX_OBSERVATIONS_PATH, FredFxRateProvider,
    FxRateProvider, HttpClientConfig, ImportPortfolioRequest, IngestError, LIVE_PORTFOLIO_ROOM_ID,
    LivePortfolioStore, LivePortfolioStoreError, PortfolioImportReceipt, PortfolioIngestFormat,
    PortfolioIngestOptions, ValidationIssue, ingest_portfolio_file, ingest_portfolio_file_with_fx,
    ingest_target_mix_file, ingest_watchlist_file, is_supported_fx_currency, live_opt_in_from_env,
    parse_rfc4180_csv, read_bounded_utf8_file, validate_vault_ref,
};
use terminalq_store::provision::lock_store_path;
use terminalq_store::startup::{StoreOwnershipError, acquire_local_ownership};

use crate::setup;

/// Usage banner for `tq portfolio`.
pub const USAGE: &str = "\
TerminalQ live portfolio ingestion

Usage:
  tq portfolio import --file PATH [--targets PATH] [--watchlist PATH]
                      [--home PATH] [--mode live] [--idempotency-key KEY]
                      [--vault-ref REF] [--json]
  tq portfolio --help

Notes:
  - Validates local CSV or JSON holdings, optional target-mix, and optional
    watchlist files strictly before writing to the isolated live/ SQLite store.
  - Registers or refreshes an owner-scoped read-only ServiceBinding with zero
    automatic bot or room access.
  - Refuses --mode synthetic (and TERMINALQ_MODE=synthetic) with zero writes.
  - Output summaries redact raw holdings symbols, quantities, and dollar values.";

/// Parsed CLI options for `tq portfolio import`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortfolioImportArgs {
    pub file: PathBuf,
    pub targets: Option<PathBuf>,
    pub watchlist: Option<PathBuf>,
    pub home: Option<PathBuf>,
    pub mode: Option<String>,
    pub idempotency_key: Option<String>,
    pub vault_ref: Option<String>,
    pub json: bool,
}

/// Redacted read-only `ServiceBinding` summary emitted by `tq portfolio import`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServiceBindingSummary {
    pub binding_id: String,
    pub owner_principal_id: String,
    pub access_mode: BindingAccessMode,
    pub automatic_bot_access: bool,
    pub automatic_room_access: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vault_ref: Option<String>,
}

/// Redacted import summary excluding raw holdings symbols, quantities, and
/// monetary values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PortfolioImportSummary {
    pub mode: &'static str,
    pub import_id: String,
    pub room_id: String,
    pub room_revision: u64,
    pub entity_revision: u64,
    pub replayed: bool,
    pub source_format: PortfolioIngestFormat,
    pub as_of: String,
    pub currency: String,
    pub holdings_count: usize,
    pub cap_eligible_count: usize,
    pub has_target_mix: bool,
    pub watchlist_count: usize,
    pub content_sha256: String,
    pub imported_at: String,
    pub service_binding: ServiceBindingSummary,
}

/// Structured, credential-free CLI error returned by `tq portfolio import`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PortfolioImportError {
    pub exit_code: i32,
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<ValidationIssue>,
}

impl PortfolioImportError {
    fn usage(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            exit_code: 2,
            code: code.into(),
            message: redact_credentials(&message.into()),
            issues: Vec::new(),
        }
    }

    fn runtime(
        code: impl Into<String>,
        message: impl Into<String>,
        issues: Vec<ValidationIssue>,
    ) -> Self {
        Self {
            exit_code: 1,
            code: code.into(),
            message: redact_credentials(&message.into()),
            issues: issues
                .into_iter()
                .map(|mut issue| {
                    issue.field = redact_credentials(&issue.field);
                    issue.message = redact_credentials(&issue.message);
                    issue
                })
                .collect(),
        }
    }
}

#[derive(Serialize)]
struct JsonErrorEnvelope<'a> {
    ok: bool,
    error: JsonErrorBody<'a>,
}

#[derive(Serialize)]
struct JsonErrorBody<'a> {
    code: &'a str,
    message: &'a str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    issues: &'a Vec<ValidationIssue>,
}

/// Entrypoint called by `tq portfolio <args...>`. Returns process exit code.
pub fn run_cli(args: &[String]) -> i32 {
    let json_requested = args.iter().any(|arg| arg == "--json");
    let parsed = match parse_portfolio_args(args) {
        Ok(parsed) => parsed,
        Err(error) => {
            emit_error(&error, json_requested);
            return error.exit_code;
        }
    };

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let err = PortfolioImportError::runtime(
                "runtime_init_failed",
                format!("cannot start portfolio import runtime: {error}"),
                Vec::new(),
            );
            emit_error(&err, parsed.json);
            return err.exit_code;
        }
    };

    let options = PortfolioIngestOptions::default();
    let now = DateTime::<Utc>::from(std::time::SystemTime::now());
    match runtime.block_on(execute_import(&parsed, &options, now)) {
        Ok(summary) => {
            if parsed.json {
                match serde_json::to_string_pretty(&summary) {
                    Ok(rendered) => println!("{rendered}"),
                    Err(error) => {
                        let err = PortfolioImportError::runtime(
                            "serialization_failed",
                            format!("failed to serialize summary: {error}"),
                            Vec::new(),
                        );
                        emit_error(&err, true);
                        return err.exit_code;
                    }
                }
            } else {
                println!("{}", format_summary_human(&summary));
            }
            0
        }
        Err(error) => {
            emit_error(&error, parsed.json);
            error.exit_code
        }
    }
}

/// Parses `tq portfolio ...` arguments (starting after `portfolio`).
pub fn parse_portfolio_args(args: &[String]) -> Result<PortfolioImportArgs, PortfolioImportError> {
    let Some(subcommand) = args.first().map(String::as_str) else {
        return Err(PortfolioImportError::usage(
            "missing_subcommand",
            "missing portfolio subcommand; usage: tq portfolio import --file PATH [--targets PATH] [--watchlist PATH] [--home PATH] [--mode live] [--idempotency-key KEY] [--vault-ref REF] [--json]",
        ));
    };
    if subcommand != "import" {
        return Err(PortfolioImportError::usage(
            "unknown_subcommand",
            format!("unknown portfolio subcommand {subcommand:?}; expected 'import'"),
        ));
    }

    let mut file: Option<PathBuf> = None;
    let mut targets: Option<PathBuf> = None;
    let mut watchlist: Option<PathBuf> = None;
    let mut home: Option<PathBuf> = None;
    let mut mode: Option<String> = None;
    let mut idempotency_key: Option<String> = None;
    let mut vault_ref: Option<String> = None;
    let mut json = false;

    let mut index = 1;
    while index < args.len() {
        let raw = args[index].as_str();
        if raw == "--json" {
            json = true;
            index += 1;
            continue;
        }

        let (flag, inline_value) = match raw.split_once('=') {
            Some((name, val)) if name.starts_with("--") => (name, Some(val)),
            _ => (raw, None),
        };

        let next_value =
            |flag_name: &str, idx: &mut usize| -> Result<String, PortfolioImportError> {
                let value = if let Some(val) = inline_value {
                    *idx += 1;
                    val.to_owned()
                } else {
                    let Some(val) = args.get(*idx + 1) else {
                        return Err(PortfolioImportError::usage(
                            "missing_flag_value",
                            format!("missing value for {flag_name}"),
                        ));
                    };
                    *idx += 2;
                    val.clone()
                };
                if value.trim().is_empty() {
                    return Err(PortfolioImportError::usage(
                        "empty_flag_value",
                        format!("empty value for {flag_name}"),
                    ));
                }
                Ok(value)
            };

        match flag {
            "--file" => {
                if file.is_some() {
                    return Err(PortfolioImportError::usage(
                        "duplicate_flag",
                        "duplicate option --file",
                    ));
                }
                file = Some(PathBuf::from(next_value("--file", &mut index)?));
            }
            "--targets" => {
                if targets.is_some() {
                    return Err(PortfolioImportError::usage(
                        "duplicate_flag",
                        "duplicate option --targets",
                    ));
                }
                targets = Some(PathBuf::from(next_value("--targets", &mut index)?));
            }
            "--watchlist" => {
                if watchlist.is_some() {
                    return Err(PortfolioImportError::usage(
                        "duplicate_flag",
                        "duplicate option --watchlist",
                    ));
                }
                watchlist = Some(PathBuf::from(next_value("--watchlist", &mut index)?));
            }
            "--home" => {
                if home.is_some() {
                    return Err(PortfolioImportError::usage(
                        "duplicate_flag",
                        "duplicate option --home",
                    ));
                }
                home = Some(PathBuf::from(next_value("--home", &mut index)?));
            }
            "--mode" => {
                if mode.is_some() {
                    return Err(PortfolioImportError::usage(
                        "duplicate_flag",
                        "duplicate option --mode",
                    ));
                }
                mode = Some(next_value("--mode", &mut index)?);
            }
            "--idempotency-key" => {
                if idempotency_key.is_some() {
                    return Err(PortfolioImportError::usage(
                        "duplicate_flag",
                        "duplicate option --idempotency-key",
                    ));
                }
                idempotency_key = Some(next_value("--idempotency-key", &mut index)?);
            }
            "--vault-ref" => {
                if vault_ref.is_some() {
                    return Err(PortfolioImportError::usage(
                        "duplicate_flag",
                        "duplicate option --vault-ref",
                    ));
                }
                vault_ref = Some(next_value("--vault-ref", &mut index)?);
            }
            other => {
                return Err(PortfolioImportError::usage(
                    "unknown_option",
                    format!("unknown option {other:?} for 'tq portfolio import'"),
                ));
            }
        }
    }

    let Some(file) = file else {
        return Err(PortfolioImportError::usage(
            "missing_file",
            "missing required option --file PATH",
        ));
    };

    Ok(PortfolioImportArgs {
        file,
        targets,
        watchlist,
        home,
        mode,
        idempotency_key,
        vault_ref,
        json,
    })
}

/// Validates all inputs first, then atomically persists the validated portfolio
/// book into the isolated `live/` SQLite store and returns a redacted summary.
pub async fn execute_import(
    args: &PortfolioImportArgs,
    ingest_options: &PortfolioIngestOptions,
    imported_at: DateTime<Utc>,
) -> Result<PortfolioImportSummary, PortfolioImportError> {
    execute_import_with_fx(args, ingest_options, imported_at, None).await
}

/// Validates all inputs first (optionally normalizing mixed ISO 4217 currencies
/// via `fx_provider`, or via opt-in read-only FRED FX when `TERMINALQ_LIVE_OPT_IN=1`
/// and a FRED endpoint is configured), then atomically persists the validated
/// portfolio book into `live/store.sqlite3` (`TQ-105`, `TQ-132`, `D004`).
pub async fn execute_import_with_fx(
    args: &PortfolioImportArgs,
    ingest_options: &PortfolioIngestOptions,
    imported_at: DateTime<Utc>,
    fx_provider: Option<&dyn FxRateProvider>,
) -> Result<PortfolioImportSummary, PortfolioImportError> {
    // 1. Validate mode before reading files or touching any store directory.
    resolve_live_mode(args.mode.as_deref())?;

    // 2. Validate optional explicit idempotency key and vault_ref upfront so
    // malformed flags fail closed with zero filesystem writes.
    let explicit_key = match args.idempotency_key.as_deref() {
        Some(raw) => Some(IdempotencyKey::parse(raw).map_err(|err| {
            PortfolioImportError::usage(
                "invalid_idempotency_key",
                format!("invalid --idempotency-key: {err}"),
            )
        })?),
        None => None,
    };

    if let Some(vault_ref) = args.vault_ref.as_deref() {
        validate_vault_ref(vault_ref).map_err(|_| {
            PortfolioImportError::usage(
                "invalid_vault_ref",
                "invalid --vault-ref: must match OpenAPI VaultRef pattern '^vlt_[a-z0-9][a-z0-9_.-]*$' (max 128 ASCII chars, no credentials)",
            )
        })?;
    }

    let home = args.home.clone().unwrap_or_else(env_home);
    let app_config = AppConfig::new(home, Mode::Live);

    // 3. Parse and validate all local input files before touching the live store.
    let source_format = PortfolioIngestFormat::from_path(&args.file)
        .map_err(|err| map_ingest_error("portfolio", err))?;
    let mut book = match fx_provider {
        Some(provider) => ingest_portfolio_file_with_fx(&args.file, ingest_options, None, provider)
            .map_err(|err| map_ingest_error("portfolio", err))?,
        None => match ingest_portfolio_file(&args.file, ingest_options) {
            Ok(book) => book,
            Err(IngestError::ValidationFailed { issues })
                if !issues.is_empty() && issues.iter().all(|i| i.code == "mixed_currency") =>
            {
                let opt_in = live_opt_in_from_env();
                let adapters_cfg = load_live_adapters_config(&app_config, opt_in);
                if let Some(fred_base_url) = adapters_cfg.fred_base_url.as_deref() {
                    // Inspect the file's `as_of` date and referenced currencies BEFORE
                    // making any HTTP request so unsupported currencies fail closed with
                    // zero network calls and historical books fetch only the needed
                    // FRED series with `observation_end=<as_of>` (F-04).
                    let raw_text = read_bounded_utf8_file(
                        &args.file,
                        ingest_options.allowed_root.as_deref(),
                        ingest_options.max_bytes,
                    )
                    .map_err(|err| map_ingest_error("portfolio", err))?;
                    let (file_as_of, referenced_currencies) =
                        extract_portfolio_fx_inputs(source_format, &raw_text)
                            .map_err(|err| map_ingest_error("portfolio", err))?;

                    for ccy in &referenced_currencies {
                        if !is_supported_fx_currency(ccy) {
                            return Err(PortfolioImportError::runtime(
                                "unsupported_currency",
                                format!(
                                    "unsupported ISO 4217 currency for FX normalization: {ccy}"
                                ),
                                vec![ValidationIssue {
                                    field: "currency".to_owned(),
                                    row: None,
                                    code: "unsupported_currency".to_owned(),
                                    message: format!(
                                        "unsupported ISO 4217 currency for FX normalization: {ccy}"
                                    ),
                                }],
                            ));
                        }
                    }

                    let currency_refs: Vec<&str> = referenced_currencies
                        .iter()
                        .map(String::as_str)
                        .filter(|ccy| *ccy != "USD")
                        .collect();

                    let http_cfg = HttpClientConfig {
                        allow_loopback_http: adapters_cfg.allow_loopback_http
                            || fred_base_url.starts_with("http://127.0.0.1:"),
                        ..HttpClientConfig::default()
                    };
                    let http = BoundedHttpClient::new(http_cfg).map_err(|err| {
                        PortfolioImportError::runtime(
                            "fx_rate_unavailable",
                            format!("cannot initialize FRED FX client: {err}"),
                            vec![ValidationIssue {
                                field: "currency".to_owned(),
                                row: None,
                                code: "fx_rate_unavailable".to_owned(),
                                message: "live FX provider could not be initialized".to_owned(),
                            }],
                        )
                    })?;
                    let fred_provider = FredFxRateProvider::prefetch_from_http(
                        &http,
                        fred_base_url,
                        DEFAULT_FRED_FX_OBSERVATIONS_PATH,
                        None,
                        &currency_refs,
                        file_as_of.as_deref(),
                    )
                    .await
                    .map_err(|err| {
                        PortfolioImportError::runtime(
                            err.error_code(),
                            err.to_string(),
                            vec![ValidationIssue {
                                field: "currency".to_owned(),
                                row: None,
                                code: err.error_code().to_owned(),
                                message: err.to_string(),
                            }],
                        )
                    })?;
                    ingest_portfolio_file_with_fx(&args.file, ingest_options, None, &fred_provider)
                        .map_err(|err| map_ingest_error("portfolio", err))?
                } else {
                    return Err(map_ingest_error(
                        "portfolio",
                        IngestError::ValidationFailed { issues },
                    ));
                }
            }
            Err(err) => return Err(map_ingest_error("portfolio", err)),
        },
    };

    if let Some(targets_path) = args.targets.as_deref() {
        let target_mix = ingest_target_mix_file(targets_path, ingest_options)
            .map_err(|err| map_ingest_error("targets", err))?;
        book = book
            .with_target_mix(target_mix)
            .map_err(|err| map_ingest_error("targets", err))?;
    }

    if let Some(watchlist_path) = args.watchlist.as_deref() {
        let watchlist = ingest_watchlist_file(watchlist_path, ingest_options)
            .map_err(|err| map_ingest_error("watchlist", err))?;
        book = book.with_watchlist(watchlist);
    }

    let idempotency_key = match explicit_key {
        Some(key) => key,
        None => derive_cli_idempotency_key(
            source_format,
            &book.content_sha256,
            args.vault_ref.as_deref(),
        )?,
    };

    // 4. All inputs are validated. Prepare ONLY the isolated `live/` root
    // (never creating or touching `synthetic/`).
    prepare_live_root_only(&app_config).map_err(|err| {
        PortfolioImportError::runtime(
            "live_store_directory_error",
            format!("cannot prepare isolated live store directory: {err}"),
            Vec::new(),
        )
    })?;

    let store_path = app_config.store_path();
    // Acquire the cross-process provision lock via `spawn_blocking` first, then
    // local ownership lock, matching `provision_night_wire_store` lock ordering
    // so concurrent CLI or async callers never block the Tokio executor thread
    // or race on SQLite/WAL state.
    let lock_path = store_path.clone();
    let _provision_lock = tokio::task::spawn_blocking(move || lock_store_path(&lock_path))
        .await
        .map_err(|err| {
            PortfolioImportError::runtime(
                "store_lock_error",
                format!("live portfolio store lock task failed: {err}"),
                Vec::new(),
            )
        })?
        .map_err(|err| {
            PortfolioImportError::runtime(
                "store_lock_error",
                format!("cannot acquire live portfolio store lock: {err}"),
                Vec::new(),
            )
        })?;
    let _ownership_lock = acquire_local_ownership(&store_path).map_err(|err| match err {
        StoreOwnershipError::AlreadyOwned => PortfolioImportError::runtime(
            "store_locked",
            "live portfolio store is currently owned by another running TerminalQ process",
            Vec::new(),
        ),
        StoreOwnershipError::Io(io_err) => PortfolioImportError::runtime(
            "store_lock_error",
            format!("cannot acquire live portfolio store ownership: {io_err}"),
            Vec::new(),
        ),
    })?;

    let store = LivePortfolioStore::open(&store_path)
        .await
        .map_err(map_store_error)?;

    let owner_principal_id = store.owner_principal_id().clone();

    let request = ImportPortfolioRequest {
        owner_principal_id,
        idempotency_key,
        source_format,
        book,
        imported_at,
        vault_ref: args.vault_ref.clone(),
    };

    let receipt_result = store.import_book(request).await;
    store.close().await;
    drop(_ownership_lock);
    drop(_provision_lock);
    let receipt = receipt_result.map_err(map_store_error)?;

    Ok(summarize_receipt(&receipt))
}

/// Builds a strictly redacted summary from a committed import receipt.
///
/// Raw holdings symbols, names, quantities, prices, and monetary values are
/// intentionally excluded.
pub fn summarize_receipt(receipt: &PortfolioImportReceipt) -> PortfolioImportSummary {
    let holdings = &receipt.record.book.valued_portfolio.holdings;
    let cap_eligible_count = holdings.iter().filter(|h| h.cap_eligible).count();
    let watchlist_count = receipt
        .record
        .book
        .watchlist
        .as_ref()
        .map_or(0, |wl| wl.entries.len());

    PortfolioImportSummary {
        mode: Mode::Live.as_str(),
        import_id: receipt.import_id.clone(),
        room_id: LIVE_PORTFOLIO_ROOM_ID.to_owned(),
        room_revision: receipt.room_revision,
        entity_revision: receipt.entity_revision,
        replayed: receipt.replayed,
        source_format: receipt.record.source_format,
        as_of: receipt.record.book.as_of.clone(),
        currency: receipt.record.book.currency.clone(),
        holdings_count: holdings.len(),
        cap_eligible_count,
        has_target_mix: receipt.record.book.target_mix.is_some(),
        watchlist_count,
        content_sha256: receipt.record.book.content_sha256.clone(),
        imported_at: receipt.record.imported_at.clone(),
        service_binding: ServiceBindingSummary {
            binding_id: receipt.record.service_binding.binding_id.clone(),
            owner_principal_id: receipt.record.service_binding.owner_principal_id.clone(),
            access_mode: receipt.record.service_binding.access_mode,
            automatic_bot_access: receipt.record.service_binding.automatic_bot_access,
            automatic_room_access: receipt.record.service_binding.automatic_room_access,
            vault_ref: receipt.record.service_binding.vault_ref.clone(),
        },
    }
}

/// Renders the redacted summary for human-readable CLI output.
pub fn format_summary_human(summary: &PortfolioImportSummary) -> String {
    let format_str = match summary.source_format {
        PortfolioIngestFormat::Csv => "csv",
        PortfolioIngestFormat::Json => "json",
    };
    let access_str = match summary.service_binding.access_mode {
        BindingAccessMode::ReadOnly => "read_only",
    };

    let mut out = format!(
        "portfolio import complete: mode={} import_id={} room_revision={} replayed={}\n\
         book: format={} as_of={} currency={} holdings={} cap_eligible={} target_mix={} watchlist={} sha256={}\n\
         service_binding: id={} owner={} access={} automatic_bot_access={} automatic_room_access={}",
        summary.mode,
        summary.import_id,
        summary.room_revision,
        summary.replayed,
        format_str,
        summary.as_of,
        summary.currency,
        summary.holdings_count,
        summary.cap_eligible_count,
        summary.has_target_mix,
        summary.watchlist_count,
        summary.content_sha256,
        summary.service_binding.binding_id,
        summary.service_binding.owner_principal_id,
        access_str,
        summary.service_binding.automatic_bot_access,
        summary.service_binding.automatic_room_access,
    );
    if let Some(ref vault_ref) = summary.service_binding.vault_ref {
        let _ = write!(out, " vault_ref={vault_ref}");
    }
    out
}

fn extract_portfolio_fx_inputs(
    format: PortfolioIngestFormat,
    raw_text: &str,
) -> Result<(Option<String>, BTreeSet<String>), IngestError> {
    let mut as_of: Option<String> = None;
    let mut currencies = BTreeSet::new();

    match format {
        PortfolioIngestFormat::Json => {
            let value: serde_json::Value =
                serde_json::from_str(raw_text).map_err(|err| IngestError::MalformedJson {
                    message: err.to_string(),
                })?;
            if let Some(top_as_of) = value
                .get("as_of")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                as_of = Some(top_as_of.to_owned());
            }
            if let Some(top_ccy) = value
                .get("currency")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                currencies.insert(top_ccy.to_ascii_uppercase());
            }
            if let Some(holdings) = value.get("holdings").and_then(serde_json::Value::as_array) {
                for holding in holdings {
                    if let Some(ccy) = holding
                        .get("currency")
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        currencies.insert(ccy.to_ascii_uppercase());
                    }
                    if as_of.is_none() {
                        if let Some(row_as_of) = holding
                            .get("as_of")
                            .and_then(serde_json::Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            as_of = Some(row_as_of.to_owned());
                        }
                    }
                }
            }
        }
        PortfolioIngestFormat::Csv => {
            let (headers, rows) = parse_rfc4180_csv(raw_text)?;
            let ccy_idx = headers.iter().position(|h| {
                h.trim_start_matches('\u{feff}')
                    .trim()
                    .eq_ignore_ascii_case("currency")
            });
            let as_of_idx = headers.iter().position(|h| {
                h.trim_start_matches('\u{feff}')
                    .trim()
                    .eq_ignore_ascii_case("as_of")
            });
            for row in &rows {
                if let Some(idx) = ccy_idx {
                    if let Some(cell) = row.get(idx).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                        currencies.insert(cell.to_ascii_uppercase());
                    }
                }
                if as_of.is_none() {
                    if let Some(idx) = as_of_idx {
                        if let Some(cell) = row.get(idx).map(|s| s.trim()).filter(|s| !s.is_empty())
                        {
                            as_of = Some(cell.to_owned());
                        }
                    }
                }
            }
        }
    }

    Ok((as_of, currencies))
}

fn resolve_live_mode(explicit_mode: Option<&str>) -> Result<(), PortfolioImportError> {
    if let Some(raw) = explicit_mode {
        match Mode::parse(raw) {
            Ok(Mode::Live) => return Ok(()),
            Ok(Mode::Synthetic) => {
                return Err(PortfolioImportError::usage(
                    "synthetic_mode_forbidden",
                    "tq portfolio import only supports --mode live; refusing --mode synthetic (zero writes performed)",
                ));
            }
            Err(error) => {
                return Err(PortfolioImportError::usage(
                    "invalid_mode",
                    error.to_string(),
                ));
            }
        }
    }

    match std::env::var("TERMINALQ_MODE") {
        Ok(raw) => match Mode::parse(&raw) {
            Ok(Mode::Live) => Ok(()),
            Ok(Mode::Synthetic) => Err(PortfolioImportError::usage(
                "synthetic_mode_forbidden",
                "TERMINALQ_MODE=synthetic is forbidden for tq portfolio import; pass --mode live (zero writes performed)",
            )),
            Err(error) => Err(PortfolioImportError::usage(
                "invalid_mode",
                error.to_string(),
            )),
        },
        Err(std::env::VarError::NotPresent) => Ok(()),
        Err(std::env::VarError::NotUnicode(_)) => Err(PortfolioImportError::usage(
            "invalid_mode",
            "TERMINALQ_MODE is not valid UTF-8; use live",
        )),
    }
}

fn derive_cli_idempotency_key(
    source_format: PortfolioIngestFormat,
    content_sha256: &str,
    vault_ref: Option<&str>,
) -> Result<IdempotencyKey, PortfolioImportError> {
    let mut hasher = Sha256::new();
    hasher.update(b"tq-portfolio-import-v1\n");
    let fmt_tag = match source_format {
        PortfolioIngestFormat::Csv => b"csv".as_slice(),
        PortfolioIngestFormat::Json => b"json".as_slice(),
    };
    hasher.update(fmt_tag);
    hasher.update(b"\n");
    hasher.update(content_sha256.as_bytes());
    hasher.update(b"\n");
    if let Some(vref) = vault_ref {
        hasher.update(vref.as_bytes());
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(32);
    for byte in &digest[..16] {
        let _ = write!(hex, "{byte:02x}");
    }
    IdempotencyKey::parse(format!("cli-import-{hex}")).map_err(|err| {
        PortfolioImportError::runtime(
            "idempotency_key_derivation_failed",
            format!("failed to derive idempotency key: {err}"),
            Vec::new(),
        )
    })
}

/// Ensures ONLY `home` and `home/live` exist as private real directories
/// isolated from `home/synthetic` without creating or modifying synthetic state.
///
/// Pre-validates `home`, `home/live`, and `home/synthetic` (including dangling
/// symlinks) BEFORE creating or chmodding any directory.
fn prepare_live_root_only(config: &AppConfig) -> io::Result<()> {
    if !config.modes_are_isolated() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "live and synthetic state roots are not isolated",
        ));
    }

    // Fail closed BEFORE any filesystem mutation if home, live_root, or
    // synthetic_root is a symlink (including a dangling symlink) or non-dir.
    setup::reject_unsafe_dir(&config.home)?;
    setup::reject_unsafe_dir(&config.live_root)?;
    setup::reject_unsafe_dir(&config.synthetic_root)?;

    setup::create_private_dir(&config.home)?;
    setup::tighten_dir_permissions(&config.home)?;
    setup::create_private_dir(&config.live_root)?;
    setup::tighten_dir_permissions(&config.live_root)?;

    let canonical_home = fs::canonicalize(&config.home)?;
    let canonical_live = fs::canonicalize(&config.live_root)?;
    if canonical_live.parent() != Some(canonical_home.as_path()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "live state root must remain directly inside home",
        ));
    }
    match fs::symlink_metadata(&config.synthetic_root) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "synthetic state root must be a real directory, not a symlink or file",
                ));
            }
            let canonical_synthetic = fs::canonicalize(&config.synthetic_root)?;
            if canonical_synthetic == canonical_live
                || canonical_synthetic.starts_with(&canonical_live)
                || canonical_live.starts_with(&canonical_synthetic)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "live and synthetic state roots must be physically isolated directories",
                ));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    Ok(())
}

fn map_ingest_error(source_label: &str, error: IngestError) -> PortfolioImportError {
    match error {
        IngestError::ValidationFailed { issues } => PortfolioImportError::runtime(
            "validation_failed",
            format!(
                "{source_label} validation failed with {} issue(s)",
                issues.len()
            ),
            issues,
        ),
        IngestError::MalformedCsv {
            row,
            column,
            message,
        } => {
            let loc = match column {
                Some(col) => format!("row {row}, column {col}"),
                None => format!("row {row}"),
            };
            PortfolioImportError::runtime(
                "malformed_csv",
                format!("malformed {source_label} CSV at {loc}: {message}"),
                vec![ValidationIssue {
                    field: source_label.to_owned(),
                    row: Some(row),
                    code: "malformed_csv".to_owned(),
                    message,
                }],
            )
        }
        IngestError::MalformedJson { message } => PortfolioImportError::runtime(
            "malformed_json",
            format!("malformed {source_label} JSON: {message}"),
            vec![ValidationIssue {
                field: source_label.to_owned(),
                row: None,
                code: "malformed_json".to_owned(),
                message,
            }],
        ),
        IngestError::PayloadTooLarge {
            max_bytes,
            actual_bytes,
        } => PortfolioImportError::runtime(
            "payload_too_large",
            format!(
                "{source_label} file exceeds maximum allowed size of {max_bytes} bytes (got {actual_bytes} bytes)"
            ),
            Vec::new(),
        ),
        IngestError::InvalidUtf8 { message } => PortfolioImportError::runtime(
            "invalid_utf8",
            format!("{source_label} file is not valid UTF-8: {message}"),
            Vec::new(),
        ),
        IngestError::SymlinkEscape { reason, .. } => PortfolioImportError::runtime(
            "symlink_escape",
            format!("{source_label} path rejected: {reason}"),
            Vec::new(),
        ),
        IngestError::Io { reason, .. } => PortfolioImportError::runtime(
            "io_error",
            format!("failed to read {source_label} input file: {reason}"),
            Vec::new(),
        ),
        IngestError::Finance(err) => PortfolioImportError::runtime(
            "finance_error",
            format!("{source_label} financial calculation failed: {err}"),
            Vec::new(),
        ),
    }
}

fn map_store_error(error: LivePortfolioStoreError) -> PortfolioImportError {
    match error {
        LivePortfolioStoreError::SyntheticStoreForbidden => PortfolioImportError::runtime(
            "synthetic_store_forbidden",
            "refusing to open synthetic Night Wire store in live mode (no database writes performed)",
            Vec::new(),
        ),
        LivePortfolioStoreError::ImportConflict { idempotency_key } => {
            PortfolioImportError::runtime(
                "portfolio_import_conflict",
                format!(
                    "idempotency conflict (409): idempotency key {idempotency_key:?} was already used for a different portfolio import"
                ),
                Vec::new(),
            )
        }
        LivePortfolioStoreError::StaleRevision { expected, actual } => {
            PortfolioImportError::runtime(
                "stale_revision",
                format!("revision conflict (409): expected revision {expected}, actual {actual}"),
                Vec::new(),
            )
        }
        LivePortfolioStoreError::Unauthorized => PortfolioImportError::runtime(
            "unauthorized",
            "actor is not authorized to access the live portfolio store",
            Vec::new(),
        ),
        LivePortfolioStoreError::InvalidIdentifier(msg) => {
            PortfolioImportError::runtime("invalid_identifier", msg, Vec::new())
        }
        LivePortfolioStoreError::Unconfigured => PortfolioImportError::runtime(
            "unconfigured",
            "live portfolio store is unconfigured",
            Vec::new(),
        ),
        LivePortfolioStoreError::Storage(err) => PortfolioImportError::runtime(
            "storage_error",
            format!("live portfolio store storage failure: {err}"),
            Vec::new(),
        ),
        LivePortfolioStoreError::Mutation(err) => PortfolioImportError::runtime(
            "mutation_error",
            format!("live portfolio store mutation failure: {err}"),
            Vec::new(),
        ),
        LivePortfolioStoreError::CorruptState(msg) => PortfolioImportError::runtime(
            "corrupt_state",
            format!("corrupt live portfolio store state: {msg}"),
            Vec::new(),
        ),
    }
}

/// Scrubs common credential/token patterns from diagnostic text so CLI errors
/// never leak secrets accidentally present in malformed inputs.
pub fn redact_credentials(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut redact_next = false;

    for (idx, token) in input.split_whitespace().enumerate() {
        if idx > 0 {
            out.push(' ');
        }

        if redact_next {
            if is_bare_secret_prefix(token) {
                out.push_str(token);
                // Keep `redact_next = true` so the token following `Bearer`/`Basic` is scrubbed.
                continue;
            }
            out.push_str("[REDACTED]");
            redact_next = false;
            continue;
        }

        if is_secret_like_token(token) {
            out.push_str("[REDACTED]");
        } else if let Some((k, v)) = token.split_once('=') {
            if is_secret_key_name(k) && is_bare_secret_prefix(v) {
                out.push_str(token);
                redact_next = true;
            } else if is_secret_like_token(v) || (is_secret_key_name(k) && !v.is_empty()) {
                out.push_str(k);
                out.push_str("=[REDACTED]");
            } else if is_secret_key_name(k) && v.is_empty() {
                out.push_str(token);
                redact_next = true;
            } else {
                out.push_str(token);
            }
        } else if let Some((k, v)) = token.split_once(':') {
            if is_secret_key_name(k) && is_bare_secret_prefix(v) {
                out.push_str(token);
                redact_next = true;
            } else if is_secret_like_token(v)
                || (is_secret_key_name(k) && !v.is_empty() && !v.starts_with("//"))
            {
                out.push_str(k);
                out.push_str(":[REDACTED]");
            } else if is_secret_key_name(k) && v.is_empty() {
                out.push_str(token);
                redact_next = true;
            } else {
                out.push_str(token);
            }
        } else if is_bare_secret_prefix(token) {
            out.push_str(token);
            redact_next = true;
        } else {
            out.push_str(token);
        }
    }
    out
}

fn is_bare_secret_prefix(raw: &str) -> bool {
    let lower = raw
        .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .to_ascii_lowercase();
    matches!(lower.as_str(), "bearer" | "basic")
}

fn is_secret_key_name(raw: &str) -> bool {
    let lower = raw
        .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .to_ascii_lowercase();
    lower.contains("api_key")
        || lower.contains("apikey")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("passwd")
        || lower.contains("authorization")
        || lower.ends_with("_token")
        || lower == "token"
        || lower == "bearer"
}

fn is_secret_like_token(raw: &str) -> bool {
    let trimmed = raw.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | ')' | '(' | ']'));
    trimmed.starts_with("sk-")
        || trimmed.starts_with("ghp_")
        || trimmed.starts_with("gho_")
        || trimmed.starts_with("AKIA")
        || trimmed.starts_with("eyJ")
}

fn emit_error(error: &PortfolioImportError, json: bool) {
    if json {
        let envelope = JsonErrorEnvelope {
            ok: false,
            error: JsonErrorBody {
                code: &error.code,
                message: &error.message,
                issues: &error.issues,
            },
        };
        if let Ok(rendered) = serde_json::to_string(&envelope) {
            eprintln!("{rendered}");
            return;
        }
    }
    eprintln!("error: {}", error.message);
    for issue in &error.issues {
        if let Some(row) = issue.row {
            eprintln!(
                "  - [row {row}] field={} code={}: {}",
                issue.field, issue.code, issue.message
            );
        } else {
            eprintln!(
                "  - field={} code={}: {}",
                issue.field, issue.code, issue.message
            );
        }
    }
}
