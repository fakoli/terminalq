//! Initial read-only tool suite (`document_retrieve`, `portfolio_inspect`,
//! `deterministic_calculate`), injectable read-only provider seams and
//! schema-validated fail-closed execution dispatch.
//!
//! Every tool in this module is strictly read-only or pure deterministic
//! calculation: zero state-changing writes, zero brokerage/money movement and
//! zero direct network or filesystem mutation.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use terminalq_domain::approval::CanonicalArgsDigest;
use terminalq_domain::bot::{ToolId, ToolVersion};
use terminalq_domain::bot_run::BotRunId;
use terminalq_domain::identity::Principal;
use terminalq_domain::policy::ServiceScope;
use terminalq_finance::{
    DEMO_MEGACAP_SYMBOLS, FinanceError, HoldingInput, RiskBand, TargetMix, compute_megacap_cluster,
    compute_portfolio_drift, demo_holdings, evaluate_cap_policy, format_approx_usd_50,
    round_move_dollars_50, value_portfolio,
};

use crate::harness::synthetic::sha256_canonical_json;
use crate::tools::evidence::{
    CacheStatus, CalculationId, CalculationLineage, ConfidenceInfo, EvidenceEnvelope, EvidenceId,
    EvidenceSourceKind, EvidenceValidationError, EvidenceVisibility, ExecutionMode,
    SourceReference, ToolCallId,
};
use crate::tools::manifest::{
    ManifestDispatchError, ManifestRegistryError, SchemaValidationError, ToolEffectClass,
    ToolManifest, ToolManifestKey, ToolManifestRegistry, ToolManifestSpec, ToolResourceLimits,
    validate_canonical_utc_timestamp,
};

/// Canonical tool identifier for read-only document retrieval.
pub const TOOL_ID_DOCUMENT_RETRIEVE: &str = "document_retrieve";

/// Canonical tool identifier for read-only portfolio inspection.
pub const TOOL_ID_PORTFOLIO_INSPECT: &str = "portfolio_inspect";

/// Canonical tool identifier for pure deterministic financial calculations.
pub const TOOL_ID_DETERMINISTIC_CALCULATE: &str = "deterministic_calculate";

/// Initial semantic version of the built-in read-only tool suite.
pub const INITIAL_READONLY_TOOL_VERSION: &str = "1.0.0";

/// Default local destinations allowed for the initial v1 read-only tool suite.
pub const DEFAULT_LOCAL_TOOL_DESTINATIONS: &[&str] = &["local_anvil", "synthetic"];

/// Maximum documents returned per `document_retrieve` call.
pub const DEFAULT_DOCUMENT_MAX_RESULTS: usize = 5;

/// Envelope-level execution request passed to [`ReadOnlyToolSuite::execute`].
#[derive(Debug, Clone, PartialEq)]
pub struct ToolInvocationRequest {
    pub call_id: ToolCallId,
    pub evidence_id: EvidenceId,
    pub run_id: BotRunId,
    pub tool_id: ToolId,
    pub tool_version: ToolVersion,
    pub execution_mode: ExecutionMode,
    pub retrieved_at: String,
    pub input: Value,
}

/// Errors returned by injected read-only data providers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolProviderError {
    NotFound { resource: String },
    Unavailable { reason: String },
    InvalidData { reason: String },
}

impl fmt::Display for ToolProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { resource } => write!(f, "requested resource not found: {resource}"),
            Self::Unavailable { reason } => write!(f, "read-only provider unavailable: {reason}"),
            Self::InvalidData { reason } => {
                write!(f, "read-only provider returned invalid data: {reason}")
            }
        }
    }
}

impl std::error::Error for ToolProviderError {}

/// Fail-closed errors returned when executing a tool through [`ReadOnlyToolSuite`].
#[derive(Debug, Clone, PartialEq)]
pub enum ToolExecutionError {
    ManifestDenied(ManifestDispatchError),
    MissingHandler {
        key: ToolManifestKey,
    },
    InvalidTimestamp {
        reason: String,
    },
    InputSchemaViolation {
        key: ToolManifestKey,
        error: SchemaValidationError,
    },
    OutputSchemaViolation {
        key: ToolManifestKey,
        error: SchemaValidationError,
    },
    OutputLimitExceeded {
        key: ToolManifestKey,
        actual_bytes: usize,
        max_bytes: usize,
    },
    ProviderFailed {
        tool_id: ToolId,
        error: ToolProviderError,
    },
    CalculationFailed {
        operation: String,
        reason: String,
    },
    EnvelopeInvalid {
        key: ToolManifestKey,
        reason: String,
    },
}

impl From<ManifestDispatchError> for ToolExecutionError {
    fn from(value: ManifestDispatchError) -> Self {
        Self::ManifestDenied(value)
    }
}

impl fmt::Display for ToolExecutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ManifestDenied(err) => write!(f, "manifest dispatch denied: {err}"),
            Self::MissingHandler { key } => {
                write!(f, "no read-only tool handler is bound for {key}")
            }
            Self::InvalidTimestamp { reason } => {
                write!(f, "invalid invocation timestamp: {reason}")
            }
            Self::InputSchemaViolation { key, error } => {
                write!(f, "input schema validation failed for {key}: {error}")
            }
            Self::OutputSchemaViolation { key, error } => {
                write!(f, "output schema validation failed for {key}: {error}")
            }
            Self::OutputLimitExceeded {
                key,
                actual_bytes,
                max_bytes,
            } => write!(
                f,
                "tool {key} output size ({actual_bytes} bytes) exceeds manifest limit ({max_bytes} bytes)"
            ),
            Self::ProviderFailed { tool_id, error } => {
                write!(f, "read-only provider failed for {tool_id}: {error}")
            }
            Self::CalculationFailed { operation, reason } => {
                write!(
                    f,
                    "deterministic calculation '{operation}' failed: {reason}"
                )
            }
            Self::EnvelopeInvalid { key, reason } => {
                write!(f, "evidence envelope integrity failed for {key}: {reason}")
            }
        }
    }
}

impl std::error::Error for ToolExecutionError {}

/// Uniform strictly read-only tool implementation trait (`&self` only).
pub trait ToolHandler: Send + Sync {
    fn execute(
        &self,
        manifest: &ToolManifest,
        request: &ToolInvocationRequest,
    ) -> Result<EvidenceEnvelope, ToolExecutionError>;
}

// ---------------------------------------------------------------------------
// Document Retrieve: injectable read-only provider seam + tool implementation
// ---------------------------------------------------------------------------

/// Read-only query issued by `document_retrieve`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentRetrieveQuery {
    pub document_id: Option<String>,
    pub query: Option<String>,
    pub max_results: usize,
    pub include_excerpt: bool,
}

/// Immutable read-only document metadata and excerpt returned by a provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentRecord {
    pub document_id: String,
    pub title: String,
    pub source_name: String,
    pub source_kind: EvidenceSourceKind,
    pub locator: String,
    pub excerpt: String,
    pub content_digest: CanonicalArgsDigest,
    pub observation_time: String,
    pub visibility: EvidenceVisibility,
    pub revoked: bool,
}

impl DocumentRecord {
    /// Computes a deterministic SHA-256 digest of a document excerpt.
    pub fn digest_excerpt(excerpt: &str) -> CanonicalArgsDigest {
        CanonicalArgsDigest::parse(sha256_canonical_json(&Value::String(excerpt.to_owned())))
            .expect("sha256_canonical_json always produces 64 lowercase hex characters")
    }
}

