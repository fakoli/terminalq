//! Local administrative CLI (`tq admin rename-owner|demo|migrate|backup|restore`) for owner names, schema
//! migration, consistent encrypted backup (`XChaCha20Poly1305` + `HKDF-SHA256`),
//! tamper verification, 14-day rolling retention pruning and fail-closed
//! journal-reconciled restoration (`terminalq-04-memory-services:T411`).
//!
//! Security boundaries:
//! - Backup master key material is accepted ONLY via [`CredentialBroker`]
//!   (`--key-vault-ref`), `stdin` (`--key-stdin`) or an inherited file
//!   descriptor (`--key-fd FD`), NEVER via CLI `argv` or global `~/.env`.
//! - All outputs and error envelopes strictly redact sensitive markers and
//!   never emit raw key material, credentials or private user content.
//! - Restoration validates schema migration compatibility and reconciles the
//!   staged store against the independent `0600` `privacy-journal.sqlite3`
//!   before activation, failing closed if a valid current journal is absent.

#![forbid(unsafe_code)]

use crate::backup::{StoreInitializationError, initialize_application_store_and_sync_ledger};
use crate::config::CliConfig;
use crate::setup;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;
use terminalq_api::config::{AppConfig, Mode};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::policy::{PolicyMode, redact_diagnostic_text};
use terminalq_runtime::credential_broker::{BrokerError, CredentialBroker, VaultRef};
use terminalq_store::STORE_SCHEMA_VERSION;
use terminalq_store::deletion_journal::{
    DEFAULT_BACKUP_RETENTION_DAYS, default_journal_path_for_store,
};
use terminalq_store::encrypted_backup::{
    BackupMasterKey, BackupPruneReport, CreateEncryptedBackupRequest, EncryptedBackupError,
    EncryptedBackupReceipt, EncryptedBackupVerificationReceipt, EncryptedRestoreReceipt,
    MAX_MASTER_KEY_BYTES, RestoreEncryptedBackupRequest, create_encrypted_backup,
    default_backup_filename, prune_encrypted_backups, restore_encrypted_backup,
    verify_encrypted_backup,
};
use terminalq_store::migrations::inspect;
use terminalq_store::startup::SEED_OWNER_PRINCIPAL_ID;

#[path = "test_bed.rs"]
mod test_bed;

/// Usage text for `tq admin`.
pub const USAGE: &str = "\
TerminalQ local administrative CLI

Usage:
  tq admin rename-owner --home PATH --mode synthetic|live
  tq admin demo catalog
  tq admin demo <load|clean> <brief|earnings|risk|all> --stage DIR
    Only a disposable, offline desk.sqlite3 copy in a private staging directory.
  tq admin migrate [--home PATH] [--mode synthetic|live] [--store PATH]
                   [--check-only] [--json]
  tq admin backup create [--home PATH] [--mode synthetic|live] [--store PATH]
                         [--dir PATH] [--output PATH]
                         [--key-vault-ref REF | --key-stdin | --key-fd FD]
                         [--owner-principal-id ID] [--retention-days N]
                         [--now RFC3339] [--json]
  tq admin backup verify --backup PATH [--home PATH] [--mode synthetic|live]
                         [--key-vault-ref REF | --key-stdin | --key-fd FD]
                         [--owner-principal-id ID] [--json]
  tq admin backup prune [--home PATH] [--mode synthetic|live] [--dir PATH]
                        [--retention-days N] [--now RFC3339] [--json]
  tq admin restore --backup PATH [--home PATH] [--mode synthetic|live]
                   [--store PATH] [--journal PATH]
                   [--key-vault-ref REF | --key-stdin | --key-fd FD]
                   [--owner-principal-id ID] [--now RFC3339] [--json]
  tq admin --help

Security notes:
  - Stop the workspace before renaming its owner. The local terminal prompts
    for the current login, new login, display name and current password.
  - Backup encryption uses XChaCha20Poly1305 AEAD with HKDF-SHA256 key derivation.
  - Supply key material via --key-vault-ref (CredentialBroker), --key-stdin, or
    --key-fd FD. Passing keys via CLI argv (--key/--passphrase/--secret) is forbidden.
  - Temporary rooms and OS-stored credentials are excluded from backups.
  - Retention pruning enforces the 14-day rolling window (1..=14 days).
  - Restore validates schema migration compatibility and reconciles against the
    independent 0600 privacy-journal.sqlite3 before activating state; missing or
    tampered journals fail closed without exposing the snapshot.";

/// Flags that are explicitly forbidden on CLI `argv` to prevent leaking key
/// material into process listings or shell histories.
const FORBIDDEN_ARGV_KEY_FLAGS: [&str; 8] = [
    "--key",
    "--master-key",
    "--backup-key",
    "--passphrase",
    "--password",
    "--secret",
    "--token",
    "--api-key",
];

/// Validated source for backup encryption/decryption master key material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupKeySource {
    /// Resolve key material from [`CredentialBroker`] using an opaque `vlt_*` handle.
    VaultRef(String),
    /// Read key material from process `stdin`.
    Stdin,
    /// Read key material from an inherited Unix file descriptor (`fd == 0 || fd >= 3`).
    Fd(u32),
}

/// Parsed `tq admin` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminCommand {
    RenameOwner(AppConfig),
    Demo(test_bed::Command),
    Migrate(AdminMigrateArgs),
    BackupCreate(AdminBackupCreateArgs),
    BackupVerify(AdminBackupVerifyArgs),
    BackupPrune(AdminBackupPruneArgs),
    Restore(AdminRestoreArgs),
}

impl AdminCommand {
    pub const fn json(&self) -> bool {
        match self {
            Self::RenameOwner(_) => false,
            Self::Demo(_) => true,
            Self::Migrate(args) => args.json,
            Self::BackupCreate(args) => args.json,
            Self::BackupVerify(args) => args.json,
            Self::BackupPrune(args) => args.json,
            Self::Restore(args) => args.json,
        }
    }
}

/// Options for `tq admin migrate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminMigrateArgs {
    pub home: Option<PathBuf>,
    pub mode: Option<String>,
    pub store: Option<PathBuf>,
    pub check_only: bool,
    pub json: bool,
}