/// Read-only result returned by [`DocumentRetrieveProvider::retrieve`].
#[derive(Debug, Clone, PartialEq)]
pub struct DocumentRetrieveProviderOutput {
    pub documents: Vec<DocumentRecord>,
    pub total_matched: usize,
    pub truncated: bool,
    pub cache_status: CacheStatus,
    pub default_visibility: EvidenceVisibility,
    pub warnings: Vec<String>,
    pub confidence: Option<ConfidenceInfo>,
}

/// Injectable strictly read-only document retrieval seam (`&self` only).
pub trait DocumentRetrieveProvider: Send + Sync {
    fn retrieve(
        &self,
        query: &DocumentRetrieveQuery,
    ) -> Result<DocumentRetrieveProviderOutput, ToolProviderError>;
}

/// Immutable in-memory read-only document store for deterministic synthetic
/// execution and unit/integration testing.
#[derive(Debug, Clone)]
pub struct InMemoryDocumentProvider {
    records: BTreeMap<String, DocumentRecord>,
    cache_status: CacheStatus,
    default_visibility: EvidenceVisibility,
}

impl InMemoryDocumentProvider {
    pub fn new(
        records: impl IntoIterator<Item = DocumentRecord>,
        cache_status: CacheStatus,
        default_visibility: EvidenceVisibility,
    ) -> Self {
        let mut map = BTreeMap::new();
        for record in records {
            map.insert(record.document_id.clone(), record);
        }
        Self {
            records: map,
            cache_status,
            default_visibility,
        }
    }

    /// Read-only snapshot count for verifying zero state mutation in tests.
    pub fn record_count(&self) -> usize {
        self.records.len()
    }
}

impl DocumentRetrieveProvider for InMemoryDocumentProvider {
    fn retrieve(
        &self,
        query: &DocumentRetrieveQuery,
    ) -> Result<DocumentRetrieveProviderOutput, ToolProviderError> {
        let mut warnings = Vec::new();
        let mut matched: Vec<DocumentRecord> = Vec::new();

        if let Some(doc_id) = &query.document_id {
            if let Some(record) = self.records.get(doc_id) {
                if record.revoked
                    || record.visibility == EvidenceVisibility::RedactedAfterRevocation
                {
                    warnings.push(format!(
                        "requested document '{doc_id}' was revoked and withheld"
                    ));
                } else {
                    let query_matches = query.query.as_ref().is_none_or(|search| {
                        let needle = search.to_ascii_lowercase();
                        record.document_id.to_ascii_lowercase().contains(&needle)
                            || record.title.to_ascii_lowercase().contains(&needle)
                            || record.excerpt.to_ascii_lowercase().contains(&needle)
                    });
                    if query_matches {
                        matched.push(record.clone());
                    }
                }
            }
        } else if let Some(search) = &query.query {
            let needle = search.to_ascii_lowercase();
            for record in self.records.values() {
                if record.revoked
                    || record.visibility == EvidenceVisibility::RedactedAfterRevocation
                {
                    continue;
                }
                if record.document_id.to_ascii_lowercase().contains(&needle)
                    || record.title.to_ascii_lowercase().contains(&needle)
                    || record.excerpt.to_ascii_lowercase().contains(&needle)
                {
                    matched.push(record.clone());
                }
            }
        }

        let total_matched = matched.len();
        let truncated = total_matched > query.max_results;
        matched.truncate(query.max_results);

        Ok(DocumentRetrieveProviderOutput {
            documents: matched,
            total_matched,
            truncated,
            cache_status: self.cache_status,
            default_visibility: self.default_visibility,
            warnings,
            confidence: None,
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DocumentRetrieveInput {
    document_id: Option<String>,
    query: Option<String>,
    max_results: Option<usize>,
    include_excerpt: Option<bool>,
}

/// Built-in read-only `document_retrieve` tool handler.
pub struct DocumentRetrieveTool {
    provider: Arc<dyn DocumentRetrieveProvider>,
}

impl DocumentRetrieveTool {
    pub fn new(provider: Arc<dyn DocumentRetrieveProvider>) -> Self {
        Self { provider }
    }
}

impl ToolHandler for DocumentRetrieveTool {
    fn execute(
        &self,
        manifest: &ToolManifest,
        request: &ToolInvocationRequest,
    ) -> Result<EvidenceEnvelope, ToolExecutionError> {
        let parsed: DocumentRetrieveInput =
            serde_json::from_value(request.input.clone()).map_err(|err| {
                ToolExecutionError::InputSchemaViolation {
                    key: manifest.key(),
                    error: SchemaValidationError::new("$", err.to_string()),
                }
            })?;

        if parsed
            .document_id
            .as_deref()
            .is_some_and(|id| id.trim().is_empty())
        {
            return Err(ToolExecutionError::InputSchemaViolation {
                key: manifest.key(),
                error: SchemaValidationError::new("$.document_id", "must not be blank"),
            });
        }
        if parsed.query.as_deref().is_some_and(|q| q.trim().is_empty()) {
            return Err(ToolExecutionError::InputSchemaViolation {
                key: manifest.key(),
                error: SchemaValidationError::new("$.query", "must not be blank"),
            });
        }

        let query = DocumentRetrieveQuery {
            document_id: parsed.document_id,
            query: parsed.query,
            max_results: parsed.max_results.unwrap_or(DEFAULT_DOCUMENT_MAX_RESULTS),
            include_excerpt: parsed.include_excerpt.unwrap_or(true),
        };

        let result =
            self.provider
                .retrieve(&query)
                .map_err(|error| ToolExecutionError::ProviderFailed {
                    tool_id: manifest.tool_id().clone(),
                    error,
                })?;

        let mut warnings = result.warnings;
        let mut source_refs = Vec::new();
        let mut rendered_docs = Vec::new();
        let mut earliest_observation: Option<(chrono::DateTime<chrono::Utc>, String)> = None;
        let mut combined_visibility: Option<EvidenceVisibility> = None;
        let mut withheld_revoked_count: usize = 0;

        for doc in result.documents {
            if doc.revoked || doc.visibility == EvidenceVisibility::RedactedAfterRevocation {
                withheld_revoked_count += 1;
                warnings.push(format!(
                    "withheld revoked document '{}' from read-only output",
                    doc.document_id
                ));
                continue;
            }
            let obs_dt =
                validate_canonical_utc_timestamp(&doc.observation_time).map_err(|reason| {
                    ToolExecutionError::ProviderFailed {
                        tool_id: manifest.tool_id().clone(),
                        error: ToolProviderError::InvalidData { reason },
                    }
                })?;
            match &earliest_observation {
                Some((current, _)) if obs_dt >= *current => {}
                _ => earliest_observation = Some((obs_dt, doc.observation_time.clone())),
            }
            combined_visibility = Some(match combined_visibility {
                Some(current) => current.most_restrictive(doc.visibility),
                None => doc.visibility,
            });
            let source_ref = SourceReference::new(
                doc.locator.clone(),
                doc.source_name.clone(),
                doc.source_kind,
                None,
            )
            .map_err(|err| ToolExecutionError::EnvelopeInvalid {
                key: manifest.key(),
                reason: err.to_string(),
            })?;
            source_refs.push(source_ref);

            let excerpt_value = if query.include_excerpt {
                Value::String(doc.excerpt)
            } else {
                Value::Null
            };
            rendered_docs.push(json!({
                "document_id": doc.document_id,
                "title": doc.title,
                "source_name": doc.source_name,
                "source_kind": doc.source_kind,
                "locator": doc.locator,
                "excerpt": excerpt_value,
                "content_digest": doc.content_digest.as_str(),
                "observation_time": doc.observation_time,
            }));
        }

        let observation_time = match earliest_observation {
            Some((_, ts)) => ts,
            None => {
                if warnings.is_empty() {
                    warnings.push("no matching documents found".to_owned());
                }
                source_refs.push(
                    SourceReference::new(
                        "index://document_retrieve/empty",
                        "Document retrieval index",
                        EvidenceSourceKind::Document,
                        None,
                    )
                    .map_err(|err| ToolExecutionError::EnvelopeInvalid {
                        key: manifest.key(),
                        reason: err.to_string(),
                    })?,
                );
                request.retrieved_at.clone()
            }
        };

        let visibility = combined_visibility.unwrap_or(result.default_visibility);
        let sanitized_total_matched = result
            .total_matched
            .saturating_sub(withheld_revoked_count)
            .max(rendered_docs.len());
        let output = json!({
            "documents": rendered_docs,
            "total_matched": sanitized_total_matched,
            "truncated": result.truncated && sanitized_total_matched > rendered_docs.len(),
        });

        Ok(EvidenceEnvelope {
            call_id: request.call_id.clone(),
            evidence_id: request.evidence_id.clone(),
            run_id: request.run_id.clone(),
            tool_id: manifest.tool_id().clone(),
            tool_version: manifest.version().clone(),
            effect_class: manifest.effect_class(),
            source_refs,
            observation_time,
            retrieved_at: request.retrieved_at.clone(),
            execution_mode: request.execution_mode,
            cache_status: result.cache_status,
            warnings,
            visibility,
            confidence: result.confidence,
            revoked: false,
            redacted_reason: None,
            calculation_lineage: None,
            output,
        })
    }
}

// ---------------------------------------------------------------------------
// Portfolio Inspect: injectable read-only provider seam + tool implementation
// ---------------------------------------------------------------------------

/// Read-only query issued by `portfolio_inspect`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortfolioInspectQuery {
    pub portfolio_id: String,
    pub symbols: Option<Vec<String>>,
    pub include_cash: bool,
}

/// Read-only portfolio snapshot returned by an injected [`PortfolioInspectProvider`].
#[derive(Debug, Clone, PartialEq)]
pub struct PortfolioSnapshot {
    pub portfolio_id: String,
    pub source_name: String,
    pub locator: String,
    pub as_of: String,
    pub currency: String,
    pub holdings: Vec<HoldingInput>,
    pub cache_status: CacheStatus,
    pub visibility: EvidenceVisibility,
    pub warnings: Vec<String>,
    pub confidence: Option<ConfidenceInfo>,
}

/// Injectable strictly read-only portfolio provider seam (`&self` only; zero
/// brokerage, trade or state-mutating methods).
pub trait PortfolioInspectProvider: Send + Sync {
    fn inspect_portfolio(
        &self,
        query: &PortfolioInspectQuery,
    ) -> Result<PortfolioSnapshot, ToolProviderError>;
}

/// Immutable read-only portfolio provider backed by static snapshots.
#[derive(Debug, Clone)]
pub struct StaticPortfolioProvider {
    snapshots: BTreeMap<String, PortfolioSnapshot>,
}

impl StaticPortfolioProvider {
    pub fn new(snapshots: impl IntoIterator<Item = PortfolioSnapshot>) -> Self {
        let mut map = BTreeMap::new();
        for snapshot in snapshots {
            map.insert(snapshot.portfolio_id.clone(), snapshot);
        }
        Self { snapshots: map }
    }

    /// Constructs a synthetic read-only provider containing the canonical
    /// `terminalq-finance` demo portfolio book.
    pub fn demo(portfolio_id: impl Into<String>, as_of: impl Into<String>) -> Self {
        let portfolio_id = portfolio_id.into();
        let locator = format!("synthetic://portfolio/{portfolio_id}");
        let snapshot = PortfolioSnapshot {
            portfolio_id,
            source_name: "Synthetic local portfolio book".to_owned(),
            locator,
            as_of: as_of.into(),
            currency: "USD".to_owned(),
            holdings: demo_holdings(),
            cache_status: CacheStatus::CacheHit,
            visibility: EvidenceVisibility::PrivateOwner,
            warnings: Vec::new(),
            confidence: Some(
                ConfidenceInfo::new(Some("authoritative_book_snapshot".to_owned()), Some(1.0))
                    .expect("static confidence is valid"),
            ),
        };
        Self::new([snapshot])
    }

    /// Read-only snapshot count for verifying zero state mutation in tests.
    pub fn snapshot_count(&self) -> usize {
        self.snapshots.len()
    }
}

impl PortfolioInspectProvider for StaticPortfolioProvider {
    fn inspect_portfolio(
        &self,
        query: &PortfolioInspectQuery,
    ) -> Result<PortfolioSnapshot, ToolProviderError> {
        self.snapshots
            .get(&query.portfolio_id)
            .cloned()
            .ok_or_else(|| ToolProviderError::NotFound {
                resource: format!("portfolio '{}'", query.portfolio_id),
            })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PortfolioInspectInput {
    portfolio_id: String,
    symbols: Option<Vec<String>>,
    include_cash: Option<bool>,
}

/// Built-in read-only `portfolio_inspect` tool handler backed by an injected
/// [`PortfolioInspectProvider`] and valued deterministically via `terminalq-finance`.
pub struct PortfolioInspectTool {
    provider: Arc<dyn PortfolioInspectProvider>,
}

impl PortfolioInspectTool {
    pub fn new(provider: Arc<dyn PortfolioInspectProvider>) -> Self {
        Self { provider }
    }
}

impl ToolHandler for PortfolioInspectTool {
    fn execute(
        &self,
        manifest: &ToolManifest,
        request: &ToolInvocationRequest,
    ) -> Result<EvidenceEnvelope, ToolExecutionError> {
        let parsed: PortfolioInspectInput =
            serde_json::from_value(request.input.clone()).map_err(|err| {
                ToolExecutionError::InputSchemaViolation {
                    key: manifest.key(),
                    error: SchemaValidationError::new("$", err.to_string()),
                }
            })?;

        if parsed.portfolio_id.trim().is_empty() {
            return Err(ToolExecutionError::InputSchemaViolation {
                key: manifest.key(),
                error: SchemaValidationError::new("$.portfolio_id", "must not be blank"),
            });
        }

        let include_cash = parsed.include_cash.unwrap_or(true);
        let query = PortfolioInspectQuery {
            portfolio_id: parsed.portfolio_id.clone(),
            symbols: parsed.symbols.clone(),
            include_cash,
        };

        let snapshot = self.provider.inspect_portfolio(&query).map_err(|error| {
            ToolExecutionError::ProviderFailed {
                tool_id: manifest.tool_id().clone(),
                error,
            }
        })?;

        if snapshot.portfolio_id != query.portfolio_id {
            return Err(ToolExecutionError::ProviderFailed {
                tool_id: manifest.tool_id().clone(),
                error: ToolProviderError::InvalidData {
                    reason: format!(
                        "provider returned portfolio '{}' for requested '{}'",
                        snapshot.portfolio_id, query.portfolio_id
                    ),
                },
            });
        }
        if snapshot.visibility == EvidenceVisibility::RedactedAfterRevocation {
            return Err(ToolExecutionError::ProviderFailed {
                tool_id: manifest.tool_id().clone(),
                error: ToolProviderError::Unavailable {
                    reason: "requested portfolio snapshot has been revoked".to_owned(),
                },
            });
        }

        validate_canonical_utc_timestamp(&snapshot.as_of).map_err(|reason| {
            ToolExecutionError::ProviderFailed {
                tool_id: manifest.tool_id().clone(),
                error: ToolProviderError::InvalidData { reason },
            }
        })?;

        let valued = value_portfolio(&snapshot.as_of, &snapshot.currency, &snapshot.holdings)
            .map_err(|err| ToolExecutionError::ProviderFailed {
                tool_id: manifest.tool_id().clone(),
                error: ToolProviderError::InvalidData {
                    reason: err.to_string(),
                },
            })?;

        let symbol_filter: Option<BTreeSet<String>> = parsed.symbols.as_ref().map(|items| {
            items
                .iter()
                .map(|sym| sym.trim().to_ascii_uppercase())
                .collect()
        });
        let filtered = symbol_filter.is_some() || !include_cash;

        let mut rendered_holdings = Vec::new();
        for holding in &valued.holdings {
            if !include_cash && holding.asset_class.is_cash() {
                continue;
            }
            if let Some(filter) = &symbol_filter
                && !filter.contains(&holding.symbol.to_ascii_uppercase())
            {
                continue;
            }
            rendered_holdings.push(json!({
                "symbol": holding.symbol,
                "name": holding.name,
                "asset_class": holding.asset_class,
                "cap_eligible": holding.cap_eligible,
                "market_value_cents": holding.market_value_cents,
                "market_value_display": holding.market_value_display,
                "weight_tenths_pct": holding.weight_tenths_pct,
                "weight_display": holding.weight_display,
                "last_price_cents": holding.last_price_cents,
                "last_display": holding.last_display,
                "change_bps": holding.change_bps,
                "change_display": holding.change_display,
                "flags": holding.flags,
            }));
        }

        let source_ref = SourceReference::new(
            snapshot.locator,
            snapshot.source_name,
            EvidenceSourceKind::Portfolio,
            None,
        )
        .map_err(|err| ToolExecutionError::EnvelopeInvalid {
            key: manifest.key(),
            reason: err.to_string(),
        })?;

        let output = json!({
            "portfolio_id": snapshot.portfolio_id,
            "as_of": valued.as_of,
            "currency": valued.currency,
            "total_value_cents": valued.total_value_cents,
            "total_value_display": valued.total_value_display,
            "weight_sum_tenths_pct": valued.weight_sum_tenths_pct,
            "filtered": filtered,
            "holding_count": rendered_holdings.len(),
            "holdings": rendered_holdings,
        });

        Ok(EvidenceEnvelope {
            call_id: request.call_id.clone(),
            evidence_id: request.evidence_id.clone(),
            run_id: request.run_id.clone(),
            tool_id: manifest.tool_id().clone(),
            tool_version: manifest.version().clone(),
            effect_class: manifest.effect_class(),
            source_refs: vec![source_ref],
            observation_time: snapshot.as_of,
            retrieved_at: request.retrieved_at.clone(),
            execution_mode: request.execution_mode,
            cache_status: snapshot.cache_status,
            warnings: snapshot.warnings,
            visibility: snapshot.visibility,
            confidence: snapshot.confidence,
            revoked: false,
            redacted_reason: None,
            calculation_lineage: None,
            output,
        })
    }
}

// ---------------------------------------------------------------------------
// Deterministic Calculate: pure terminalq-finance wrapper with full lineage
// ---------------------------------------------------------------------------

/// Supported deterministic financial operations wrapped by `deterministic_calculate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeterministicCalculationOperation {
    PortfolioValuation,
    CapPolicyCheck,
    PortfolioDrift,
    MegacapCluster,
    MoveApproximation,
}

impl DeterministicCalculationOperation {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PortfolioValuation => "portfolio_valuation",
            Self::CapPolicyCheck => "cap_policy_check",
            Self::PortfolioDrift => "portfolio_drift",
            Self::MegacapCluster => "megacap_cluster",
            Self::MoveApproximation => "move_approximation",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TargetMixInput {
    equity_pct: u8,
    fixed_income_pct: u8,
    cash_pct: u8,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeterministicCalculateInput {
    operation: DeterministicCalculationOperation,
    input_evidence_ids: Vec<EvidenceId>,
    as_of: String,
    input_visibility: Option<EvidenceVisibility>,
    currency: Option<String>,
    holdings: Option<Vec<HoldingInput>>,
    risk_band: Option<String>,
    target_mix: Option<TargetMixInput>,
    cluster_symbols: Option<Vec<String>>,
    pts_tenths: Option<i64>,
    total_value_cents: Option<i64>,
}

/// Built-in pure `deterministic_calculate` tool handler wrapping `terminalq-finance`.
#[derive(Debug, Default, Clone, Copy)]
pub struct DeterministicCalculateTool;

impl DeterministicCalculateTool {
    pub const fn new() -> Self {
        Self
    }
}

impl ToolHandler for DeterministicCalculateTool {
    fn execute(
        &self,
        manifest: &ToolManifest,
        request: &ToolInvocationRequest,
    ) -> Result<EvidenceEnvelope, ToolExecutionError> {
        let parsed: DeterministicCalculateInput = serde_json::from_value(request.input.clone())
            .map_err(|err| ToolExecutionError::InputSchemaViolation {
                key: manifest.key(),
                error: SchemaValidationError::new("$", err.to_string()),
            })?;

        validate_operation_fields(&parsed, manifest.key())?;

        let op_name = parsed.operation.as_str();
        let inputs_digest = CanonicalArgsDigest::parse(sha256_canonical_json(&request.input))
            .map_err(|err| ToolExecutionError::CalculationFailed {
                operation: op_name.to_owned(),
                reason: err.to_string(),
            })?;

        let (result_value, formula_summary) = match parsed.operation {
            DeterministicCalculationOperation::PortfolioValuation => {
                let holdings = parsed.holdings.as_deref().ok_or_else(|| {
                    ToolExecutionError::CalculationFailed {
                        operation: op_name.to_owned(),
                        reason: "holdings are required for portfolio_valuation".to_owned(),
                    }
                })?;
                let currency = parsed.currency.as_deref().ok_or_else(|| {
                    ToolExecutionError::CalculationFailed {
                        operation: op_name.to_owned(),
                        reason: "currency is required for portfolio_valuation".to_owned(),
                    }
                })?;
                let valued = value_portfolio(&parsed.as_of, currency, holdings)
                    .map_err(|err| map_finance_err(op_name, err))?;
                let value = serde_json::to_value(&valued).map_err(|err| {
                    ToolExecutionError::CalculationFailed {
                        operation: op_name.to_owned(),
                        reason: err.to_string(),
                    }
                })?;
                (
                    value,
                    "terminalq_finance::value_portfolio (exact integer-cent totals & 1-dp weights)"
                        .to_owned(),
                )
            }
            DeterministicCalculationOperation::CapPolicyCheck => {
                let holdings = parsed.holdings.as_deref().ok_or_else(|| {
                    ToolExecutionError::CalculationFailed {
                        operation: op_name.to_owned(),
                        reason: "holdings are required for cap_policy_check".to_owned(),
                    }
                })?;
                let currency = parsed.currency.as_deref().ok_or_else(|| {
                    ToolExecutionError::CalculationFailed {
                        operation: op_name.to_owned(),
                        reason: "currency is required for cap_policy_check".to_owned(),
                    }
                })?;
                let band_raw = parsed.risk_band.as_deref().ok_or_else(|| {
                    ToolExecutionError::CalculationFailed {
                        operation: op_name.to_owned(),
                        reason: "risk_band is required for cap_policy_check".to_owned(),
                    }
                })?;
                let risk_band =
                    RiskBand::from_str(band_raw).map_err(|err| map_finance_err(op_name, err))?;
                let valued = value_portfolio(&parsed.as_of, currency, holdings)
                    .map_err(|err| map_finance_err(op_name, err))?;
                let evaluation = evaluate_cap_policy(&valued, risk_band)
                    .map_err(|err| map_finance_err(op_name, err))?;
                let value = serde_json::to_value(&evaluation).map_err(|err| {
                    ToolExecutionError::CalculationFailed {
                        operation: op_name.to_owned(),
                        reason: err.to_string(),
                    }
                })?;
                (
                    value,
                    format!(
                        "terminalq_finance::evaluate_cap_policy(risk_band={}, cap={}%, cap_eligible=single_name_equity)",
                        risk_band.value(),
                        risk_band.cap_pct()
                    ),
                )
            }
            DeterministicCalculationOperation::PortfolioDrift => {
                let holdings = parsed.holdings.as_deref().ok_or_else(|| {
                    ToolExecutionError::CalculationFailed {
                        operation: op_name.to_owned(),
                        reason: "holdings are required for portfolio_drift".to_owned(),
                    }
                })?;
                let currency = parsed.currency.as_deref().ok_or_else(|| {
                    ToolExecutionError::CalculationFailed {
                        operation: op_name.to_owned(),
                        reason: "currency is required for portfolio_drift".to_owned(),
                    }
                })?;
                let target_raw =
                    parsed
                        .target_mix
                        .ok_or_else(|| ToolExecutionError::CalculationFailed {
                            operation: op_name.to_owned(),
                            reason: "target_mix is required for portfolio_drift".to_owned(),
                        })?;
                let target_mix = TargetMix::new(
                    target_raw.equity_pct,
                    target_raw.fixed_income_pct,
                    target_raw.cash_pct,
                )
                .map_err(|err| map_finance_err(op_name, err))?;
                let valued = value_portfolio(&parsed.as_of, currency, holdings)
                    .map_err(|err| map_finance_err(op_name, err))?;
                let drift = compute_portfolio_drift(&valued, target_mix)
                    .map_err(|err| map_finance_err(op_name, err))?;
                let value = serde_json::to_value(&drift).map_err(|err| {
                    ToolExecutionError::CalculationFailed {
                        operation: op_name.to_owned(),
                        reason: err.to_string(),
                    }
                })?;
                (
                    value,
                    format!(
                        "terminalq_finance::compute_portfolio_drift(target={}eq/{}fi/{}cash, $50-rounded transfer)",
                        target_mix.equity_pct, target_mix.fixed_income_pct, target_mix.cash_pct
                    ),
                )
            }
            DeterministicCalculationOperation::MegacapCluster => {
                let holdings = parsed.holdings.as_deref().ok_or_else(|| {
                    ToolExecutionError::CalculationFailed {
                        operation: op_name.to_owned(),
                        reason: "holdings are required for megacap_cluster".to_owned(),
                    }
                })?;
                let currency = parsed.currency.as_deref().ok_or_else(|| {
                    ToolExecutionError::CalculationFailed {
                        operation: op_name.to_owned(),
                        reason: "currency is required for megacap_cluster".to_owned(),
                    }
                })?;
                let valued = value_portfolio(&parsed.as_of, currency, holdings)
                    .map_err(|err| map_finance_err(op_name, err))?;
                let symbols_owned: Vec<String> = parsed.cluster_symbols.unwrap_or_else(|| {
                    DEMO_MEGACAP_SYMBOLS
                        .iter()
                        .map(|sym| (*sym).to_owned())
                        .collect()
                });
                let symbol_refs: Vec<&str> = symbols_owned.iter().map(String::as_str).collect();
                let cluster = compute_megacap_cluster(&valued, &symbol_refs);
                let value = serde_json::to_value(&cluster).map_err(|err| {
                    ToolExecutionError::CalculationFailed {
                        operation: op_name.to_owned(),
                        reason: err.to_string(),
                    }
                })?;
                (
                    value,
                    format!(
                        "terminalq_finance::compute_megacap_cluster(symbols=[{}])",
                        symbol_refs.join(",")
                    ),
                )
            }
            DeterministicCalculationOperation::MoveApproximation => {
                let pts_tenths =
                    parsed
                        .pts_tenths
                        .ok_or_else(|| ToolExecutionError::CalculationFailed {
                            operation: op_name.to_owned(),
                            reason: "pts_tenths is required for move_approximation".to_owned(),
                        })?;
                let total_value_cents = parsed.total_value_cents.ok_or_else(|| {
                    ToolExecutionError::CalculationFailed {
                        operation: op_name.to_owned(),
                        reason: "total_value_cents is required for move_approximation".to_owned(),
                    }
                })?;
                let approx_dollars = round_move_dollars_50(pts_tenths, total_value_cents)
                    .map_err(|err| map_finance_err(op_name, err))?;
                let approx_display = format_approx_usd_50(pts_tenths, total_value_cents)
                    .map_err(|err| map_finance_err(op_name, err))?;
                (
                    json!({
                        "pts_tenths": pts_tenths,
                        "total_value_cents": total_value_cents,
                        "approx_move_dollars": approx_dollars,
                        "approx_move_display": approx_display,
                    }),
                    "terminalq_finance::round_move_dollars_50(|pts_tenths|/1000 * total_value_cents rounded to nearest $50)".to_owned(),
                )
            }
        };

        let calculation_id = build_calculation_id(&request.call_id, &inputs_digest)?;
        let calculation_name = format!("terminalq_finance.{op_name}");
        let lineage = CalculationLineage::new(
            calculation_id,
            calculation_name,
            manifest.version().clone(),
            parsed.input_evidence_ids.clone(),
            formula_summary,
            inputs_digest.clone(),
            request.retrieved_at.clone(),
        )
        .map_err(|err| ToolExecutionError::EnvelopeInvalid {
            key: manifest.key(),
            reason: err.to_string(),
        })?;

        let mut source_refs = Vec::with_capacity(parsed.input_evidence_ids.len() + 1);
        for input_id in &parsed.input_evidence_ids {
            source_refs.push(
                SourceReference::new(
                    format!("evidence://{input_id}"),
                    "Referenced input evidence",
                    EvidenceSourceKind::Calculation,
                    Some(input_id.clone()),
                )
                .map_err(|err| ToolExecutionError::EnvelopeInvalid {
                    key: manifest.key(),
                    reason: err.to_string(),
                })?,
            );
        }
        source_refs.push(
            SourceReference::new(
                format!("calc://terminalq-finance/{op_name}@{}", manifest.version()),
                "terminalq-finance deterministic engine",
                EvidenceSourceKind::Calculation,
                None,
            )
            .map_err(|err| ToolExecutionError::EnvelopeInvalid {
                key: manifest.key(),
                reason: err.to_string(),
            })?,
        );

        let visibility = match parsed.input_visibility {
            Some(EvidenceVisibility::Room) => EvidenceVisibility::Room,
            _ => EvidenceVisibility::PrivateOwner,
        };

        let input_ids_json: Vec<&str> = parsed
            .input_evidence_ids
            .iter()
            .map(EvidenceId::as_str)
            .collect();
        let output = json!({
            "operation": op_name,
            "calculation_version": manifest.version().as_str(),
            "input_evidence_ids": input_ids_json,
            "inputs_digest": inputs_digest.as_str(),
            "result": result_value,
        });

        let confidence =
            ConfidenceInfo::deterministic("exact_server_calculation").map_err(|err| {
                ToolExecutionError::EnvelopeInvalid {
                    key: manifest.key(),
                    reason: err.to_string(),
                }
            })?;

        Ok(EvidenceEnvelope {
            call_id: request.call_id.clone(),
            evidence_id: request.evidence_id.clone(),
            run_id: request.run_id.clone(),
            tool_id: manifest.tool_id().clone(),
            tool_version: manifest.version().clone(),
            effect_class: manifest.effect_class(),
            source_refs,
            observation_time: parsed.as_of,
            retrieved_at: request.retrieved_at.clone(),
            execution_mode: request.execution_mode,
            cache_status: CacheStatus::NotApplicable,
            warnings: Vec::new(),
            visibility,
            confidence: Some(confidence),
            revoked: false,
            redacted_reason: None,
            calculation_lineage: Some(lineage),
            output,
        })
    }
}

fn validate_operation_fields(
    parsed: &DeterministicCalculateInput,
    key: ToolManifestKey,
) -> Result<(), ToolExecutionError> {
    let unexpected = match parsed.operation {
        DeterministicCalculationOperation::PortfolioValuation => {
            parsed.risk_band.is_some()
                || parsed.target_mix.is_some()
                || parsed.cluster_symbols.is_some()
                || parsed.pts_tenths.is_some()
                || parsed.total_value_cents.is_some()
        }
        DeterministicCalculationOperation::CapPolicyCheck => {
            parsed.target_mix.is_some()
                || parsed.cluster_symbols.is_some()
                || parsed.pts_tenths.is_some()
                || parsed.total_value_cents.is_some()
        }
        DeterministicCalculationOperation::PortfolioDrift => {
            parsed.risk_band.is_some()
                || parsed.cluster_symbols.is_some()
                || parsed.pts_tenths.is_some()
                || parsed.total_value_cents.is_some()
        }
        DeterministicCalculationOperation::MegacapCluster => {
            parsed.risk_band.is_some()
                || parsed.target_mix.is_some()
                || parsed.pts_tenths.is_some()
                || parsed.total_value_cents.is_some()
        }
        DeterministicCalculationOperation::MoveApproximation => {
            parsed.currency.is_some()
                || parsed.holdings.is_some()
                || parsed.risk_band.is_some()
                || parsed.target_mix.is_some()
                || parsed.cluster_symbols.is_some()
        }
    };
    if unexpected {
        return Err(ToolExecutionError::InputSchemaViolation {
            key,
            error: SchemaValidationError::new(
                "$",
                format!(
                    "input contains fields not applicable to operation '{}'",
                    parsed.operation.as_str()
                ),
            ),
        });
    }
    Ok(())
}

fn map_finance_err(operation: &str, err: FinanceError) -> ToolExecutionError {
    ToolExecutionError::CalculationFailed {
        operation: operation.to_owned(),
        reason: err.to_string(),
    }
}

fn build_calculation_id(
    call_id: &ToolCallId,
    digest: &CanonicalArgsDigest,
) -> Result<CalculationId, ToolExecutionError> {
    let preferred = format!("calc_{}", call_id.as_str());
    let candidate = if preferred.len() <= 128 {
        preferred
    } else {
        format!("calc_{}", &digest.as_str()[..24])
    };
    CalculationId::parse(candidate).map_err(|err| ToolExecutionError::EnvelopeInvalid {
        key: ToolManifestKey::parse(
            TOOL_ID_DETERMINISTIC_CALCULATE,
            INITIAL_READONLY_TOOL_VERSION,
        )
        .expect("built-in deterministic_calculate key is valid"),
        reason: err.to_string(),
    })
}

// ---------------------------------------------------------------------------
// Manifest specifications for the initial read-only tool suite
// ---------------------------------------------------------------------------

fn default_local_destinations() -> BTreeSet<String> {
    DEFAULT_LOCAL_TOOL_DESTINATIONS
        .iter()
        .map(|dest| (*dest).to_owned())
        .collect()
}

/// Builds the operator-reviewable [`ToolManifestSpec`] for `document_retrieve@1.0.0`.
pub fn document_retrieve_manifest_spec() -> ToolManifestSpec {
    ToolManifestSpec {
        tool_id: ToolId::parse(TOOL_ID_DOCUMENT_RETRIEVE).expect("valid built-in tool_id"),
        version: ToolVersion::parse(INITIAL_READONLY_TOOL_VERSION)
            .expect("valid built-in tool version"),
        display_name: "Read-only Document Retrieve".to_owned(),
        description: "Retrieves authorized documents and filings by identifier or query without modifying any store state.".to_owned(),
        effect_class: ToolEffectClass::ReadOnly,
        required_scopes: BTreeSet::new(),
        service_dependencies: BTreeSet::new(),
        allowed_destinations: default_local_destinations(),
        approval_required: false,
        input_schema: json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "document_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                "query": { "type": "string", "minLength": 1, "maxLength": 256 },
                "max_results": { "type": "integer", "minimum": 1, "maximum": 20 },
                "include_excerpt": { "type": "boolean" }
            },
            "anyOf": [
                { "required": ["document_id"] },
                { "required": ["query"] }
            ]
        }),
        output_schema: json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["documents", "total_matched", "truncated"],
            "properties": {
                "documents": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": [
                            "document_id",
                            "title",
                            "source_name",
                            "source_kind",
                            "locator",
                            "excerpt",
                            "content_digest",
                            "observation_time"
                        ],
                        "properties": {
                            "document_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                            "title": { "type": "string", "minLength": 1, "maxLength": 240 },
                            "source_name": { "type": "string", "minLength": 1, "maxLength": 120 },
                            "source_kind": {
                                "type": "string",
                                "enum": ["filing", "market_data", "portfolio", "calculation", "document"]
                            },
                            "locator": { "type": "string", "minLength": 1, "maxLength": 512 },
                            "excerpt": { "type": ["string", "null"], "maxLength": 4000 },
                            "content_digest": { "type": "string", "minLength": 64, "maxLength": 64 },
                            "observation_time": { "type": "string", "format": "date-time" }
                        }
                    }
                },
                "total_matched": { "type": "integer", "minimum": 0 },
                "truncated": { "type": "boolean" }
            }
        }),
        input_schema_summary: "Closed object accepting document_id or query, optional max_results (1..20) and include_excerpt.".to_owned(),
        output_schema_summary: "Closed object returning matched documents[], total_matched and truncated flag.".to_owned(),
        resource_limits: ToolResourceLimits::default_readonly(),
        container_isolation_required: true,
    }
}