/// Options for `tq admin backup create`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminBackupCreateArgs {
    pub home: Option<PathBuf>,
    pub mode: Option<String>,
    pub store: Option<PathBuf>,
    pub dir: Option<PathBuf>,
    pub output: Option<PathBuf>,
    pub key_source: BackupKeySource,
    pub owner_principal_id: String,
    pub retention_days: u32,
    pub now: Option<DateTime<Utc>>,
    pub json: bool,
}

/// Options for `tq admin backup verify`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminBackupVerifyArgs {
    pub backup: PathBuf,
    pub home: Option<PathBuf>,
    pub mode: Option<String>,
    pub key_source: BackupKeySource,
    pub owner_principal_id: String,
    pub json: bool,
}

/// Options for `tq admin backup prune`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminBackupPruneArgs {
    pub home: Option<PathBuf>,
    pub mode: Option<String>,
    pub dir: Option<PathBuf>,
    pub retention_days: u32,
    pub now: Option<DateTime<Utc>>,
    pub json: bool,
}

/// Options for `tq admin restore`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminRestoreArgs {
    pub backup: PathBuf,
    pub home: Option<PathBuf>,
    pub mode: Option<String>,
    pub store: Option<PathBuf>,
    pub journal: Option<PathBuf>,
    pub key_source: BackupKeySource,
    pub owner_principal_id: String,
    pub now: Option<DateTime<Utc>>,
    pub json: bool,
}

/// Summary returned by `tq admin migrate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminMigrateSummary {
    pub mode: String,
    pub store_path: PathBuf,
    pub check_only: bool,
    pub from_version: u32,
    pub to_version: u32,
    pub target_version: u32,
    pub compatible: bool,
    pub needs_migration: bool,
    pub applied_versions: Vec<u32>,
    pub preserved_owner_principals: Vec<String>,
    pub recovery_backup_path: Option<PathBuf>,
}

/// Structured output returned by [`execute_admin_with_broker`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum AdminOutput {
    RenameOwner,
    Demo { result: serde_json::Value },
    Migrate(AdminMigrateSummary),
    BackupCreate(EncryptedBackupReceipt),
    BackupVerify(EncryptedBackupVerificationReceipt),
    BackupPrune(BackupPruneReport),
    Restore(EncryptedRestoreReceipt),
}

/// Structured, credential-free CLI error returned by `tq admin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdminError {
    pub exit_code: i32,
    pub code: String,
    pub message: String,
}

impl AdminError {
    fn usage(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            exit_code: 2,
            code: code.into(),
            message: sanitize_message(&message.into()),
        }
    }

    fn runtime(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            exit_code: 1,
            code: code.into(),
            message: sanitize_message(&message.into()),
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
}

/// Entrypoint called by `tq admin <args...>`. Returns process exit code.
pub fn run_cli(args: &[String]) -> i32 {
    let json_requested = args.iter().any(|arg| arg == "--json");
    let parsed = match parse_admin_args(args) {
        Ok(cmd) => cmd,
        Err(err) => {
            emit_error(&err, json_requested);
            return err.exit_code;
        }
    };

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            let error = AdminError::runtime(
                "runtime_init_failed",
                format!("cannot start admin CLI runtime: {err}"),
            );
            emit_error(&error, parsed.json());
            return error.exit_code;
        }
    };

    let json = parsed.json();
    match runtime.block_on(execute_admin(&parsed)) {
        Ok(output) => {
            if json {
                match serde_json::to_string_pretty(&output) {
                    Ok(rendered) => println!("{rendered}"),
                    Err(err) => {
                        let error = AdminError::runtime(
                            "serialization_failed",
                            format!("failed to serialize admin output: {err}"),
                        );
                        emit_error(&error, true);
                        return error.exit_code;
                    }
                }
            } else {
                println!("{}", format_output_human(&output));
            }
            0
        }
        Err(err) => {
            emit_error(&err, json);
            err.exit_code
        }
    }
}

/// Parses `tq admin ...` arguments (starting after `admin`).
pub fn parse_admin_args(args: &[String]) -> Result<AdminCommand, AdminError> {
    // Reject any forbidden argv key flag anywhere in the argument vector first.
    for raw in args {
        let flag = raw.split_once('=').map_or(raw.as_str(), |(name, _)| name);
        if FORBIDDEN_ARGV_KEY_FLAGS.contains(&flag) {
            return Err(AdminError::usage(
                "argv_key_forbidden",
                "backup key material must never be supplied via CLI argv; use --key-vault-ref, --key-stdin, or --key-fd",
            ));
        }
    }

    let Some(subcommand) = args.first().map(String::as_str) else {
        return Err(AdminError::usage(
            "missing_subcommand",
            "missing admin subcommand. Expected rename-owner, demo, migrate, backup, or restore",
        ));
    };

    match subcommand {
        "demo" => test_bed::parse(&args[1..]).map(AdminCommand::Demo),
        "rename-owner" => parse_rename_owner_args(&args[1..]).map(AdminCommand::RenameOwner),
        "migrate" => parse_migrate_args(&args[1..]).map(AdminCommand::Migrate),
        "backup" => parse_backup_args(&args[1..]),
        "restore" => parse_restore_args(&args[1..]).map(AdminCommand::Restore),
        other => Err(AdminError::usage(
            "unknown_subcommand",
            format!(
                "unknown admin subcommand {other:?}. Expected rename-owner, demo, migrate, backup, or restore"
            ),
        )),
    }
}

fn parse_rename_owner_args(args: &[String]) -> Result<AppConfig, AdminError> {
    let usage = || {
        AdminError::usage(
            "invalid_rename_options",
            "Use tq admin rename-owner --home PATH --mode synthetic|live. Enter account details in the terminal.",
        )
    };
    let mut home = None;
    let mut mode = None;
    let mut index = 0;
    while index < args.len() {
        let (flag, value) = take_flag_value(args, &mut index).map_err(|_| usage())?;
        match flag {
            "--home" if !value.starts_with("--") => {
                set_once(&mut home, PathBuf::from(value), "--home")?
            }
            "--mode" => set_once(
                &mut mode,
                Mode::parse(&value).map_err(|_| usage())?,
                "--mode",
            )?,
            _ => return Err(usage()),
        }
    }
    Ok(AppConfig::new(
        home.ok_or_else(usage)?,
        mode.ok_or_else(usage)?,
    ))
}