/// Builds the operator-reviewable [`ToolManifestSpec`] for `portfolio_inspect@1.0.0`.
pub fn portfolio_inspect_manifest_spec() -> ToolManifestSpec {
    let mut required_scopes = BTreeSet::new();
    required_scopes.insert(
        ServiceScope::parse("portfolio.read").expect("portfolio.read is a valid read-only scope"),
    );
    let mut service_dependencies = BTreeSet::new();
    service_dependencies.insert("local_portfolio".to_owned());

    ToolManifestSpec {
        tool_id: ToolId::parse(TOOL_ID_PORTFOLIO_INSPECT).expect("valid built-in tool_id"),
        version: ToolVersion::parse(INITIAL_READONLY_TOOL_VERSION)
            .expect("valid built-in tool version"),
        display_name: "Read-only Portfolio Inspect".to_owned(),
        description: "Inspects an owner's portfolio snapshot via an injected read-only provider and values holdings without any trade or mutation capability.".to_owned(),
        effect_class: ToolEffectClass::ReadOnly,
        required_scopes,
        service_dependencies,
        allowed_destinations: default_local_destinations(),
        approval_required: true,
        input_schema: json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["portfolio_id"],
            "properties": {
                "portfolio_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                "symbols": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 100,
                    "uniqueItems": true,
                    "items": { "type": "string", "minLength": 1, "maxLength": 16 }
                },
                "include_cash": { "type": "boolean" }
            }
        }),
        output_schema: json!({
            "type": "object",
            "additionalProperties": false,
            "required": [
                "portfolio_id",
                "as_of",
                "currency",
                "total_value_cents",
                "total_value_display",
                "weight_sum_tenths_pct",
                "filtered",
                "holding_count",
                "holdings"
            ],
            "properties": {
                "portfolio_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                "as_of": { "type": "string", "format": "date-time" },
                "currency": { "type": "string", "minLength": 3, "maxLength": 8 },
                "total_value_cents": { "type": "integer", "minimum": 1 },
                "total_value_display": { "type": "string", "minLength": 1, "maxLength": 64 },
                "weight_sum_tenths_pct": { "type": "integer", "minimum": 0 },
                "filtered": { "type": "boolean" },
                "holding_count": { "type": "integer", "minimum": 0 },
                "holdings": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": [
                            "symbol",
                            "name",
                            "asset_class",
                            "cap_eligible",
                            "market_value_cents",
                            "market_value_display",
                            "weight_tenths_pct",
                            "weight_display",
                            "last_price_cents",
                            "last_display",
                            "change_bps",
                            "change_display",
                            "flags"
                        ],
                        "properties": {
                            "symbol": { "type": "string", "minLength": 1, "maxLength": 16 },
                            "name": { "type": "string", "minLength": 1, "maxLength": 120 },
                            "asset_class": {
                                "type": "string",
                                "enum": ["single_name_equity", "broad_market_etf", "fixed_income_etf", "cash"]
                            },
                            "cap_eligible": { "type": "boolean" },
                            "market_value_cents": { "type": "integer", "minimum": 0 },
                            "market_value_display": { "type": "string", "minLength": 1, "maxLength": 64 },
                            "weight_tenths_pct": { "type": "integer", "minimum": 0 },
                            "weight_display": { "type": "string", "minLength": 1, "maxLength": 32 },
                            "last_price_cents": { "type": ["integer", "null"], "minimum": 0 },
                            "last_display": { "type": "string", "minLength": 1, "maxLength": 32 },
                            "change_bps": { "type": ["integer", "null"] },
                            "change_display": { "type": "string", "minLength": 1, "maxLength": 32 },
                            "flags": {
                                "type": "array",
                                "items": { "type": "string", "minLength": 1, "maxLength": 64 }
                            }
                        }
                    }
                }
            }
        }),
        input_schema_summary: "Closed object requiring portfolio_id and optional unique symbols[] filter and include_cash boolean.".to_owned(),
        output_schema_summary: "Closed object containing server-valued portfolio totals, weight sum and valued holdings[] with cap eligibility.".to_owned(),
        resource_limits: ToolResourceLimits::default_readonly(),
        container_isolation_required: true,
    }
}

/// Builds the operator-reviewable [`ToolManifestSpec`] for `deterministic_calculate@1.0.0`.
pub fn deterministic_calculate_manifest_spec() -> ToolManifestSpec {
    let holding_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["symbol", "name", "asset_class", "market_value_cents"],
        "properties": {
            "symbol": { "type": "string", "minLength": 1, "maxLength": 16 },
            "name": { "type": "string", "minLength": 1, "maxLength": 120 },
            "asset_class": {
                "type": "string",
                "enum": ["single_name_equity", "broad_market_etf", "fixed_income_etf", "cash"]
            },
            "shares": { "type": ["integer", "null"], "minimum": 0 },
            "market_value_cents": { "type": "integer", "minimum": 0 },
            "last_price_cents": { "type": ["integer", "null"], "minimum": 0 },
            "change_bps": { "type": ["integer", "null"] }
        }
    });

    ToolManifestSpec {
        tool_id: ToolId::parse(TOOL_ID_DETERMINISTIC_CALCULATE).expect("valid built-in tool_id"),
        version: ToolVersion::parse(INITIAL_READONLY_TOOL_VERSION)
            .expect("valid built-in tool version"),
        display_name: "Deterministic Financial Calculator".to_owned(),
        description: "Executes pure deterministic terminalq-finance valuation, cap policy, drift, megacap cluster and move approximations with full input lineage.".to_owned(),
        effect_class: ToolEffectClass::DerivedCalculation,
        required_scopes: BTreeSet::new(),
        service_dependencies: BTreeSet::new(),
        allowed_destinations: default_local_destinations(),
        approval_required: false,
        input_schema: json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["operation", "input_evidence_ids", "as_of"],
            "properties": {
                "operation": {
                    "type": "string",
                    "enum": [
                        "portfolio_valuation",
                        "cap_policy_check",
                        "portfolio_drift",
                        "megacap_cluster",
                        "move_approximation"
                    ]
                },
                "input_evidence_ids": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 64,
                    "uniqueItems": true,
                    "items": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "as_of": { "type": "string", "format": "date-time" },
                "input_visibility": {
                    "type": "string",
                    "enum": ["private_owner", "room"]
                },
                "currency": { "type": "string", "minLength": 3, "maxLength": 8 },
                "holdings": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 500,
                    "items": holding_schema
                },
                "risk_band": {
                    "type": "string",
                    "enum": ["conservative", "balanced", "active"]
                },
                "target_mix": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["equity_pct", "fixed_income_pct", "cash_pct"],
                    "properties": {
                        "equity_pct": { "type": "integer", "minimum": 0, "maximum": 100 },
                        "fixed_income_pct": { "type": "integer", "minimum": 0, "maximum": 100 },
                        "cash_pct": { "type": "integer", "minimum": 0, "maximum": 100 }
                    }
                },
                "cluster_symbols": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 64,
                    "uniqueItems": true,
                    "items": { "type": "string", "minLength": 1, "maxLength": 16 }
                },
                "pts_tenths": { "type": "integer" },
                "total_value_cents": { "type": "integer", "minimum": 1 }
            },
            "oneOf": [
                {
                    "properties": { "operation": { "const": "portfolio_valuation" } },
                    "required": ["operation", "input_evidence_ids", "as_of", "currency", "holdings"]
                },
                {
                    "properties": { "operation": { "const": "cap_policy_check" } },
                    "required": ["operation", "input_evidence_ids", "as_of", "currency", "holdings", "risk_band"]
                },
                {
                    "properties": { "operation": { "const": "portfolio_drift" } },
                    "required": ["operation", "input_evidence_ids", "as_of", "currency", "holdings", "target_mix"]
                },
                {
                    "properties": { "operation": { "const": "megacap_cluster" } },
                    "required": ["operation", "input_evidence_ids", "as_of", "currency", "holdings"]
                },
                {
                    "properties": { "operation": { "const": "move_approximation" } },
                    "required": ["operation", "input_evidence_ids", "as_of", "pts_tenths", "total_value_cents"]
                }
            ]
        }),
        output_schema: json!({
            "type": "object",
            "additionalProperties": false,
            "required": [
                "operation",
                "calculation_version",
                "input_evidence_ids",
                "inputs_digest",
                "result"
            ],
            "properties": {
                "operation": {
                    "type": "string",
                    "enum": [
                        "portfolio_valuation",
                        "cap_policy_check",
                        "portfolio_drift",
                        "megacap_cluster",
                        "move_approximation"
                    ]
                },
                "calculation_version": { "type": "string", "minLength": 1, "maxLength": 64 },
                "input_evidence_ids": {
                    "type": "array",
                    "minItems": 1,
                    "uniqueItems": true,
                    "items": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "inputs_digest": { "type": "string", "minLength": 64, "maxLength": 64 },
                "result": { "type": "object", "minProperties": 1 }
            }
        }),
        input_schema_summary: "Closed object requiring operation, non-empty unique input_evidence_ids, as_of timestamp and operation-specific terminalq-finance inputs.".to_owned(),
        output_schema_summary: "Closed object returning operation, calculation_version, input_evidence_ids, inputs_digest and deterministic result object.".to_owned(),
        resource_limits: ToolResourceLimits::default_calculation(),
        container_isolation_required: true,
    }
}