fn parse_migrate_args(args: &[String]) -> Result<AdminMigrateArgs, AdminError> {
    let mut home = None;
    let mut mode = None;
    let mut store = None;
    let mut check_only = false;
    let mut json = false;
    let mut index = 0;

    while index < args.len() {
        let raw = args[index].as_str();
        if raw == "--check-only" {
            check_only = true;
            index += 1;
            continue;
        }
        if raw == "--json" {
            json = true;
            index += 1;
            continue;
        }
        let (flag, value) = take_flag_value(args, &mut index)?;
        match flag {
            "--home" => set_once(&mut home, PathBuf::from(value), "--home")?,
            "--mode" => set_once(&mut mode, value, "--mode")?,
            "--store" => set_once(&mut store, PathBuf::from(value), "--store")?,
            other => {
                return Err(AdminError::usage(
                    "unknown_option",
                    format!("unknown option {other:?} for 'tq admin migrate'"),
                ));
            }
        }
    }

    Ok(AdminMigrateArgs {
        home,
        mode,
        store,
        check_only,
        json,
    })
}

fn parse_backup_args(args: &[String]) -> Result<AdminCommand, AdminError> {
    let Some(action) = args.first().map(String::as_str) else {
        return Err(AdminError::usage(
            "missing_subcommand",
            "missing backup action; expected create, verify, or prune",
        ));
    };
    match action {
        "create" => parse_backup_create_args(&args[1..]).map(AdminCommand::BackupCreate),
        "verify" => parse_backup_verify_args(&args[1..]).map(AdminCommand::BackupVerify),
        "prune" => parse_backup_prune_args(&args[1..]).map(AdminCommand::BackupPrune),
        other => Err(AdminError::usage(
            "unknown_subcommand",
            format!("unknown backup action {other:?}; expected create, verify, or prune"),
        )),
    }
}

fn parse_backup_create_args(args: &[String]) -> Result<AdminBackupCreateArgs, AdminError> {
    let mut home = None;
    let mut mode = None;
    let mut store = None;
    let mut dir = None;
    let mut output = None;
    let mut key_source: Option<BackupKeySource> = None;
    let mut owner_principal_id: Option<String> = None;
    let mut retention_days: Option<u32> = None;
    let mut now: Option<DateTime<Utc>> = None;
    let mut json = false;
    let mut index = 0;

    while index < args.len() {
        let raw = args[index].as_str();
        if raw == "--json" {
            json = true;
            index += 1;
            continue;
        }
        if raw == "--key-stdin" {
            set_key_source(&mut key_source, BackupKeySource::Stdin)?;
            index += 1;
            continue;
        }
        let (flag, value) = take_flag_value(args, &mut index)?;
        match flag {
            "--home" => set_once(&mut home, PathBuf::from(value), "--home")?,
            "--mode" => set_once(&mut mode, value, "--mode")?,
            "--store" => set_once(&mut store, PathBuf::from(value), "--store")?,
            "--dir" => set_once(&mut dir, PathBuf::from(value), "--dir")?,
            "--output" => set_once(&mut output, PathBuf::from(value), "--output")?,
            "--key-vault-ref" => {
                VaultRef::parse(&value).map_err(|err| {
                    AdminError::usage(
                        "invalid_vault_ref",
                        format!("invalid --key-vault-ref: {err}"),
                    )
                })?;
                set_key_source(&mut key_source, BackupKeySource::VaultRef(value))?;
            }
            "--key-fd" => {
                let fd = parse_key_fd(&value)?;
                set_key_source(&mut key_source, BackupKeySource::Fd(fd))?;
            }
            "--owner-principal-id" => {
                PrincipalId::parse(&value).map_err(|err| {
                    AdminError::usage(
                        "invalid_owner_principal_id",
                        format!("invalid --owner-principal-id: {err}"),
                    )
                })?;
                set_once(&mut owner_principal_id, value, "--owner-principal-id")?;
            }
            "--retention-days" => {
                let parsed = parse_retention_days(&value)?;
                set_once(&mut retention_days, parsed, "--retention-days")?;
            }
            "--now" => {
                let parsed = parse_utc_flag("--now", &value)?;
                set_once(&mut now, parsed, "--now")?;
            }
            other => {
                return Err(AdminError::usage(
                    "unknown_option",
                    format!("unknown option {other:?} for 'tq admin backup create'"),
                ));
            }
        }
    }

    let key_source = key_source.ok_or_else(|| {
        AdminError::usage(
            "missing_key_source",
            "specify one key source: --key-vault-ref REF, --key-stdin, or --key-fd FD",
        )
    })?;

    Ok(AdminBackupCreateArgs {
        home,
        mode,
        store,
        dir,
        output,
        key_source,
        owner_principal_id: owner_principal_id
            .unwrap_or_else(|| SEED_OWNER_PRINCIPAL_ID.to_owned()),
        retention_days: retention_days.unwrap_or(DEFAULT_BACKUP_RETENTION_DAYS),
        now,
        json,
    })
}