/// Registers all three initial read-only tool manifests (`document_retrieve`,
/// `portfolio_inspect`, `deterministic_calculate`) under an approving human operator.
pub fn register_initial_readonly_manifests(
    registry: &mut ToolManifestRegistry,
    operator: &Principal,
    now: &str,
) -> Result<Vec<ToolManifest>, ManifestRegistryError> {
    let mut registered = Vec::with_capacity(3);
    for spec in [
        document_retrieve_manifest_spec(),
        portfolio_inspect_manifest_spec(),
        deterministic_calculate_manifest_spec(),
    ] {
        registered.push(registry.register_approved(operator, spec, now)?);
    }
    Ok(registered)
}

// ---------------------------------------------------------------------------
// ReadOnlyToolSuite: fail-closed schema-validated dispatch over registered manifests
// ---------------------------------------------------------------------------

/// Dispatcher binding versioned [`ToolHandler`] implementations to an
/// operator-managed [`ToolManifestRegistry`].
///
/// Enforces fail-closed manifest approval/enablement checks, input and output
/// JSON Schema validation, `max_output_bytes` limits and complete
/// [`EvidenceEnvelope`] integrity checks on every invocation.
#[derive(Default)]
pub struct ReadOnlyToolSuite {
    handlers: BTreeMap<ToolManifestKey, Arc<dyn ToolHandler>>,
}