fn parse_backup_verify_args(args: &[String]) -> Result<AdminBackupVerifyArgs, AdminError> {
    let mut backup = None;
    let mut home = None;
    let mut mode = None;
    let mut key_source: Option<BackupKeySource> = None;
    let mut owner_principal_id: Option<String> = None;
    let mut json = false;
    let mut index = 0;

    while index < args.len() {
        let raw = args[index].as_str();
        if raw == "--json" {
            json = true;
            index += 1;
            continue;
        }
        if raw == "--key-stdin" {
            set_key_source(&mut key_source, BackupKeySource::Stdin)?;
            index += 1;
            continue;
        }
        let (flag, value) = take_flag_value(args, &mut index)?;
        match flag {
            "--backup" => set_once(&mut backup, PathBuf::from(value), "--backup")?,
            "--home" => set_once(&mut home, PathBuf::from(value), "--home")?,
            "--mode" => set_once(&mut mode, value, "--mode")?,
            "--key-vault-ref" => {
                VaultRef::parse(&value).map_err(|err| {
                    AdminError::usage(
                        "invalid_vault_ref",
                        format!("invalid --key-vault-ref: {err}"),
                    )
                })?;
                set_key_source(&mut key_source, BackupKeySource::VaultRef(value))?;
            }
            "--key-fd" => {
                let fd = parse_key_fd(&value)?;
                set_key_source(&mut key_source, BackupKeySource::Fd(fd))?;
            }
            "--owner-principal-id" => {
                PrincipalId::parse(&value).map_err(|err| {
                    AdminError::usage(
                        "invalid_owner_principal_id",
                        format!("invalid --owner-principal-id: {err}"),
                    )
                })?;
                set_once(&mut owner_principal_id, value, "--owner-principal-id")?;
            }
            other => {
                return Err(AdminError::usage(
                    "unknown_option",
                    format!("unknown option {other:?} for 'tq admin backup verify'"),
                ));
            }
        }
    }

    let backup = backup.ok_or_else(|| {
        AdminError::usage("missing_backup", "missing required option --backup PATH")
    })?;
    let key_source = key_source.ok_or_else(|| {
        AdminError::usage(
            "missing_key_source",
            "specify one key source: --key-vault-ref REF, --key-stdin, or --key-fd FD",
        )
    })?;

    Ok(AdminBackupVerifyArgs {
        backup,
        home,
        mode,
        key_source,
        owner_principal_id: owner_principal_id
            .unwrap_or_else(|| SEED_OWNER_PRINCIPAL_ID.to_owned()),
        json,
    })
}

fn parse_backup_prune_args(args: &[String]) -> Result<AdminBackupPruneArgs, AdminError> {
    let mut home = None;
    let mut mode = None;
    let mut dir = None;
    let mut retention_days: Option<u32> = None;
    let mut now: Option<DateTime<Utc>> = None;
    let mut json = false;
    let mut index = 0;

    while index < args.len() {
        let raw = args[index].as_str();
        if raw == "--json" {
            json = true;
            index += 1;
            continue;
        }
        let (flag, value) = take_flag_value(args, &mut index)?;
        match flag {
            "--home" => set_once(&mut home, PathBuf::from(value), "--home")?,
            "--mode" => set_once(&mut mode, value, "--mode")?,
            "--dir" => set_once(&mut dir, PathBuf::from(value), "--dir")?,
            "--retention-days" => {
                let parsed = parse_retention_days(&value)?;
                set_once(&mut retention_days, parsed, "--retention-days")?;
            }
            "--now" => {
                let parsed = parse_utc_flag("--now", &value)?;
                set_once(&mut now, parsed, "--now")?;
            }
            other => {
                return Err(AdminError::usage(
                    "unknown_option",
                    format!("unknown option {other:?} for 'tq admin backup prune'"),
                ));
            }
        }
    }

    Ok(AdminBackupPruneArgs {
        home,
        mode,
        dir,
        retention_days: retention_days.unwrap_or(DEFAULT_BACKUP_RETENTION_DAYS),
        now,
        json,
    })
}

fn parse_restore_args(args: &[String]) -> Result<AdminRestoreArgs, AdminError> {
    let mut backup = None;
    let mut home = None;
    let mut mode = None;
    let mut store = None;
    let mut journal = None;
    let mut key_source: Option<BackupKeySource> = None;
    let mut owner_principal_id: Option<String> = None;
    let mut now: Option<DateTime<Utc>> = None;
    let mut json = false;
    let mut index = 0;

    while index < args.len() {
        let raw = args[index].as_str();
        if raw == "--json" {
            json = true;
            index += 1;
            continue;
        }
        if raw == "--key-stdin" {
            set_key_source(&mut key_source, BackupKeySource::Stdin)?;
            index += 1;
            continue;
        }
        let (flag, value) = take_flag_value(args, &mut index)?;
        match flag {
            "--backup" => set_once(&mut backup, PathBuf::from(value), "--backup")?,
            "--home" => set_once(&mut home, PathBuf::from(value), "--home")?,
            "--mode" => set_once(&mut mode, value, "--mode")?,
            "--store" => set_once(&mut store, PathBuf::from(value), "--store")?,
            "--journal" => set_once(&mut journal, PathBuf::from(value), "--journal")?,
            "--key-vault-ref" => {
                VaultRef::parse(&value).map_err(|err| {
                    AdminError::usage(
                        "invalid_vault_ref",
                        format!("invalid --key-vault-ref: {err}"),
                    )
                })?;
                set_key_source(&mut key_source, BackupKeySource::VaultRef(value))?;
            }
            "--key-fd" => {
                let fd = parse_key_fd(&value)?;
                set_key_source(&mut key_source, BackupKeySource::Fd(fd))?;
            }
            "--owner-principal-id" => {
                PrincipalId::parse(&value).map_err(|err| {
                    AdminError::usage(
                        "invalid_owner_principal_id",
                        format!("invalid --owner-principal-id: {err}"),
                    )
                })?;
                set_once(&mut owner_principal_id, value, "--owner-principal-id")?;
            }
            "--now" => {
                let parsed = parse_utc_flag("--now", &value)?;
                set_once(&mut now, parsed, "--now")?;
            }
            other => {
                return Err(AdminError::usage(
                    "unknown_option",
                    format!("unknown option {other:?} for 'tq admin restore'"),
                ));
            }
        }
    }

    let backup = backup.ok_or_else(|| {
        AdminError::usage("missing_backup", "missing required option --backup PATH")
    })?;
    let key_source = key_source.ok_or_else(|| {
        AdminError::usage(
            "missing_key_source",
            "specify one key source: --key-vault-ref REF, --key-stdin, or --key-fd FD",
        )
    })?;

    Ok(AdminRestoreArgs {
        backup,
        home,
        mode,
        store,
        journal,
        key_source,
        owner_principal_id: owner_principal_id
            .unwrap_or_else(|| SEED_OWNER_PRINCIPAL_ID.to_owned()),
        now,
        json,
    })
}