impl ReadOnlyToolSuite {
    /// Constructs a suite pre-wired with the three initial v1 read-only tools
    /// (`document_retrieve@1.0.0`, `portfolio_inspect@1.0.0`,
    /// `deterministic_calculate@1.0.0`).
    pub fn with_initial_tools(
        document_provider: Arc<dyn DocumentRetrieveProvider>,
        portfolio_provider: Arc<dyn PortfolioInspectProvider>,
    ) -> Self {
        let mut suite = Self::default();
        suite.register_handler(
            ToolManifestKey::parse(TOOL_ID_DOCUMENT_RETRIEVE, INITIAL_READONLY_TOOL_VERSION)
                .expect("valid built-in document_retrieve key"),
            Arc::new(DocumentRetrieveTool::new(document_provider)),
        );
        suite.register_handler(
            ToolManifestKey::parse(TOOL_ID_PORTFOLIO_INSPECT, INITIAL_READONLY_TOOL_VERSION)
                .expect("valid built-in portfolio_inspect key"),
            Arc::new(PortfolioInspectTool::new(portfolio_provider)),
        );
        suite.register_handler(
            ToolManifestKey::parse(
                TOOL_ID_DETERMINISTIC_CALCULATE,
                INITIAL_READONLY_TOOL_VERSION,
            )
            .expect("valid built-in deterministic_calculate key"),
            Arc::new(DeterministicCalculateTool::new()),
        );
        suite
    }