/// Executes a parsed [`AdminCommand`] using default broker resolution
/// (OS credential store in live mode, isolated synthetic vault in synthetic mode)
/// and process `stdin` / inherited file descriptors when selected.
pub async fn execute_admin(cmd: &AdminCommand) -> Result<AdminOutput, AdminError> {
    execute_admin_with_broker(cmd, None, &[]).await
}

/// Executes a parsed [`AdminCommand`] with an optional injected
/// [`CredentialBroker`] (for isolated synthetic or mock-keychain tests) and
/// optional extra credential canary markers to assert absent from backups.
pub async fn execute_admin_with_broker(
    cmd: &AdminCommand,
    broker_override: Option<&CredentialBroker>,
    extra_canary_markers: &[String],
) -> Result<AdminOutput, AdminError> {
    match cmd {
        AdminCommand::RenameOwner(config) => setup::rename_owner(config)
            .await
            .map(|()| AdminOutput::RenameOwner)
            .map_err(|message| AdminError::runtime("owner_rename_failed", message)),
        AdminCommand::Demo(command) => test_bed::run(command)
            .await
            .map(|result| AdminOutput::Demo { result }),
        AdminCommand::Migrate(args) => execute_migrate(args).await.map(AdminOutput::Migrate),
        AdminCommand::BackupCreate(args) => {
            execute_backup_create(args, broker_override, extra_canary_markers)
                .await
                .map(AdminOutput::BackupCreate)
        }
        AdminCommand::BackupVerify(args) => {
            execute_backup_verify(args, broker_override, extra_canary_markers)
                .await
                .map(AdminOutput::BackupVerify)
        }
        AdminCommand::BackupPrune(args) => execute_backup_prune(args).map(AdminOutput::BackupPrune),
        AdminCommand::Restore(args) => execute_restore(args, broker_override, extra_canary_markers)
            .await
            .map(AdminOutput::Restore),
    }
}

async fn execute_migrate(args: &AdminMigrateArgs) -> Result<AdminMigrateSummary, AdminError> {
    let cli_cfg = CliConfig::resolve_non_server(args.home.clone(), args.mode.as_deref())
        .map_err(|err| AdminError::usage("invalid_config", err.to_string()))?;
    let store_path = args
        .store
        .clone()
        .unwrap_or_else(|| cli_cfg.app.store_path());

    if args.check_only {
        validate_existing_regular_file(&store_path, "store")?;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&store_path)
                    .read_only(true)
                    .foreign_keys(true)
                    .busy_timeout(Duration::from_secs(5)),
            )
            .await
            .map_err(|err| AdminError::runtime("store_open_failed", err.to_string()))?;
        let inspected = inspect(&pool).await;
        let owners = if inspected.as_ref().is_ok_and(|s| s.version >= 1) {
            load_owners(&pool).await.unwrap_or_default()
        } else {
            Vec::new()
        };
        pool.close().await;
        let schema =
            inspected.map_err(|err| AdminError::runtime("schema_incompatible", err.to_string()))?;
        return Ok(AdminMigrateSummary {
            mode: cli_cfg.app.mode.as_str().to_owned(),
            store_path,
            check_only: true,
            from_version: schema.version,
            to_version: schema.version,
            target_version: STORE_SCHEMA_VERSION,
            compatible: true,
            needs_migration: schema.version < STORE_SCHEMA_VERSION,
            applied_versions: Vec::new(),
            preserved_owner_principals: owners,
            recovery_backup_path: None,
        });
    }

    if let Some(parent) = store_path.parent() {
        if !parent.as_os_str().is_empty() {
            prepare_target_dir(parent, cli_cfg.app.active_root())?;
        }
    }

    let (receipt, owners) = initialize_application_store_and_sync_ledger(&store_path)
        .await
        .map_err(map_init_error)?;

    Ok(AdminMigrateSummary {
        mode: cli_cfg.app.mode.as_str().to_owned(),
        store_path,
        check_only: false,
        from_version: receipt.migration.from_version,
        to_version: receipt.migration.to_version,
        target_version: STORE_SCHEMA_VERSION,
        compatible: receipt.migration.to_version == STORE_SCHEMA_VERSION,
        needs_migration: false,
        applied_versions: receipt.migration.applied_versions,
        preserved_owner_principals: owners,
        recovery_backup_path: receipt.recovery_backup.map(|r| r.path),
    })
}

async fn execute_backup_create(
    args: &AdminBackupCreateArgs,
    broker_override: Option<&CredentialBroker>,
    extra_canary_markers: &[String],
) -> Result<EncryptedBackupReceipt, AdminError> {
    let cli_cfg = CliConfig::resolve_non_server(args.home.clone(), args.mode.as_deref())
        .map_err(|err| AdminError::usage("invalid_config", err.to_string()))?;
    let policy_mode = to_policy_mode(cli_cfg.app.mode);
    let source_store = args
        .store
        .clone()
        .unwrap_or_else(|| cli_cfg.app.store_path());
    let now = args.now.unwrap_or_else(utc_now);

    let destination = match &args.output {
        Some(path) => {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    prepare_target_dir(parent, cli_cfg.app.active_root())?;
                }
            }
            path.clone()
        }
        None => {
            let backup_dir = args
                .dir
                .clone()
                .unwrap_or_else(|| cli_cfg.app.active_root().join("backups"));
            prepare_target_dir(&backup_dir, cli_cfg.app.active_root())?;
            backup_dir.join(default_backup_filename(policy_mode, now))
        }
    };

    let master_key = resolve_master_key(
        &args.key_source,
        cli_cfg.app.mode,
        &args.owner_principal_id,
        broker_override,
    )?;

    create_encrypted_backup(
        &CreateEncryptedBackupRequest {
            source_store,
            destination,
            mode: policy_mode,
            retention_days: args.retention_days,
            created_at: now,
            canary_markers: extra_canary_markers.to_vec(),
        },
        &master_key,
    )
    .await
    .map_err(map_backup_error)
}