    /// Registers a read-only [`ToolHandler`] for a specific `(tool_id, version)` key.
    pub fn register_handler(
        &mut self,
        key: ToolManifestKey,
        handler: Arc<dyn ToolHandler>,
    ) -> Option<Arc<dyn ToolHandler>> {
        self.handlers.insert(key, handler)
    }

    /// Executes a tool fail-closed against `registry`:
    /// 1. Validates `request.retrieved_at` UTC RFC 3339 format.
    /// 2. Resolves an operator-approved enabled manifest from `registry`.
    /// 3. Looks up the exact versioned handler.
    /// 4. Validates `request.input` against `manifest.input_schema()`.
    /// 5. Invokes the read-only handler.
    /// 6. Validates `envelope.output` against `manifest.output_schema()`.
    /// 7. Enforces `manifest.resource_limits().max_output_bytes`.
    /// 8. Verifies envelope identity/provenance match and `envelope.validate()`.
    pub fn execute(
        &self,
        registry: &ToolManifestRegistry,
        request: &ToolInvocationRequest,
    ) -> Result<EvidenceEnvelope, ToolExecutionError> {
        validate_canonical_utc_timestamp(&request.retrieved_at)
            .map_err(|reason| ToolExecutionError::InvalidTimestamp { reason })?;

        let key = ToolManifestKey::new(request.tool_id.clone(), request.tool_version.clone());
        let manifest = registry.resolve_for_dispatch(&key)?;

        let handler = self
            .handlers
            .get(&key)
            .ok_or_else(|| ToolExecutionError::MissingHandler { key: key.clone() })?;

        manifest.validate_input(&request.input).map_err(|error| {
            ToolExecutionError::InputSchemaViolation {
                key: key.clone(),
                error,
            }
        })?;

        let envelope = handler.execute(manifest, request)?;

        manifest
            .validate_output(&envelope.output)
            .map_err(|error| ToolExecutionError::OutputSchemaViolation {
                key: key.clone(),
                error,
            })?;

        let serialized_bytes = serde_json::to_vec(&envelope.output)
            .map_err(|err| ToolExecutionError::EnvelopeInvalid {
                key: key.clone(),
                reason: format!("failed to serialize tool output: {err}"),
            })?
            .len();
        let max_bytes = manifest.resource_limits().max_output_bytes;
        if serialized_bytes > max_bytes {
            return Err(ToolExecutionError::OutputLimitExceeded {
                key,
                actual_bytes: serialized_bytes,
                max_bytes,
            });
        }

        verify_envelope_binding(manifest, request, &envelope).map_err(|reason| {
            ToolExecutionError::EnvelopeInvalid {
                key: manifest.key(),
                reason,
            }
        })?;
        envelope
            .validate()
            .map_err(
                |err: EvidenceValidationError| ToolExecutionError::EnvelopeInvalid {
                    key: manifest.key(),
                    reason: err.to_string(),
                },
            )?;

        Ok(envelope)
    }
}

fn verify_envelope_binding(
    manifest: &ToolManifest,
    request: &ToolInvocationRequest,
    envelope: &EvidenceEnvelope,
) -> Result<(), String> {
    if envelope.call_id != request.call_id {
        return Err("envelope call_id does not match request call_id".to_owned());
    }
    if envelope.evidence_id != request.evidence_id {
        return Err("envelope evidence_id does not match request evidence_id".to_owned());
    }
    if envelope.run_id != request.run_id {
        return Err("envelope run_id does not match request run_id".to_owned());
    }
    if &envelope.tool_id != manifest.tool_id() {
        return Err("envelope tool_id does not match manifest tool_id".to_owned());
    }
    if &envelope.tool_version != manifest.version() {
        return Err("envelope tool_version does not match manifest version".to_owned());
    }
    if envelope.effect_class != manifest.effect_class() {
        return Err("envelope effect_class does not match manifest effect_class".to_owned());
    }
    if envelope.execution_mode != request.execution_mode {
        return Err("envelope execution_mode does not match request execution_mode".to_owned());
    }
    if envelope.retrieved_at != request.retrieved_at {
        return Err("envelope retrieved_at does not match request retrieved_at".to_owned());
    }
    Ok(())
}