async fn execute_backup_verify(
    args: &AdminBackupVerifyArgs,
    broker_override: Option<&CredentialBroker>,
    extra_canary_markers: &[String],
) -> Result<EncryptedBackupVerificationReceipt, AdminError> {
    let cli_cfg = CliConfig::resolve_non_server(args.home.clone(), args.mode.as_deref())
        .map_err(|err| AdminError::usage("invalid_config", err.to_string()))?;
    let master_key = resolve_master_key(
        &args.key_source,
        cli_cfg.app.mode,
        &args.owner_principal_id,
        broker_override,
    )?;

    verify_encrypted_backup(&args.backup, &master_key, extra_canary_markers)
        .await
        .map_err(map_backup_error)
}

fn execute_backup_prune(args: &AdminBackupPruneArgs) -> Result<BackupPruneReport, AdminError> {
    let cli_cfg = CliConfig::resolve_non_server(args.home.clone(), args.mode.as_deref())
        .map_err(|err| AdminError::usage("invalid_config", err.to_string()))?;
    let backup_dir = args
        .dir
        .clone()
        .unwrap_or_else(|| cli_cfg.app.active_root().join("backups"));
    let now = args.now.unwrap_or_else(utc_now);

    prune_encrypted_backups(&backup_dir, now, args.retention_days).map_err(map_backup_error)
}

async fn execute_restore(
    args: &AdminRestoreArgs,
    broker_override: Option<&CredentialBroker>,
    extra_canary_markers: &[String],
) -> Result<EncryptedRestoreReceipt, AdminError> {
    let cli_cfg = CliConfig::resolve_non_server(args.home.clone(), args.mode.as_deref())
        .map_err(|err| AdminError::usage("invalid_config", err.to_string()))?;
    let policy_mode = to_policy_mode(cli_cfg.app.mode);
    let target_store_path = args
        .store
        .clone()
        .unwrap_or_else(|| cli_cfg.app.store_path());
    let journal_path = args
        .journal
        .clone()
        .unwrap_or_else(|| default_journal_path_for_store(&target_store_path));
    let now = args.now.unwrap_or_else(utc_now);

    if let Some(parent) = target_store_path.parent() {
        if !parent.as_os_str().is_empty() {
            prepare_target_dir(parent, cli_cfg.app.active_root())?;
        }
    }

    let master_key = resolve_master_key(
        &args.key_source,
        cli_cfg.app.mode,
        &args.owner_principal_id,
        broker_override,
    )?;

    restore_encrypted_backup(
        &RestoreEncryptedBackupRequest {
            backup_path: args.backup.clone(),
            target_store_path,
            journal_path,
            mode: policy_mode,
            now,
            canary_markers: extra_canary_markers.to_vec(),
        },
        &master_key,
    )
    .await
    .map_err(map_backup_error)
}

// ============================================================================
// Key material acquisition (CredentialBroker, stdin, fd — never argv)
// ============================================================================

fn resolve_master_key(
    source: &BackupKeySource,
    mode: Mode,
    owner_principal_id: &str,
    broker_override: Option<&CredentialBroker>,
) -> Result<BackupMasterKey, AdminError> {
    match source {
        BackupKeySource::VaultRef(raw_ref) => {
            let vault_ref = VaultRef::parse(raw_ref).map_err(|err| {
                AdminError::usage("invalid_vault_ref", format!("invalid vault_ref: {err}"))
            })?;
            let owner = PrincipalId::parse(owner_principal_id).map_err(|err| {
                AdminError::usage(
                    "invalid_owner_principal_id",
                    format!("invalid owner principal: {err}"),
                )
            })?;
            let resolved = if let Some(broker) = broker_override {
                broker.resolve(&owner, &vault_ref)
            } else {
                let default_broker = match mode {
                    Mode::Live => CredentialBroker::live(),
                    Mode::Synthetic => CredentialBroker::synthetic_with_defaults(),
                };
                default_broker.resolve(&owner, &vault_ref)
            };
            let (secret, _receipt) = resolved.map_err(map_broker_error)?;
            BackupMasterKey::from_utf8_material(secret.expose_secret().to_owned())
                .map_err(map_backup_error)
        }
        BackupKeySource::Stdin => {
            let stdin = io::stdin();
            let mut locked = stdin.lock();
            read_key_from_reader(&mut locked)
        }
        BackupKeySource::Fd(fd) => read_key_from_fd(*fd),
    }
}

/// Reads bounded UTF-8 backup master key material from any [`Read`] stream.
pub fn read_key_from_reader<R: Read>(reader: &mut R) -> Result<BackupMasterKey, AdminError> {
    let max_read = (MAX_MASTER_KEY_BYTES + 16) as u64;
    let mut buf = String::new();
    reader
        .take(max_read + 1)
        .read_to_string(&mut buf)
        .map_err(|err| {
            AdminError::runtime(
                "key_read_failed",
                format!("failed to read backup key material: {err}"),
            )
        })?;
    if buf.len() as u64 > max_read {
        return Err(AdminError::usage(
            "key_too_large",
            "backup key material exceeds maximum allowed length (4096 bytes)",
        ));
    }
    BackupMasterKey::from_utf8_material(buf).map_err(map_backup_error)
}

/// Reads bounded backup master key material from an inherited file descriptor
/// without `unsafe` code using `/proc/self/fd/<fd>` (Linux) or `/dev/fd/<fd>`.
pub fn read_key_from_fd(fd: u32) -> Result<BackupMasterKey, AdminError> {
    if fd == 1 || fd == 2 {
        return Err(AdminError::usage(
            "invalid_key_fd",
            "refusing to read backup key material from stdout (fd 1) or stderr (fd 2)",
        ));
    }
    if fd == 0 {
        let stdin = io::stdin();
        let mut locked = stdin.lock();
        return read_key_from_reader(&mut locked);
    }

    #[cfg(unix)]
    {
        let candidates = [format!("/proc/self/fd/{fd}"), format!("/dev/fd/{fd}")];
        let mut last_err = None;
        for path in candidates {
            match File::open(&path) {
                Ok(mut file) => return read_key_from_reader(&mut file),
                Err(err) => last_err = Some(err),
            }
        }
        Err(AdminError::runtime(
            "key_fd_unreadable",
            format!(
                "cannot open backup key file descriptor {fd}: {}",
                last_err
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "descriptor unavailable".to_owned())
            ),
        ))
    }
    #[cfg(not(unix))]
    {
        let _ = fd;
        Err(AdminError::usage(
            "unsupported_key_fd",
            "--key-fd is only supported on Unix platforms; use --key-vault-ref or --key-stdin",
        ))
    }
}

// ============================================================================
// Formatting, argument & filesystem helpers
// ============================================================================

/// Renders a credential-free human summary for `tq admin` output.
pub fn format_output_human(output: &AdminOutput) -> String {
    match output {
        AdminOutput::RenameOwner => "Owner renamed. Start the workspace and sign in with your new username and existing password.".to_owned(),
        AdminOutput::Demo {result} => result.to_string(),
        AdminOutput::Migrate(summary) => format!(
            "admin migrate complete: mode={} check_only={} from_v{} to_v{} target_v{} compatible={} applied={:?} owners={}",
            summary.mode,
            summary.check_only,
            summary.from_version,
            summary.to_version,
            summary.target_version,
            summary.compatible,
            summary.applied_versions,
            summary.preserved_owner_principals.len(),
        ),
        AdminOutput::BackupCreate(r) => format!(
            "admin backup create complete: backup_id={} mode={} aead={} kdf={} schema_v{} bytes={} excluded_temp_rooms={} expires_at={} verified={} path={}",
            r.backup_id,
            r.mode,
            r.aead,
            r.kdf,
            r.schema_version,
            r.archive_bytes,
            r.excluded_temporary_rooms,
            r.expires_at,
            r.verified,
            r.path.display(),
        ),
        AdminOutput::BackupVerify(v) => format!(
            "admin backup verify ok: backup_id={} mode={} aead={} kdf={} schema_v{} sqlite_ok={} temp_rooms_excluded={} canary_free={}",
            v.backup_id,
            v.mode,
            v.aead,
            v.kdf,
            v.schema_version,
            v.sqlite_integrity_ok,
            v.temporary_rooms_excluded_ok,
            v.credential_canary_free,
        ),
        AdminOutput::BackupPrune(p) => format!(
            "admin backup prune complete: retention_days={} pruned={} retained={} dir={}",
            p.retention_days,
            p.pruned_count,
            p.retained_count,
            p.directory.display(),
        ),
        AdminOutput::Restore(r) => format!(
            "admin restore complete: backup_id={} mode={} schema=v{}->v{} owners={} memories_scrubbed={} temp_rooms_purged={} bindings_revoked={} bot_grants_revoked={} room_grants_revoked={} elapsed_ms={} within_sla={}",
            r.backup_id,
            r.mode,
            r.source_schema_version,
            r.restored_schema_version,
            r.preserved_owner_principals.len(),
            r.reconciliation.memories_scrubbed,
            r.reconciliation.temporary_rooms_purged,
            r.reconciliation.service_bindings_revoked,
            r.reconciliation.bot_grants_revoked,
            r.reconciliation.room_grants_revoked,
            r.elapsed_ms,
            r.within_restore_sla,
        ),
    }
}

fn take_flag_value<'a>(
    args: &'a [String],
    index: &mut usize,
) -> Result<(&'a str, String), AdminError> {
    let raw = args[*index].as_str();
    let (flag, inline_value) = match raw.split_once('=') {
        Some((name, val)) if name.starts_with("--") => (name, Some(val)),
        _ => (raw, None),
    };
    let value = if let Some(val) = inline_value {
        *index += 1;
        val.to_owned()
    } else {
        let Some(val) = args.get(*index + 1) else {
            return Err(AdminError::usage(
                "missing_flag_value",
                format!("missing value for {flag}"),
            ));
        };
        *index += 2;
        val.clone()
    };
    if value.trim().is_empty() {
        return Err(AdminError::usage(
            "empty_flag_value",
            format!("empty value for {flag}"),
        ));
    }
    Ok((flag, value))
}

fn set_once<T>(slot: &mut Option<T>, value: T, flag: &'static str) -> Result<(), AdminError> {
    if slot.is_some() {
        return Err(AdminError::usage(
            "duplicate_flag",
            format!("duplicate option {flag}"),
        ));
    }
    *slot = Some(value);
    Ok(())
}

fn set_key_source(
    slot: &mut Option<BackupKeySource>,
    source: BackupKeySource,
) -> Result<(), AdminError> {
    if slot.is_some() {
        return Err(AdminError::usage(
            "conflicting_key_sources",
            "specify at most one key source (--key-vault-ref, --key-stdin, or --key-fd)",
        ));
    }
    *slot = Some(source);
    Ok(())
}

fn parse_key_fd(raw: &str) -> Result<u32, AdminError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AdminError::usage(
            "invalid_key_fd",
            format!("invalid --key-fd {raw:?}; expected a non-negative integer file descriptor"),
        ));
    }
    let fd = trimmed.parse::<u32>().map_err(|_| {
        AdminError::usage(
            "invalid_key_fd",
            format!("invalid --key-fd {raw:?}; file descriptor out of range"),
        )
    })?;
    if fd == 1 || fd == 2 {
        return Err(AdminError::usage(
            "invalid_key_fd",
            "refusing --key-fd 1 (stdout) or 2 (stderr)",
        ));
    }
    Ok(fd)
}

fn parse_retention_days(raw: &str) -> Result<u32, AdminError> {
    let days = raw.trim().parse::<u32>().map_err(|_| {
        AdminError::usage(
            "invalid_retention_days",
            format!("invalid --retention-days {raw:?}; expected integer 1..={DEFAULT_BACKUP_RETENTION_DAYS}"),
        )
    })?;
    if days == 0 || days > DEFAULT_BACKUP_RETENTION_DAYS {
        return Err(AdminError::usage(
            "invalid_retention_days",
            format!("--retention-days must be between 1 and {DEFAULT_BACKUP_RETENTION_DAYS} days"),
        ));
    }
    Ok(days)
}

fn parse_utc_flag(flag: &'static str, raw: &str) -> Result<DateTime<Utc>, AdminError> {
    if !raw.ends_with('Z') {
        return Err(AdminError::usage(
            "invalid_timestamp",
            format!("{flag} must be an RFC 3339 UTC timestamp ending in Z"),
        ));
    }
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|_| {
            AdminError::usage(
                "invalid_timestamp",
                format!("{flag} must be a valid RFC 3339 UTC timestamp"),
            )
        })
}

fn to_policy_mode(mode: Mode) -> PolicyMode {
    match mode {
        Mode::Synthetic => PolicyMode::Synthetic,
        Mode::Live => PolicyMode::Live,
    }
}

fn utc_now() -> DateTime<Utc> {
    DateTime::<Utc>::from(std::time::SystemTime::now())
}

fn is_within_managed_root(path: &Path, managed_root: &Path) -> bool {
    let Ok(canon_path) = fs::canonicalize(path) else {
        return false;
    };
    let Ok(canon_root) = fs::canonicalize(managed_root) else {
        return false;
    };
    canon_path == canon_root || canon_path.starts_with(&canon_root)
}

/// Prepares a target directory for `tq admin` operations without mutating permissions on
/// pre-existing external parent directories (`TQ-133`).
///
/// - If `path` already exists: verifies it is a real non-symlink directory, and only
///   tightens permissions to `0700` when `path` resides inside `managed_root`.
/// - If `path` does not exist yet: creates the missing directory with `0700` and tightens
///   only the newly created leaf directory, never its pre-existing ancestors.
fn prepare_target_dir(path: &Path, managed_root: &Path) -> Result<(), AdminError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(AdminError::runtime(
                    "unsafe_path",
                    "target directory must be a real directory, not a symlink or file".to_owned(),
                ));
            }
            if is_within_managed_root(path, managed_root) {
                setup::tighten_dir_permissions(path).map_err(|err| {
                    AdminError::runtime(
                        "directory_permissions_failed",
                        format!("cannot tighten private directory permissions: {err}"),
                    )
                })?;
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            setup::create_private_dir(path).map_err(|err| {
                AdminError::runtime(
                    "directory_prepare_failed",
                    format!("cannot prepare private directory: {err}"),
                )
            })?;
            setup::tighten_dir_permissions(path).map_err(|err| {
                AdminError::runtime(
                    "directory_permissions_failed",
                    format!("cannot tighten private directory permissions: {err}"),
                )
            })
        }
        Err(err) => Err(AdminError::runtime(
            "directory_prepare_failed",
            format!("cannot inspect target directory: {err}"),
        )),
    }
}

fn validate_existing_regular_file(path: &Path, label: &str) -> Result<(), AdminError> {
    let meta = fs::symlink_metadata(path).map_err(|err| {
        AdminError::runtime(
            "missing_store",
            format!("{label} is missing or inaccessible: {err}"),
        )
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(AdminError::runtime(
            "unsafe_path",
            format!("{label} must be a regular file, not a symlink or directory"),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(AdminError::runtime(
                "unsafe_path",
                format!("{label} must have exactly one hard link"),
            ));
        }
    }
    Ok(())
}

async fn load_owners(pool: &sqlx::SqlitePool) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT id FROM principals WHERE kind = 'human' ORDER BY id ASC")
        .fetch_all(pool)
        .await
}

fn map_broker_error(err: BrokerError) -> AdminError {
    let code = match &err {
        BrokerError::StoreUnavailable { .. } => "credential_store_unavailable",
        BrokerError::NotFound { .. } => "backup_key_not_found",
        BrokerError::BindingRevoked { .. } => "backup_key_revoked",
        BrokerError::CrossPrincipalAccessDenied { .. }
        | BrokerError::CrossPrincipalBindingAccessDenied { .. } => "credential_access_denied",
        _ => "credential_broker_error",
    };
    AdminError::runtime(code, err.to_string())
}

fn map_init_error(err: StoreInitializationError) -> AdminError {
    match err {
        StoreInitializationError::Backup(b) => AdminError::runtime("migrate_failed", b.to_string()),
        StoreInitializationError::MigrationRecovered { .. } => {
            AdminError::runtime("migration_recovered_after_failure", err.to_string())
        }
        StoreInitializationError::MigrationRecoveryFailed { .. } => {
            AdminError::runtime("migration_recovery_failed", err.to_string())
        }
    }
}

fn map_backup_error(err: EncryptedBackupError) -> AdminError {
    let code = match &err {
        EncryptedBackupError::InvalidKeyMaterial(_) => "invalid_key_material",
        EncryptedBackupError::InvalidRetentionDays(_) => "invalid_retention_days",
        EncryptedBackupError::UnsafePath(_) => "unsafe_path",
        EncryptedBackupError::InsecurePermissions(_) => "insecure_permissions",
        EncryptedBackupError::MalformedArchive(_) => "malformed_archive",
        EncryptedBackupError::AuthenticationFailed => "authentication_failed",
        EncryptedBackupError::IntegrityMismatch(_) => "integrity_mismatch",
        EncryptedBackupError::ModeMismatch { .. } => "mode_mismatch",
        EncryptedBackupError::CredentialLeakDetected(_) => "credential_leak_detected",
        EncryptedBackupError::TemporaryRoomLeakDetected(_) => "temporary_room_leak_detected",
        EncryptedBackupError::MissingPrivacyJournal(_) => "missing_privacy_journal",
        EncryptedBackupError::UntrustworthyPrivacyJournal(_) => "untrustworthy_privacy_journal",
        EncryptedBackupError::ResurrectionDetected(_) => "resurrection_detected",
        EncryptedBackupError::StoreLocked(_) => "store_locked",
        EncryptedBackupError::Schema(_) => "schema_incompatible",
        EncryptedBackupError::Journal(_) => "privacy_journal_error",
        EncryptedBackupError::Sqlite(_) => "sqlite_error",
        EncryptedBackupError::Io(_) => "io_error",
    };
    AdminError::runtime(code, err.to_string())
}

fn sanitize_message(raw: &str) -> String {
    redact_diagnostic_text(raw)
}

fn emit_error(error: &AdminError, json: bool) {
    if json {
        let envelope = JsonErrorEnvelope {
            ok: false,
            error: JsonErrorBody {
                code: &error.code,
                message: &error.message,
            },
        };
        if let Ok(rendered) = serde_json::to_string_pretty(&envelope) {
            eprintln!("{rendered}");
            return;
        }
    }
    eprintln!("error [{}]: {}", error.code, error.message);
}
