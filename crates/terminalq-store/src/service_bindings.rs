//! Owner-scoped read-only `ServiceBinding` persistence and intersectional
//! invocation authorization (`terminalq-04-memory-services:T404`).
//!
//! Enforces R003, R004, R005 and D003/D009:
//! - Only read-only `portfolio`, `watchlist` and `market_data` services are
//!   supported; trading, order or external write scopes fail closed.
//! - Connecting a binding records only an opaque `vault_ref`
//!   (`^vlt_[a-z0-9][a-z0-9_.-]*$`) and `vault_status` with zero automatic bot
//!   or room grants and zero raw credential values in SQLite.
//! - Every service invocation enforces [`PolicyService`] intersectional
//!   authorization (`initiating user ∩ room policy ∩ bot grants ∩ binding scopes ∩ approval`),
//!   denying ungranted bots and cross-principal reads without identifying
//!   previews, and rejecting stale `expected_revision` mutations.

#![forbid(unsafe_code)]

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use sqlx::{Row, SqliteConnection, SqlitePool};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use terminalq_domain::bot::BotId;
use terminalq_domain::bot_run::BotRunId;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::Revision;
use terminalq_domain::policy::{
    OperationKind, PolicyAuditRecord, PolicyDenial, PolicyDenialReason, PolicyEvalContext,
    PolicyMode, PolicyOutcome, PolicyService, PrincipalRole, ProtectedObject, ProtectedSurface,
    ResolvedCaller, ServiceAuthorizationRequest, ServiceScope as DomainServiceScope,
    contains_sensitive_marker, redact_diagnostic_text,
};
use terminalq_domain::room::{ResourceId, RoomId};

const MAX_IDENTIFIER_LEN: usize = 128;
const MAX_ACCOUNT_LABEL_LEN: usize = 120;
const MAX_REASON_LEN: usize = 240;
const MAX_ACTIVITY_SUMMARY_LEN: usize = 240;
const MAX_RECENT_ACTIVITY: i64 = 50;

fn initial_revision() -> Revision {
    Revision::new(1).expect("revision 1 is valid")
}

/// Supported read-only personal service categories in v1 (D003).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceProviderKind {
    Portfolio,
    Watchlist,
    MarketData,
}

impl ServiceProviderKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Portfolio => "portfolio",
            Self::Watchlist => "watchlist",
            Self::MarketData => "market_data",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, ServiceBindingError> {
        match raw {
            "portfolio" => Ok(Self::Portfolio),
            "watchlist" => Ok(Self::Watchlist),
            "market_data" => Ok(Self::MarketData),
            _ => Err(ServiceBindingError::Validation(ServiceValidationError {
                field: "provider",
                code: "unsupported_provider",
                detail: "provider must be one of portfolio, watchlist or market_data",
            })),
        }
    }

    pub const fn allowed_scopes(self) -> &'static [ServiceBindingScope] {
        match self {
            Self::Portfolio => &[
                ServiceBindingScope::PortfolioRead,
                ServiceBindingScope::PortfolioPositionsRead,
                ServiceBindingScope::PortfolioBalancesRead,
            ],
            Self::Watchlist => &[ServiceBindingScope::WatchlistRead],
            Self::MarketData => &[ServiceBindingScope::MarketDataRead],
        }
    }
}

impl fmt::Display for ServiceProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Explicitly read-only personal service scopes matching `contracts/openapi.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ServiceBindingScope {
    #[serde(rename = "portfolio:read")]
    PortfolioRead,
    #[serde(rename = "portfolio:positions:read")]
    PortfolioPositionsRead,
    #[serde(rename = "portfolio:balances:read")]
    PortfolioBalancesRead,
    #[serde(rename = "watchlist:read")]
    WatchlistRead,
    #[serde(rename = "market_data:read")]
    MarketDataRead,
}

impl ServiceBindingScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PortfolioRead => "portfolio:read",
            Self::PortfolioPositionsRead => "portfolio:positions:read",
            Self::PortfolioBalancesRead => "portfolio:balances:read",
            Self::WatchlistRead => "watchlist:read",
            Self::MarketDataRead => "market_data:read",
        }
    }

    pub const fn provider(self) -> ServiceProviderKind {
        match self {
            Self::PortfolioRead | Self::PortfolioPositionsRead | Self::PortfolioBalancesRead => {
                ServiceProviderKind::Portfolio
            }
            Self::WatchlistRead => ServiceProviderKind::Watchlist,
            Self::MarketDataRead => ServiceProviderKind::MarketData,
        }
    }

    /// Maps this wire-level read-only scope to the canonical [`DomainServiceScope`]
    /// evaluated by [`PolicyService::evaluate_service_authorization`].
    pub fn to_domain_scope(self) -> DomainServiceScope {
        let canonical = match self {
            Self::PortfolioRead | Self::PortfolioPositionsRead | Self::PortfolioBalancesRead => {
                "portfolio.read"
            }
            Self::WatchlistRead => "watchlist.read",
            Self::MarketDataRead => "market_data.read",
        };
        DomainServiceScope::parse(canonical).expect("static canonical scope must parse")
    }

    /// Parses and validates a raw scope string, rejecting any trading, order,
    /// money-movement or write scope as well as any unknown scope.
    pub fn parse(raw: &str) -> Result<Self, ServiceBindingError> {
        match raw {
            "portfolio:read" => Ok(Self::PortfolioRead),
            "portfolio:positions:read" => Ok(Self::PortfolioPositionsRead),
            "portfolio:balances:read" => Ok(Self::PortfolioBalancesRead),
            "watchlist:read" => Ok(Self::WatchlistRead),
            "market_data:read" => Ok(Self::MarketDataRead),
            other => {
                if is_forbidden_write_scope_str(other) {
                    Err(ServiceBindingError::Validation(ServiceValidationError {
                        field: "granted_scopes",
                        code: "forbidden_write_scope",
                        detail: "trading, order, money-movement and write scopes are prohibited in v1",
                    }))
                } else {
                    Err(ServiceBindingError::Validation(ServiceValidationError {
                        field: "granted_scopes",
                        code: "unsupported_scope",
                        detail: "scope must be an approved read-only service scope",
                    }))
                }
            }
        }
    }
}

impl fmt::Display for ServiceBindingScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

fn is_forbidden_write_scope_str(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.starts_with("trade:")
        || lower.starts_with("trade.")
        || lower.starts_with("order:")
        || lower.starts_with("order.")
        || lower.starts_with("money:")
        || lower.starts_with("money.")
        || lower.starts_with("transfer:")
        || lower.starts_with("transfer.")
        || lower.ends_with(":write")
        || lower.ends_with(".write")
        || lower.ends_with(":modify")
        || lower.ends_with(".modify")
        || lower.ends_with(":execute")
        || lower.ends_with(".execute")
        || lower.ends_with(":execute_order")
        || lower.ends_with(".execute_order")
        || lower.contains(":trade")
        || lower.contains(":order")
        || lower.contains(":write")
}

/// Lifecycle status of a personal read-only service binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceConnectionStatus {
    Connected,
    Expired,
    Revoked,
    Unavailable,
}

impl ServiceConnectionStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::Expired => "expired",
            Self::Revoked => "revoked",
            Self::Unavailable => "unavailable",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, ServiceBindingError> {
        match raw {
            "connected" => Ok(Self::Connected),
            "expired" => Ok(Self::Expired),
            "revoked" => Ok(Self::Revoked),
            "unavailable" => Ok(Self::Unavailable),
            _ => Err(ServiceBindingError::CorruptData(
                "invalid service connection status",
            )),
        }
    }
}

/// Availability status of the backing OS credential store or synthetic vault entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultStatus {
    Available,
    Unavailable,
    Revoked,
}

impl VaultStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Unavailable => "unavailable",
            Self::Revoked => "revoked",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, ServiceBindingError> {
        match raw {
            "available" => Ok(Self::Available),
            "unavailable" => Ok(Self::Unavailable),
            "revoked" => Ok(Self::Revoked),
            _ => Err(ServiceBindingError::CorruptData("invalid vault status")),
        }
    }
}

/// Opaque credential-broker vault handle matching `^vlt_[a-z0-9][a-z0-9_.-]*$`.
///
/// Never carries raw credentials, tokens, passwords or path traversal segments.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct VaultRef(String);

impl VaultRef {
    pub fn parse(raw: impl AsRef<str>) -> Result<Self, ServiceBindingError> {
        let value = raw.as_ref();
        if value.len() < 5 || value.len() > MAX_IDENTIFIER_LEN {
            return Err(ServiceBindingError::Validation(ServiceValidationError {
                field: "vault_ref",
                code: "invalid_vault_ref",
                detail: "vault_ref must match ^vlt_[a-z0-9][a-z0-9_.-]*$ (5..=128 chars)",
            }));
        }
        let Some(rest) = value.strip_prefix("vlt_") else {
            return Err(ServiceBindingError::Validation(ServiceValidationError {
                field: "vault_ref",
                code: "invalid_vault_ref",
                detail: "vault_ref must start with 'vlt_'",
            }));
        };
        let bytes = rest.as_bytes();
        let Some((&first, tail)) = bytes.split_first() else {
            return Err(ServiceBindingError::Validation(ServiceValidationError {
                field: "vault_ref",
                code: "invalid_vault_ref",
                detail: "vault_ref must match ^vlt_[a-z0-9][a-z0-9_.-]*$",
            }));
        };
        if !(first.is_ascii_lowercase() || first.is_ascii_digit())
            || !tail.iter().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
            })
            || value.contains("..")
        {
            return Err(ServiceBindingError::Validation(ServiceValidationError {
                field: "vault_ref",
                code: "invalid_vault_ref",
                detail: "vault_ref must match ^vlt_[a-z0-9][a-z0-9_.-]*$ without '..'",
            }));
        }
        if contains_sensitive_marker(value) || value.to_ascii_lowercase().contains("credential") {
            return Err(ServiceBindingError::Validation(ServiceValidationError {
                field: "vault_ref",
                code: "credential_material_rejected",
                detail: "vault_ref must be an opaque handle without credential-shaped content",
            }));
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for VaultRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for VaultRef {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Sanitized policy outcome for a recorded service activity entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceActivityOutcome {
    Allowed,
    Denied,
    Revoked,
    Unavailable,
}

impl ServiceActivityOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::Denied => "denied",
            Self::Revoked => "revoked",
            Self::Unavailable => "unavailable",
        }
    }

    fn parse(raw: &str) -> Result<Self, ServiceBindingError> {
        match raw {
            "allowed" => Ok(Self::Allowed),
            "denied" => Ok(Self::Denied),
            "revoked" => Ok(Self::Revoked),
            "unavailable" => Ok(Self::Unavailable),
            _ => Err(ServiceBindingError::CorruptData(
                "invalid service activity outcome",
            )),
        }
    }
}

/// Sanitized service activity entry free of raw holdings or credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceActivityEntry {
    pub activity_id: String,
    pub binding_id: String,
    pub actor_principal_id: Option<String>,
    pub bot_id: Option<String>,
    pub room_id: Option<String>,
    pub run_id: Option<String>,
    pub outcome: ServiceActivityOutcome,
    pub summary: String,
    pub policy_version: u64,
    pub occurred_at: String,
}

/// Wire-compatible processing destination descriptor matching `contracts/openapi.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessingDestinationWire {
    pub kind: String,
    pub endpoint_id: Option<String>,
    pub destination_id: Option<String>,
    pub provider_id: Option<String>,
}

/// Wire-compatible local-only processing policy persisted on a `ServiceBinding`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceProcessingPolicy {
    pub default_destination: ProcessingDestinationWire,
    pub allowed_local_endpoints: Vec<String>,
    pub selected_external_destinations: Vec<String>,
    pub paid_api_opt_in: bool,
    pub paid_api_disabled_in_v1: bool,
}

impl Default for ServiceProcessingPolicy {
    fn default() -> Self {
        Self {
            default_destination: ProcessingDestinationWire {
                kind: "local".to_owned(),
                endpoint_id: Some("local_anvil".to_owned()),
                destination_id: None,
                provider_id: None,
            },
            allowed_local_endpoints: vec!["local_anvil".to_owned()],
            selected_external_destinations: Vec::new(),
            paid_api_opt_in: false,
            paid_api_disabled_in_v1: true,
        }
    }
}

impl ServiceProcessingPolicy {
    pub fn validate(&self) -> Result<(), ServiceBindingError> {
        if !self.paid_api_disabled_in_v1 || self.paid_api_opt_in {
            return Err(ServiceBindingError::Validation(ServiceValidationError {
                field: "processing_policy",
                code: "paid_api_disabled_in_v1",
                detail: "paid AI processing destinations are disabled in v1",
            }));
        }
        if self.default_destination.kind != "local" {
            return Err(ServiceBindingError::Validation(ServiceValidationError {
                field: "processing_policy",
                code: "local_destination_required",
                detail: "default processing destination must remain local in v1",
            }));
        }
        if self.default_destination.destination_id.is_some()
            || self.default_destination.provider_id.is_some()
        {
            return Err(ServiceBindingError::Validation(ServiceValidationError {
                field: "processing_policy",
                code: "invalid_local_destination_fields",
                detail: "local processing destinations must leave destination_id and provider_id null",
            }));
        }
        let Some(endpoint_id) = self.default_destination.endpoint_id.as_deref() else {
            return Err(ServiceBindingError::Validation(ServiceValidationError {
                field: "processing_policy",
                code: "invalid_local_endpoint",
                detail: "local processing destination requires an endpoint_id",
            }));
        };
        if !is_valid_lowercase_id(endpoint_id)
            || !self
                .allowed_local_endpoints
                .iter()
                .any(|item| item == endpoint_id)
        {
            return Err(ServiceBindingError::Validation(ServiceValidationError {
                field: "processing_policy",
                code: "invalid_local_endpoint",
                detail: "default local endpoint must be listed in allowed_local_endpoints",
            }));
        }
        if self
            .allowed_local_endpoints
            .iter()
            .any(|item| !is_valid_lowercase_id(item))
            || self
                .selected_external_destinations
                .iter()
                .any(|item| !is_valid_lowercase_id(item))
        {
            return Err(ServiceBindingError::Validation(ServiceValidationError {
                field: "processing_policy",
                code: "invalid_destination_identifier",
                detail: "destination identifiers must be valid lowercase ASCII identifiers",
            }));
        }
        let unique_local: BTreeSet<&str> = self
            .allowed_local_endpoints
            .iter()
            .map(String::as_str)
            .collect();
        let unique_external: BTreeSet<&str> = self
            .selected_external_destinations
            .iter()
            .map(String::as_str)
            .collect();
        if unique_local.len() != self.allowed_local_endpoints.len()
            || unique_external.len() != self.selected_external_destinations.len()
        {
            return Err(ServiceBindingError::Validation(ServiceValidationError {
                field: "processing_policy",
                code: "duplicate_destination_entries",
                detail: "allowed_local_endpoints and selected_external_destinations must not contain duplicates",
            }));
        }
        Ok(())
    }
}

/// Persisted owner-scoped read-only `ServiceBinding`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceBinding {
    pub binding_id: String,
    pub owner_principal_id: String,
    pub provider: ServiceProviderKind,
    pub account_ref: String,
    pub account_label: String,
    pub granted_scopes: Vec<ServiceBindingScope>,
    pub read_only: bool,
    pub status: ServiceConnectionStatus,
    pub vault_ref: VaultRef,
    pub vault_status: VaultStatus,
    pub permitted_bot_ids: Vec<String>,
    pub permitted_room_ids: Vec<String>,
    pub processing_policy: ServiceProcessingPolicy,
    pub expires_at: Option<String>,
    pub revoked_at: Option<String>,
    pub policy_version: u64,
    pub revision: u64,
    pub recent_activity: Vec<ServiceActivityEntry>,
    pub created_at: String,
    pub updated_at: String,
}

/// Optimistic-concurrency and privacy conflict codes matching `PrivacyConflictProblem`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivacyConflictCode {
    StaleRevision,
    ApprovalInvalidated,
    ConflictingIdempotencyKey,
    PolicyChanged,
}

impl PrivacyConflictCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StaleRevision => "stale_revision",
            Self::ApprovalInvalidated => "approval_invalidated",
            Self::ConflictingIdempotencyKey => "conflicting_idempotency_key",
            Self::PolicyChanged => "policy_changed",
        }
    }
}

/// Non-echoing field-level validation error (HTTP 400 `ValidationProblem`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceValidationError {
    pub field: &'static str,
    pub code: &'static str,
    pub detail: &'static str,
}

impl fmt::Display for ServiceValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {} ({})", self.field, self.detail, self.code)
    }
}

impl std::error::Error for ServiceValidationError {}

/// Controlled errors returned by [`ServiceBindingStore`].
/// Never echoes raw credentials or foreign binding previews.
#[derive(Debug)]
pub enum ServiceBindingError {
    Validation(ServiceValidationError),
    Unauthorized(Box<PolicyDenial>),
    Conflict {
        code: PrivacyConflictCode,
        detail: &'static str,
    },
    NotFound,
    CorruptData(&'static str),
    Storage(sqlx::Error),
}

impl fmt::Display for ServiceBindingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(err) => write!(f, "service binding validation failed: {err}"),
            Self::Unauthorized(denial) => write!(f, "{denial}"),
            Self::Conflict { code, detail } => {
                write!(f, "service binding conflict ({}): {detail}", code.as_str())
            }
            Self::NotFound => f.write_str("service binding was not found"),
            Self::CorruptData(detail) => write!(f, "corrupt service binding state: {detail}"),
            Self::Storage(_) => f.write_str("service binding storage operation failed"),
        }
    }
}

impl std::error::Error for ServiceBindingError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Validation(err) => Some(err),
            Self::Unauthorized(denial) => Some(denial),
            Self::Storage(err) => Some(err),
            Self::Conflict { .. } | Self::NotFound | Self::CorruptData(_) => None,
        }
    }
}

impl From<sqlx::Error> for ServiceBindingError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

/// Request to connect an owner-scoped read-only personal service binding.
///
/// Accepts only an opaque `vault_ref` (never a raw credential) and creates
/// zero automatic bot or room grants.
#[derive(Debug, Clone)]
pub struct ConnectServiceBindingRequest {
    pub binding_id: String,
    pub provider: ServiceProviderKind,
    pub account_ref: String,
    pub account_label: String,
    pub granted_scopes: Vec<String>,
    pub vault_ref: String,
    pub vault_status: VaultStatus,
    pub processing_policy: Option<ServiceProcessingPolicy>,
    pub expires_at: Option<String>,
    pub now: String,
    pub timestamp_epoch_ms: u64,
}

/// Owner-only optimistic-concurrency update to a `ServiceBinding`.
#[derive(Debug, Clone)]
pub struct UpdateServiceBindingRequest {
    pub expected_revision: Revision,
    pub account_label: Option<String>,
    pub granted_scopes: Option<Vec<String>>,
    /// Explicit per-bot scope grants. Each bot's scopes must be a non-empty
    /// subset of the binding's effective `granted_scopes`.
    pub bot_grants: Option<BTreeMap<BotId, Vec<String>>>,
    /// Convenience list of permitted bots; each receives the binding's current
    /// `granted_scopes` unless `bot_grants` is supplied.
    pub permitted_bot_ids: Option<Vec<BotId>>,
    pub permitted_room_ids: Option<Vec<RoomId>>,
    pub processing_policy: Option<ServiceProcessingPolicy>,
    /// `Some(None)` clears expiry; `Some(Some(ts))` sets expiry; `None` leaves unchanged.
    pub expires_at: Option<Option<String>>,
    pub vault_status: Option<VaultStatus>,
    pub renew_binding: bool,
    pub now: String,
    pub timestamp_epoch_ms: u64,
}

/// Owner-only immediate revocation request for a `ServiceBinding`.
#[derive(Debug, Clone)]
pub struct RevokeServiceBindingRequest {
    pub expected_revision: Revision,
    pub reason: Option<String>,
    pub now: String,
    pub timestamp_epoch_ms: u64,
}

/// Revocation receipt including updated monotonic epochs and invalidated disclosures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceBindingRevokeResult {
    pub binding: ServiceBinding,
    pub revocation_epoch: u64,
    pub policy_version: Revision,
    pub invalidated_disclosure_count: u64,
    pub revoked_at: String,
}

/// Request to authorize a read-only service invocation through
/// `initiating user ∩ room policy ∩ bot grants ∩ binding scopes ∩ approval`.
#[derive(Debug, Clone)]
pub struct ServiceInvocationRequest {
    pub caller: ResolvedCaller,
    pub binding_id: String,
    pub room_id: Option<RoomId>,
    pub initiating_user_scopes: BTreeSet<String>,
    pub room_policy_scopes: BTreeSet<String>,
    pub bot_grant_scopes: BTreeSet<String>,
    pub approval_scopes: BTreeSet<String>,
    pub requested_scopes: BTreeSet<String>,
    pub approval_granted_by_human: bool,
    pub approval_expired: bool,
    pub expected_policy_version: Revision,
    pub policy_revision_matches: bool,
    pub now: String,
    pub timestamp_epoch_ms: u64,
}

/// Authorized service invocation grant carrying only the opaque `vault_ref`
/// (never raw credentials), narrowed effective scopes and redacted audit record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceInvocationGrant {
    pub binding_id: String,
    pub provider: ServiceProviderKind,
    pub account_ref: String,
    pub vault_ref: VaultRef,
    pub policy_version: Revision,
    pub effective_scopes: BTreeSet<ServiceBindingScope>,
    pub granted_scopes: BTreeSet<ServiceBindingScope>,
    pub audit: PolicyAuditRecord,
}

/// Durable SQLite store for owner-scoped read-only `ServiceBinding` resources
/// and centralized [`PolicyService`] intersectional invocation enforcement.
#[derive(Debug, Clone)]
pub struct ServiceBindingStore {
    pool: SqlitePool,
    policy: PolicyService,
}

impl ServiceBindingStore {
    pub fn new(pool: SqlitePool, mode: PolicyMode) -> Self {
        Self {
            pool,
            policy: PolicyService::new(mode),
        }
    }

    pub const fn policy(&self) -> PolicyService {
        self.policy
    }

    /// Connects a new read-only `ServiceBinding` owned by the authenticated
    /// human caller with zero automatic bot or room grants (R003, R004).
    pub async fn connect(
        &self,
        caller: &ResolvedCaller,
        req: ConnectServiceBindingRequest,
    ) -> Result<ServiceBinding, ServiceBindingError> {
        if let Some(bot_attr) = caller.bot_attribution() {
            return Err(deny_direct(
                self.policy.mode(),
                PolicyDenialReason::BotMutationDenied,
                ProtectedSurface::Rest,
                OperationKind::Write,
                Some(caller.initiating_user_id().clone()),
                Some(bot_attr.acting_bot_id().clone()),
                Some(bot_attr.room_id().clone()),
                Some(bot_attr.originating_execution().clone()),
                None,
                initial_revision(),
                req.timestamp_epoch_ms,
            ));
        }
        if !caller.role().satisfies(PrincipalRole::Owner) {
            return Err(deny_direct(
                self.policy.mode(),
                PolicyDenialReason::InsufficientRole,
                ProtectedSurface::Rest,
                OperationKind::Write,
                Some(caller.initiating_user_id().clone()),
                None,
                None,
                None,
                None,
                initial_revision(),
                req.timestamp_epoch_ms,
            ));
        }

        validate_prefixed_identifier(&req.binding_id, "binding_id")?;
        validate_account_ref(&req.account_ref)?;
        validate_account_label(&req.account_label)?;
        let now_dt = validate_utc_timestamp(&req.now, "now")?;
        if let Some(expires_at) = req.expires_at.as_deref() {
            let expires_dt = validate_utc_timestamp(expires_at, "expires_at")?;
            if expires_dt <= now_dt {
                return Err(ServiceBindingError::Validation(ServiceValidationError {
                    field: "expires_at",
                    code: "expiry_in_past",
                    detail: "expires_at must be strictly after the current UTC timestamp",
                }));
            }
        }
        let vault_ref = VaultRef::parse(&req.vault_ref)?;
        let status = match req.vault_status {
            VaultStatus::Available => ServiceConnectionStatus::Connected,
            VaultStatus::Unavailable => ServiceConnectionStatus::Unavailable,
            VaultStatus::Revoked => {
                return Err(ServiceBindingError::Validation(ServiceValidationError {
                    field: "vault_status",
                    code: "invalid_initial_vault_status",
                    detail: "new service bindings cannot start in revoked vault_status",
                }));
            }
        };

        let parsed_scopes = parse_and_validate_provider_scopes(req.provider, &req.granted_scopes)?;
        let processing_policy = req.processing_policy.unwrap_or_default();
        processing_policy.validate()?;

        let scopes_json = serialize_scopes(&parsed_scopes)?;
        let policy_json = serde_json::to_string(&processing_policy).map_err(|_| {
            ServiceBindingError::CorruptData("failed to serialize processing policy")
        })?;

        let owner_id = caller.initiating_user_id();
        let mut connection = self.pool.acquire().await?;
        let mut tx = sqlx::Transaction::<sqlx::Sqlite>::begin(
            &mut *connection,
            Some(std::borrow::Cow::Borrowed("BEGIN IMMEDIATE")),
        )
        .await?;

        let (policy_version, revocation_epoch) =
            advance_policy_epoch(&mut tx, owner_id, false, false, &req.now).await?;

        let duplicate_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM service_bindings WHERE binding_id = ? OR vault_ref = ?)",
        )
        .bind(&req.binding_id)
        .bind(vault_ref.as_str())
        .fetch_one(&mut *tx)
        .await?;
        if duplicate_exists {
            let _ = tx.rollback().await;
            return Err(ServiceBindingError::Conflict {
                code: PrivacyConflictCode::ConflictingIdempotencyKey,
                detail: "a service binding with this binding_id or vault_ref already exists",
            });
        }

        let revocation_epoch_i64 = i64::try_from(revocation_epoch)
            .map_err(|_| ServiceBindingError::CorruptData("revocation_epoch overflow"))?;
        let policy_version_i64 = i64::try_from(policy_version.get())
            .map_err(|_| ServiceBindingError::CorruptData("policy_version overflow"))?;

        sqlx::query(
            "INSERT INTO service_bindings (
                 binding_id, owner_principal_id, provider, account_ref, account_label,
                 granted_scopes_json, read_only, status, vault_ref, vault_status,
                 processing_policy_json, expires_at, revoked_at, revocation_reason,
                 revocation_epoch, policy_version, revision, created_at, updated_at
             ) VALUES (?, ?, ?, ?, ?, ?, 1, ?, ?, ?, ?, ?, NULL, NULL, ?, ?, 1, ?, ?)",
        )
        .bind(&req.binding_id)
        .bind(owner_id.as_str())
        .bind(req.provider.as_str())
        .bind(&req.account_ref)
        .bind(&req.account_label)
        .bind(&scopes_json)
        .bind(status.as_str())
        .bind(vault_ref.as_str())
        .bind(req.vault_status.as_str())
        .bind(&policy_json)
        .bind(req.expires_at.as_deref())
        .bind(revocation_epoch_i64)
        .bind(policy_version_i64)
        .bind(&req.now)
        .bind(&req.now)
        .execute(&mut *tx)
        .await?;

        let binding = load_binding_by_id(&mut tx, &req.binding_id, Some(now_dt))
            .await?
            .ok_or(ServiceBindingError::CorruptData(
                "connected binding missing after insert",
            ))?;

        tx.commit().await?;
        Ok(binding)
    }

    /// Reads one owner-scoped `ServiceBinding`. Denies cross-principal and
    /// ungranted bot reads without leaking any identifying previews.
    pub async fn get(
        &self,
        caller: &ResolvedCaller,
        binding_id: &str,
        now: &str,
        timestamp_epoch_ms: u64,
    ) -> Result<ServiceBinding, ServiceBindingError> {
        validate_prefixed_identifier(binding_id, "binding_id")?;
        let now_dt = validate_utc_timestamp(now, "now")?;

        let mut connection = self.pool.acquire().await?;
        let Some(header) = load_binding_header(&mut connection, binding_id, Some(now_dt)).await?
        else {
            return Err(ServiceBindingError::NotFound);
        };

        let object = header_protected_object(&header, false)?;
        let policy_rev = Revision::new(header.policy_version)
            .map_err(|_| ServiceBindingError::CorruptData("invalid binding policy_version"))?;
        self.policy
            .authorize_object_access(
                caller,
                &object,
                None,
                OperationKind::Read,
                policy_rev,
                timestamp_epoch_ms,
            )
            .map_err(|denial| ServiceBindingError::Unauthorized(Box::new(denial)))?;

        hydrate_binding(&mut connection, header).await
    }

    /// Lists all service bindings owned by the authenticated human caller,
    /// filtered through [`PolicyService`] for defense-in-depth isolation.
    pub async fn list_for_owner(
        &self,
        caller: &ResolvedCaller,
        now: &str,
        timestamp_epoch_ms: u64,
    ) -> Result<Vec<ServiceBinding>, ServiceBindingError> {
        let now_dt = validate_utc_timestamp(now, "now")?;
        if let Some(bot_attr) = caller.bot_attribution() {
            return Err(deny_direct(
                self.policy.mode(),
                PolicyDenialReason::BotGrantRequired,
                ProtectedSurface::Rest,
                OperationKind::Read,
                Some(caller.initiating_user_id().clone()),
                Some(bot_attr.acting_bot_id().clone()),
                Some(bot_attr.room_id().clone()),
                Some(bot_attr.originating_execution().clone()),
                None,
                initial_revision(),
                timestamp_epoch_ms,
            ));
        }

        let mut connection = self.pool.acquire().await?;
        let headers = load_owner_binding_headers(
            &mut connection,
            caller.initiating_user_id().as_str(),
            Some(now_dt),
        )
        .await?;

        let policy_rev = headers
            .first()
            .and_then(|b| Revision::new(b.policy_version).ok())
            .unwrap_or_else(initial_revision);
        let ctx = PolicyEvalContext {
            room_context: None,
            operation: OperationKind::Read,
            policy_revision: policy_rev,
            timestamp_epoch_ms,
        };
        let authorized_headers = self
            .policy
            .filter_authorized(caller, headers, ctx, |header| {
                header_protected_object(header, false)
                    .unwrap_or_else(|_| deleted_placeholder_object(&header.binding_id))
            });

        let mut items = Vec::with_capacity(authorized_headers.len());
        for header in authorized_headers {
            items.push(hydrate_binding(&mut connection, header).await?);
        }
        Ok(items)
    }

    /// Updates scopes, explicit bot/room grants, safe label, expiry or vault
    /// availability for an owner-scoped `ServiceBinding` with optimistic
    /// concurrency (`expected_revision`).
    pub async fn update(
        &self,
        caller: &ResolvedCaller,
        binding_id: &str,
        req: UpdateServiceBindingRequest,
    ) -> Result<ServiceBinding, ServiceBindingError> {
        validate_prefixed_identifier(binding_id, "binding_id")?;
        let now_dt = validate_utc_timestamp(&req.now, "now")?;

        if req.bot_grants.is_some() && req.permitted_bot_ids.is_some() {
            return Err(ServiceBindingError::Validation(ServiceValidationError {
                field: "bot_grants",
                code: "ambiguous_bot_grants",
                detail: "provide either bot_grants or permitted_bot_ids, not both",
            }));
        }

        let has_any_change = req.account_label.is_some()
            || req.granted_scopes.is_some()
            || req.bot_grants.is_some()
            || req.permitted_bot_ids.is_some()
            || req.permitted_room_ids.is_some()
            || req.processing_policy.is_some()
            || req.expires_at.is_some()
            || req.vault_status.is_some()
            || req.renew_binding;
        if !has_any_change {
            return Err(ServiceBindingError::Validation(ServiceValidationError {
                field: "update",
                code: "empty_update",
                detail: "at least one mutable service binding field must be provided",
            }));
        }

        if let Some(label) = req.account_label.as_deref() {
            validate_account_label(label)?;
        }
        if let Some(Some(exp)) = req.expires_at.as_ref() {
            validate_utc_timestamp(exp, "expires_at")?;
        }
        if let Some(policy) = req.processing_policy.as_ref() {
            policy.validate()?;
        }

        let mut connection = self.pool.acquire().await?;
        let mut tx = sqlx::Transaction::<sqlx::Sqlite>::begin(
            &mut *connection,
            Some(std::borrow::Cow::Borrowed("BEGIN IMMEDIATE")),
        )
        .await?;

        let Some(existing) = load_binding_header(&mut tx, binding_id, None).await? else {
            let _ = tx.rollback().await;
            return Err(ServiceBindingError::NotFound);
        };

        let existing_policy_rev = Revision::new(existing.policy_version)
            .map_err(|_| ServiceBindingError::CorruptData("invalid binding policy_version"))?;
        // Authorize ownership, bot attribution, and role BEFORE checking revocation
        // so foreign callers cannot probe whether a binding is revoked.
        let object = header_protected_object(&existing, false)?;
        self.policy
            .authorize_object_access(
                caller,
                &object,
                None,
                OperationKind::Write,
                existing_policy_rev,
                req.timestamp_epoch_ms,
            )
            .map_err(|denial| ServiceBindingError::Unauthorized(Box::new(denial)))?;
        if existing.status == ServiceConnectionStatus::Revoked {
            let _ = tx.rollback().await;
            let revoked_object = header_protected_object(&existing, true)?;
            return Err(ServiceBindingError::Unauthorized(Box::new(
                self.policy
                    .authorize_object_access(
                        caller,
                        &revoked_object,
                        None,
                        OperationKind::Write,
                        existing_policy_rev,
                        req.timestamp_epoch_ms,
                    )
                    .expect_err("revoked binding write must deny"),
            )));
        }

        if existing.revision != req.expected_revision.get() {
            let _ = tx.rollback().await;
            return Err(ServiceBindingError::Conflict {
                code: PrivacyConflictCode::StaleRevision,
                detail: "expected_revision does not match the current service binding revision",
            });
        }

        let policy_changed = req.granted_scopes.is_some()
            || req.bot_grants.is_some()
            || req.permitted_bot_ids.is_some()
            || req.permitted_room_ids.is_some()
            || req.processing_policy.is_some()
            || req.expires_at.is_some()
            || req.renew_binding
            || req.vault_status.is_some();

        let next_scopes = match req.granted_scopes.as_ref() {
            Some(raw_scopes) => parse_and_validate_provider_scopes(existing.provider, raw_scopes)?,
            None => existing.granted_scopes.clone(),
        };
        let next_scope_set: BTreeSet<ServiceBindingScope> = next_scopes.iter().copied().collect();

        let next_label = req
            .account_label
            .unwrap_or_else(|| existing.account_label.clone());
        let next_processing_policy = req
            .processing_policy
            .unwrap_or_else(|| existing.processing_policy.clone());
        let next_expires_at = match req.expires_at {
            Some(updated) => updated,
            None => existing.expires_at.clone(),
        };
        let next_expires_dt = match next_expires_at.as_deref() {
            Some(exp) => Some(parse_persisted_utc_timestamp(exp)?),
            None => None,
        };
        if req.renew_binding && next_expires_dt.is_some_and(|exp_dt| exp_dt <= now_dt) {
            let _ = tx.rollback().await;
            return Err(ServiceBindingError::Validation(ServiceValidationError {
                field: "expires_at",
                code: "expiry_in_past",
                detail: "renewing a service binding requires expires_at to be absent or in the future",
            }));
        }
        let next_vault_status = match req.vault_status {
            Some(VaultStatus::Revoked) => {
                let _ = tx.rollback().await;
                return Err(ServiceBindingError::Validation(ServiceValidationError {
                    field: "vault_status",
                    code: "use_revoke_operation",
                    detail: "revoking a service binding requires the explicit revoke operation",
                }));
            }
            Some(status) => status,
            None => existing.vault_status,
        };
        let next_status = match next_vault_status {
            VaultStatus::Unavailable => ServiceConnectionStatus::Unavailable,
            VaultStatus::Available => {
                if next_expires_dt.is_some_and(|exp_dt| exp_dt <= now_dt) {
                    ServiceConnectionStatus::Expired
                } else {
                    ServiceConnectionStatus::Connected
                }
            }
            VaultStatus::Revoked => ServiceConnectionStatus::Revoked,
        };

        let owner_id = caller.initiating_user_id();
        let next_policy_version = if policy_changed {
            advance_policy_epoch(&mut tx, owner_id, true, false, &req.now)
                .await?
                .0
        } else {
            existing_policy_rev
        };
        let next_revision = existing
            .revision
            .checked_add(1)
            .ok_or(ServiceBindingError::CorruptData("revision overflow"))?;

        // Build validated replacement bot grants before narrowing parent binding scopes.
        let replacement_bot_grants: Option<BTreeMap<BotId, Vec<ServiceBindingScope>>> =
            if let Some(raw_grants) = req.bot_grants {
                let mut validated = BTreeMap::new();
                for (bot_id, raw_scopes) in raw_grants {
                    let scopes =
                        parse_and_validate_provider_scopes(existing.provider, &raw_scopes)?;
                    if !scopes.iter().all(|scope| next_scope_set.contains(scope)) {
                        let _ = tx.rollback().await;
                        return Err(ServiceBindingError::Validation(ServiceValidationError {
                            field: "bot_grants",
                            code: "bot_scope_exceeds_binding",
                            detail: "bot grant scopes must be a subset of the binding's granted_scopes",
                        }));
                    }
                    validated.insert(bot_id, scopes);
                }
                Some(validated)
            } else if let Some(bot_ids) = req.permitted_bot_ids {
                let mut validated = BTreeMap::new();
                for bot_id in bot_ids {
                    validated.insert(bot_id, next_scopes.clone());
                }
                Some(validated)
            } else if req.granted_scopes.is_some() {
                // Narrow existing bot grants so none exceed the new binding scopes.
                let current_grants = load_bot_grants_map(&mut tx, binding_id).await?;
                let mut narrowed = BTreeMap::new();
                for (bot_id, scopes) in current_grants {
                    let kept: Vec<ServiceBindingScope> = scopes
                        .into_iter()
                        .filter(|scope| next_scope_set.contains(scope))
                        .collect();
                    if !kept.is_empty() {
                        narrowed.insert(bot_id, kept);
                    }
                }
                Some(narrowed)
            } else {
                None
            };

        if let Some(room_ids) = req.permitted_room_ids.as_ref() {
            for room_id in room_ids {
                if !has_active_room_membership(&mut tx, room_id.as_str(), owner_id.as_str()).await?
                {
                    let _ = tx.rollback().await;
                    return Err(deny_direct(
                        self.policy.mode(),
                        PolicyDenialReason::RoomMembershipDenied,
                        ProtectedSurface::Rest,
                        OperationKind::Write,
                        Some(owner_id.clone()),
                        None,
                        Some(room_id.clone()),
                        None,
                        ResourceId::parse(binding_id).ok(),
                        existing_policy_rev,
                        req.timestamp_epoch_ms,
                    ));
                }
            }
        }

        // First clear bot grants that will be replaced so narrowing parent scopes never
        // leaves an out-of-range child grant.
        if replacement_bot_grants.is_some() {
            sqlx::query("DELETE FROM service_binding_bot_grants WHERE binding_id = ?")
                .bind(binding_id)
                .execute(&mut *tx)
                .await?;
        }

        let scopes_json = serialize_scopes(&next_scopes)?;
        let policy_json = serde_json::to_string(&next_processing_policy).map_err(|_| {
            ServiceBindingError::CorruptData("failed to serialize processing policy")
        })?;

        sqlx::query(
            "UPDATE service_bindings
             SET account_label = ?,
                 granted_scopes_json = ?,
                 status = ?,
                 vault_status = ?,
                 processing_policy_json = ?,
                 expires_at = ?,
                 policy_version = ?,
                 revision = ?,
                 updated_at = ?
             WHERE binding_id = ?",
        )
        .bind(&next_label)
        .bind(&scopes_json)
        .bind(next_status.as_str())
        .bind(next_vault_status.as_str())
        .bind(&policy_json)
        .bind(next_expires_at.as_deref())
        .bind(i64::try_from(next_policy_version.get()).unwrap_or(1))
        .bind(i64::try_from(next_revision).unwrap_or(1))
        .bind(&req.now)
        .bind(binding_id)
        .execute(&mut *tx)
        .await?;

        if let Some(grants) = replacement_bot_grants {
            for (bot_id, scopes) in grants {
                let grant_scopes_json = serialize_scopes(&scopes)?;
                sqlx::query(
                    "INSERT INTO service_binding_bot_grants (
                         binding_id, bot_id, granted_scopes_json,
                         granted_by_principal_id, policy_version, created_at, updated_at
                     ) VALUES (?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(binding_id)
                .bind(bot_id.as_str())
                .bind(&grant_scopes_json)
                .bind(owner_id.as_str())
                .bind(i64::try_from(next_policy_version.get()).unwrap_or(1))
                .bind(&req.now)
                .bind(&req.now)
                .execute(&mut *tx)
                .await?;
            }
        }

        if let Some(room_ids) = req.permitted_room_ids {
            sqlx::query("DELETE FROM service_binding_room_grants WHERE binding_id = ?")
                .bind(binding_id)
                .execute(&mut *tx)
                .await?;
            let unique_rooms: BTreeSet<RoomId> = room_ids.into_iter().collect();
            for room_id in unique_rooms {
                sqlx::query(
                    "INSERT INTO service_binding_room_grants (
                         binding_id, room_id, granted_by_principal_id, policy_version, created_at
                     ) VALUES (?, ?, ?, ?, ?)",
                )
                .bind(binding_id)
                .bind(room_id.as_str())
                .bind(owner_id.as_str())
                .bind(i64::try_from(next_policy_version.get()).unwrap_or(1))
                .bind(&req.now)
                .execute(&mut *tx)
                .await?;
            }
        }

        if policy_changed {
            sqlx::query(
                "UPDATE disclosure_proposals
                 SET status = 'invalidated',
                     invalidation_reason = 'service_binding_policy_changed',
                     revision = revision + 1,
                     updated_at = ?
                 WHERE source_binding_id = ?
                   AND status = 'pending'",
            )
            .bind(&req.now)
            .bind(binding_id)
            .execute(&mut *tx)
            .await?;
        }

        let updated = load_binding_by_id(&mut tx, binding_id, Some(now_dt))
            .await?
            .ok_or(ServiceBindingError::CorruptData(
                "updated binding missing after update",
            ))?;
        tx.commit().await?;
        Ok(updated)
    }

    /// Immediately revokes and disconnects an owner-scoped `ServiceBinding`,
    /// advancing monotonic revocation/policy epochs, clearing all bot and room
    /// grants, and invalidating pending disclosures bound to this service.
    pub async fn revoke(
        &self,
        caller: &ResolvedCaller,
        binding_id: &str,
        req: RevokeServiceBindingRequest,
    ) -> Result<ServiceBindingRevokeResult, ServiceBindingError> {
        validate_prefixed_identifier(binding_id, "binding_id")?;
        let now_dt = validate_utc_timestamp(&req.now, "now")?;
        if let Some(reason) = req.reason.as_deref() {
            if reason.chars().count() > MAX_REASON_LEN || reason.contains('\0') {
                return Err(ServiceBindingError::Validation(ServiceValidationError {
                    field: "reason",
                    code: "invalid_reason",
                    detail: "revocation reason must be at most 240 characters without NUL bytes",
                }));
            }
        }
        let sanitized_reason = req.reason.as_deref().map(redact_diagnostic_text);

        let mut connection = self.pool.acquire().await?;
        let mut tx = sqlx::Transaction::<sqlx::Sqlite>::begin(
            &mut *connection,
            Some(std::borrow::Cow::Borrowed("BEGIN IMMEDIATE")),
        )
        .await?;

        let Some(existing) = load_binding_header(&mut tx, binding_id, None).await? else {
            let _ = tx.rollback().await;
            return Err(ServiceBindingError::NotFound);
        };

        let existing_policy_rev = Revision::new(existing.policy_version)
            .map_err(|_| ServiceBindingError::CorruptData("invalid binding policy_version"))?;
        // Authorize ownership, bot attribution, and role BEFORE checking revocation
        // so foreign callers cannot probe whether a binding is revoked.
        let object = header_protected_object(&existing, false)?;
        self.policy
            .authorize_object_access(
                caller,
                &object,
                None,
                OperationKind::Delete,
                existing_policy_rev,
                req.timestamp_epoch_ms,
            )
            .map_err(|denial| ServiceBindingError::Unauthorized(Box::new(denial)))?;
        if existing.status == ServiceConnectionStatus::Revoked {
            let _ = tx.rollback().await;
            let revoked_object = header_protected_object(&existing, true)?;
            return Err(ServiceBindingError::Unauthorized(Box::new(
                self.policy
                    .authorize_object_access(
                        caller,
                        &revoked_object,
                        None,
                        OperationKind::Delete,
                        existing_policy_rev,
                        req.timestamp_epoch_ms,
                    )
                    .expect_err("revoked binding delete must deny"),
            )));
        }

        if existing.revision != req.expected_revision.get() {
            let _ = tx.rollback().await;
            return Err(ServiceBindingError::Conflict {
                code: PrivacyConflictCode::StaleRevision,
                detail: "expected_revision does not match the current service binding revision",
            });
        }

        let owner_id = caller.initiating_user_id();
        let (next_policy_version, next_revocation_epoch) =
            advance_policy_epoch(&mut tx, owner_id, true, true, &req.now).await?;
        let next_revision = existing
            .revision
            .checked_add(1)
            .ok_or(ServiceBindingError::CorruptData("revision overflow"))?;

        sqlx::query("DELETE FROM service_binding_bot_grants WHERE binding_id = ?")
            .bind(binding_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM service_binding_room_grants WHERE binding_id = ?")
            .bind(binding_id)
            .execute(&mut *tx)
            .await?;

        let next_revocation_epoch_i64 = i64::try_from(next_revocation_epoch)
            .map_err(|_| ServiceBindingError::CorruptData("revocation_epoch overflow"))?;
        let next_policy_version_i64 = i64::try_from(next_policy_version.get())
            .map_err(|_| ServiceBindingError::CorruptData("policy_version overflow"))?;
        let next_revision_i64 = i64::try_from(next_revision)
            .map_err(|_| ServiceBindingError::CorruptData("revision overflow"))?;

        sqlx::query(
            "UPDATE service_bindings
             SET status = 'revoked',
                 vault_status = 'revoked',
                 revoked_at = ?,
                 revocation_reason = ?,
                 revocation_epoch = ?,
                 policy_version = ?,
                 revision = ?,
                 updated_at = ?
             WHERE binding_id = ?",
        )
        .bind(&req.now)
        .bind(sanitized_reason.as_deref())
        .bind(next_revocation_epoch_i64)
        .bind(next_policy_version_i64)
        .bind(next_revision_i64)
        .bind(&req.now)
        .bind(binding_id)
        .execute(&mut *tx)
        .await?;

        let invalidated = sqlx::query(
            "UPDATE disclosure_proposals
             SET status = 'invalidated',
                 invalidation_reason = 'service_binding_revoked',
                 revision = revision + 1,
                 updated_at = ?
             WHERE source_binding_id = ?
               AND status = 'pending'",
        )
        .bind(&req.now)
        .bind(binding_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();

        append_activity(
            &mut tx,
            binding_id,
            Some(owner_id.as_str()),
            None,
            None,
            None,
            ServiceActivityOutcome::Revoked,
            "Service binding revoked and dependent bot/room grants cleared.",
            next_policy_version,
            &req.now,
        )
        .await?;

        let binding = load_binding_by_id(&mut tx, binding_id, Some(now_dt))
            .await?
            .ok_or(ServiceBindingError::CorruptData(
                "revoked binding missing after update",
            ))?;
        tx.commit().await?;

        Ok(ServiceBindingRevokeResult {
            binding,
            revocation_epoch: next_revocation_epoch,
            policy_version: next_policy_version,
            invalidated_disclosure_count: invalidated,
            revoked_at: req.now,
        })
    }

    /// Returns the owner's current monotonic `revocation_epoch` from
    /// `privacy_policy_epochs` ([`crate::INITIAL_REVOCATION_EPOCH`] when no
    /// policy epoch row exists yet, matching the schema `DEFAULT 1 CHECK
    /// (revocation_epoch >= 1)`).
    pub async fn current_owner_revocation_epoch(
        &self,
        owner_principal_id: &PrincipalId,
    ) -> Result<u64, ServiceBindingError> {
        let mut conn = self.pool.acquire().await?;
        let raw: Option<i64> = sqlx::query_scalar(
            "SELECT revocation_epoch
             FROM privacy_policy_epochs
             WHERE owner_principal_id = ?",
        )
        .bind(owner_principal_id.as_str())
        .fetch_optional(&mut *conn)
        .await?;
        match raw {
            Some(value) => {
                let epoch = u64::try_from(value)
                    .map_err(|_| ServiceBindingError::CorruptData("invalid revocation_epoch"))?;
                if epoch < crate::INITIAL_REVOCATION_EPOCH {
                    return Err(ServiceBindingError::CorruptData("invalid revocation_epoch"));
                }
                Ok(epoch)
            }
            None => Ok(crate::INITIAL_REVOCATION_EPOCH),
        }
    }

    /// Evaluates intersectional service invocation authorization strictly as:
    /// `initiating user ∩ room policy ∩ bot grants ∩ binding scopes ∩ approval`
    /// via [`PolicyService::evaluate_service_authorization`] (R005).
    ///
    /// Denies ungranted bots, cross-principal callers, revoked/expired/unavailable
    /// bindings, trading/write scopes, stale policy versions and missing human
    /// approvals without returning `vault_ref` or identifying previews.
    pub async fn authorize_invocation(
        &self,
        req: ServiceInvocationRequest,
    ) -> Result<ServiceInvocationGrant, ServiceBindingError> {
        validate_prefixed_identifier(&req.binding_id, "binding_id")?;
        let now_dt = validate_utc_timestamp(&req.now, "now")?;

        let mut connection = self.pool.acquire().await?;
        let mut tx = sqlx::Transaction::<sqlx::Sqlite>::begin(
            &mut *connection,
            Some(std::borrow::Cow::Borrowed("BEGIN IMMEDIATE")),
        )
        .await?;

        let Some(binding) = load_binding_header(&mut tx, &req.binding_id, Some(now_dt)).await?
        else {
            let _ = tx.rollback().await;
            return Err(ServiceBindingError::NotFound);
        };

        let binding_owner = PrincipalId::parse(&binding.owner_principal_id)
            .map_err(|_| ServiceBindingError::CorruptData("invalid binding owner principal id"))?;
        let binding_policy_rev = Revision::new(binding.policy_version)
            .map_err(|_| ServiceBindingError::CorruptData("invalid binding policy_version"))?;
        let object_id = ResourceId::parse(&binding.binding_id)
            .map_err(|_| ServiceBindingError::CorruptData("invalid binding resource id"))?;
        let bot_attr = req.caller.bot_attribution();

        // Cross-principal callers fail closed immediately without exposing
        // foreign revocation state, room/bot grants, or binding previews.
        if binding_owner != *req.caller.initiating_user_id() {
            let _ = tx.rollback().await;
            let domain_req = build_empty_scope_domain_request(
                &req,
                binding_owner,
                false,
                binding_policy_rev,
                object_id,
            );
            return Err(ServiceBindingError::Unauthorized(Box::new(
                self.policy
                    .evaluate_service_authorization(&domain_req)
                    .expect_err("cross-principal invocation must deny"),
            )));
        }

        // Revoked bindings always fail closed via PolicyService (preserving
        // BotCrossRoomAccessDenied precedence and matching the logged summary).
        if binding.status == ServiceConnectionStatus::Revoked
            || binding.vault_status == VaultStatus::Revoked
        {
            let domain_req = build_empty_scope_domain_request(
                &req,
                binding_owner,
                true,
                binding_policy_rev,
                object_id,
            );
            let denial = self
                .policy
                .evaluate_service_authorization(&domain_req)
                .expect_err("revoked binding invocation must deny");
            let summary = format!("Service invocation denied: {}.", denial.reason.as_str());
            append_activity(
                &mut tx,
                &binding.binding_id,
                Some(req.caller.initiating_user_id().as_str()),
                bot_attr.map(|a| a.acting_bot_id().as_str()),
                bot_attr
                    .map(|a| a.room_id().as_str())
                    .or_else(|| req.room_id.as_ref().map(RoomId::as_str)),
                bot_attr.map(|a| a.originating_execution().as_str()),
                ServiceActivityOutcome::Denied,
                &summary,
                binding_policy_rev,
                &req.now,
            )
            .await?;
            tx.commit().await?;
            return Err(ServiceBindingError::Unauthorized(Box::new(denial)));
        }

        // Fail closed when the backing vault is unavailable (R004 / D011).
        // `PolicyDenialReason` in `terminalq-domain` does not carry a separate
        // `VaultUnavailable` variant, so transient unavailability surfaces as
        // `BindingRevoked` on the policy denial while `service_binding_activity`
        // records `ServiceActivityOutcome::Unavailable` for operator inspection.
        if binding.vault_status == VaultStatus::Unavailable
            || binding.status == ServiceConnectionStatus::Unavailable
        {
            append_activity(
                &mut tx,
                &binding.binding_id,
                Some(req.caller.initiating_user_id().as_str()),
                bot_attr.map(|a| a.acting_bot_id().as_str()),
                bot_attr
                    .map(|a| a.room_id().as_str())
                    .or_else(|| req.room_id.as_ref().map(RoomId::as_str)),
                bot_attr.map(|a| a.originating_execution().as_str()),
                ServiceActivityOutcome::Unavailable,
                "Service invocation blocked: vault store unavailable.",
                binding_policy_rev,
                &req.now,
            )
            .await?;
            tx.commit().await?;
            return Err(deny_direct(
                self.policy.mode(),
                PolicyDenialReason::BindingRevoked,
                ProtectedSurface::ToolResult,
                OperationKind::ExecuteService,
                Some(req.caller.initiating_user_id().clone()),
                bot_attr.map(|a| a.acting_bot_id().clone()),
                bot_attr
                    .map(|a| a.room_id().clone())
                    .or_else(|| req.room_id.clone()),
                bot_attr.map(|a| a.originating_execution().clone()),
                Some(object_id),
                binding_policy_rev,
                req.timestamp_epoch_ms,
            ));
        }

        // Expiry was already evaluated with parsed `DateTime<Utc>` in `load_binding_header`.
        let binding_expired = binding.status == ServiceConnectionStatus::Expired;

        // Resolve execution room & verify persisted active room membership,
        // room grant, room privacy policy and bot grant.
        let effective_room_id = match (bot_attr, req.room_id.as_ref()) {
            (Some(attr), Some(requested)) if requested != attr.room_id() => {
                // Delegate directly to PolicyService so it emits BotCrossRoomAccessDenied.
                let _ = tx.rollback().await;
                let domain_req = build_empty_scope_domain_request(
                    &req,
                    binding_owner,
                    false,
                    binding_policy_rev,
                    object_id,
                );
                return Err(ServiceBindingError::Unauthorized(Box::new(
                    self.policy
                        .evaluate_service_authorization(&domain_req)
                        .expect_err("bot cross-room invocation must deny"),
                )));
            }
            (Some(attr), _) => Some(attr.room_id().clone()),
            (None, requested) => requested.cloned(),
        };

        let binding_scope_set: BTreeSet<ServiceBindingScope> =
            binding.granted_scopes.iter().copied().collect();

        // Check persisted active room membership + active room status + explicit room grant
        // + room privacy policy.
        let persisted_room_scopes: BTreeSet<ServiceBindingScope> = if let Some(room_id) =
            effective_room_id.as_ref()
        {
            if !has_active_room_membership(
                &mut tx,
                room_id.as_str(),
                req.caller.initiating_user_id().as_str(),
            )
            .await?
            {
                append_activity(
                        &mut tx,
                        &binding.binding_id,
                        Some(req.caller.initiating_user_id().as_str()),
                        bot_attr.map(|a| a.acting_bot_id().as_str()),
                        Some(room_id.as_str()),
                        bot_attr.map(|a| a.originating_execution().as_str()),
                        ServiceActivityOutcome::Denied,
                        "Service invocation denied: initiating user lacks active membership in an active room.",
                        binding_policy_rev,
                        &req.now,
                    )
                    .await?;
                tx.commit().await?;
                return Err(deny_direct(
                    self.policy.mode(),
                    PolicyDenialReason::RoomMembershipDenied,
                    ProtectedSurface::ToolResult,
                    OperationKind::ExecuteService,
                    Some(req.caller.initiating_user_id().clone()),
                    bot_attr.map(|a| a.acting_bot_id().clone()),
                    Some(room_id.clone()),
                    bot_attr.map(|a| a.originating_execution().clone()),
                    Some(object_id),
                    binding_policy_rev,
                    req.timestamp_epoch_ms,
                ));
            }

            let room_granted: bool = sqlx::query_scalar(
                "SELECT EXISTS(
                         SELECT 1 FROM service_binding_room_grants
                         WHERE binding_id = ? AND room_id = ?
                     )",
            )
            .bind(&binding.binding_id)
            .bind(room_id.as_str())
            .fetch_one(&mut *tx)
            .await?;

            let room_policy_allows_provider: bool = if room_granted {
                let row: Option<(i64, String)> = sqlx::query_as(
                    "SELECT allow_service_invocations, allowed_service_providers_json
                         FROM room_privacy_policies
                         WHERE room_id = ?",
                )
                .bind(room_id.as_str())
                .fetch_optional(&mut *tx)
                .await?;
                match row {
                    Some((1, providers_json)) => {
                        let providers: Vec<String> =
                            serde_json::from_str(&providers_json).unwrap_or_default();
                        providers.iter().any(|p| p == binding.provider.as_str())
                    }
                    _ => false,
                }
            } else {
                false
            };

            if room_granted && room_policy_allows_provider {
                binding_scope_set.clone()
            } else {
                BTreeSet::new()
            }
        } else {
            // Direct owner call outside a room uses the caller-supplied room_policy_scopes
            // intersected with binding scopes.
            binding_scope_set.clone()
        };

        // Check persisted active bot status (when registered in `bots`) and explicit bot grant.
        let persisted_bot_scopes: BTreeSet<ServiceBindingScope> = if let Some(attr) = bot_attr {
            let bot_status: Option<String> =
                sqlx::query_scalar("SELECT status FROM bots WHERE bot_id = ?")
                    .bind(attr.acting_bot_id().as_str())
                    .fetch_optional(&mut *tx)
                    .await?;
            if bot_status
                .as_deref()
                .is_some_and(|status| status != "active")
            {
                append_activity(
                    &mut tx,
                    &binding.binding_id,
                    Some(req.caller.initiating_user_id().as_str()),
                    Some(attr.acting_bot_id().as_str()),
                    Some(attr.room_id().as_str()),
                    Some(attr.originating_execution().as_str()),
                    ServiceActivityOutcome::Denied,
                    "Service invocation denied: acting bot is disabled.",
                    binding_policy_rev,
                    &req.now,
                )
                .await?;
                tx.commit().await?;
                return Err(deny_direct(
                    self.policy.mode(),
                    PolicyDenialReason::BotGrantRequired,
                    ProtectedSurface::ToolResult,
                    OperationKind::ExecuteService,
                    Some(req.caller.initiating_user_id().clone()),
                    Some(attr.acting_bot_id().clone()),
                    Some(attr.room_id().clone()),
                    Some(attr.originating_execution().clone()),
                    Some(object_id),
                    binding_policy_rev,
                    req.timestamp_epoch_ms,
                ));
            }

            let row: Option<String> = sqlx::query_scalar(
                "SELECT granted_scopes_json
                 FROM service_binding_bot_grants
                 WHERE binding_id = ? AND bot_id = ?",
            )
            .bind(&binding.binding_id)
            .bind(attr.acting_bot_id().as_str())
            .fetch_optional(&mut *tx)
            .await?;
            match row {
                Some(json) => parse_persisted_scopes(&json)?
                    .into_iter()
                    .filter(|scope| binding_scope_set.contains(scope))
                    .collect(),
                None => {
                    // Explicit ungranted bot invocation fails closed immediately.
                    append_activity(
                        &mut tx,
                        &binding.binding_id,
                        Some(req.caller.initiating_user_id().as_str()),
                        Some(attr.acting_bot_id().as_str()),
                        Some(attr.room_id().as_str()),
                        Some(attr.originating_execution().as_str()),
                        ServiceActivityOutcome::Denied,
                        "Service invocation denied: bot has no explicit grant on this binding.",
                        binding_policy_rev,
                        &req.now,
                    )
                    .await?;
                    tx.commit().await?;
                    return Err(deny_direct(
                        self.policy.mode(),
                        PolicyDenialReason::BotGrantRequired,
                        ProtectedSurface::ToolResult,
                        OperationKind::ExecuteService,
                        Some(req.caller.initiating_user_id().clone()),
                        Some(attr.acting_bot_id().clone()),
                        Some(attr.room_id().clone()),
                        Some(attr.originating_execution().clone()),
                        Some(object_id),
                        binding_policy_rev,
                        req.timestamp_epoch_ms,
                    ));
                }
            }
        } else {
            binding_scope_set.clone()
        };

        // Validate requested scopes before evaluating intersection, forwarding
        // forbidden/unsupported scopes into PolicyService so audit reasons stay canonical.
        let (requested_fine, requested_domain) =
            parse_requested_scopes_for_policy(&req.requested_scopes);
        let initiating_fine = parse_valid_scopes_subset(&req.initiating_user_scopes);
        let room_req_fine = parse_valid_scopes_subset(&req.room_policy_scopes);
        let bot_req_fine = parse_valid_scopes_subset(&req.bot_grant_scopes);
        let approval_fine = parse_valid_scopes_subset(&req.approval_scopes);

        // Intersect persisted durable grants with runtime-supplied policy slices
        // (runtime slices can only narrow, never expand).
        let effective_room_fine: BTreeSet<ServiceBindingScope> = persisted_room_scopes
            .intersection(&room_req_fine)
            .copied()
            .collect();
        let effective_bot_fine: BTreeSet<ServiceBindingScope> = persisted_bot_scopes
            .intersection(&bot_req_fine)
            .copied()
            .collect();

        // Exact fine-grained 5-way intersection:
        // initiating_user ∩ room_policy ∩ bot_grants ∩ binding_scopes ∩ approval
        let fine_grained_effective: BTreeSet<ServiceBindingScope> = initiating_fine
            .iter()
            .copied()
            .filter(|scope| {
                effective_room_fine.contains(scope)
                    && effective_bot_fine.contains(scope)
                    && binding_scope_set.contains(scope)
                    && approval_fine.contains(scope)
            })
            .collect();

        let fine_grained_allowed = requested_fine.as_ref().is_some_and(|requested| {
            !requested.is_empty() && requested.is_subset(&fine_grained_effective)
        });

        let domain_req = ServiceAuthorizationRequest {
            caller: req.caller.clone(),
            binding_owner,
            binding_revoked: false,
            initiating_user_scopes: to_domain_scope_set(&initiating_fine),
            room_policy_scopes: to_domain_scope_set(&effective_room_fine),
            bot_grant_scopes: if fine_grained_allowed {
                to_domain_scope_set(&effective_bot_fine)
            } else {
                // Force PolicyService::evaluate_service_authorization to reject
                // mismatched fine-grained scopes (e.g. portfolio:positions:read vs
                // portfolio:balances:read) with ScopeIntersectionDenied.
                BTreeSet::new()
            },
            binding_scopes: to_domain_scope_set(&binding_scope_set),
            approval_scopes: to_domain_scope_set(&approval_fine),
            requested_scopes: requested_domain,
            approval_granted_by_human: req.approval_granted_by_human,
            approval_expired: req.approval_expired || binding_expired,
            policy_revision_matches: req.policy_revision_matches
                && req.expected_policy_version == binding_policy_rev,
            room_id: req.room_id.clone(),
            object_id: Some(object_id),
            policy_revision: binding_policy_rev,
            timestamp_epoch_ms: req.timestamp_epoch_ms,
        };

        match self.policy.evaluate_service_authorization(&domain_req) {
            Ok(grant) => {
                let granted_fine = requested_fine.expect("allowed invocation has valid scopes");
                append_activity(
                    &mut tx,
                    &binding.binding_id,
                    Some(req.caller.initiating_user_id().as_str()),
                    bot_attr.map(|a| a.acting_bot_id().as_str()),
                    effective_room_id.as_ref().map(RoomId::as_str),
                    bot_attr.map(|a| a.originating_execution().as_str()),
                    ServiceActivityOutcome::Allowed,
                    "Authorized read-only service invocation via intersectional policy check.",
                    binding_policy_rev,
                    &req.now,
                )
                .await?;
                tx.commit().await?;
                Ok(ServiceInvocationGrant {
                    binding_id: binding.binding_id,
                    provider: binding.provider,
                    account_ref: binding.account_ref,
                    vault_ref: binding.vault_ref,
                    policy_version: binding_policy_rev,
                    effective_scopes: fine_grained_effective,
                    granted_scopes: granted_fine,
                    audit: grant.audit,
                })
            }
            Err(denial) => {
                let summary = format!("Service invocation denied: {}.", denial.reason.as_str());
                append_activity(
                    &mut tx,
                    &binding.binding_id,
                    Some(req.caller.initiating_user_id().as_str()),
                    bot_attr.map(|a| a.acting_bot_id().as_str()),
                    effective_room_id.as_ref().map(RoomId::as_str),
                    bot_attr.map(|a| a.originating_execution().as_str()),
                    ServiceActivityOutcome::Denied,
                    &summary,
                    binding_policy_rev,
                    &req.now,
                )
                .await?;
                tx.commit().await?;
                Err(ServiceBindingError::Unauthorized(Box::new(denial)))
            }
        }
    }
}

fn build_empty_scope_domain_request(
    req: &ServiceInvocationRequest,
    binding_owner: PrincipalId,
    binding_revoked: bool,
    binding_policy_rev: Revision,
    object_id: ResourceId,
) -> ServiceAuthorizationRequest {
    ServiceAuthorizationRequest {
        caller: req.caller.clone(),
        binding_owner,
        binding_revoked,
        initiating_user_scopes: BTreeSet::new(),
        room_policy_scopes: BTreeSet::new(),
        bot_grant_scopes: BTreeSet::new(),
        binding_scopes: BTreeSet::new(),
        approval_scopes: BTreeSet::new(),
        requested_scopes: BTreeSet::new(),
        approval_granted_by_human: req.approval_granted_by_human,
        approval_expired: req.approval_expired,
        policy_revision_matches: req.policy_revision_matches,
        room_id: req.room_id.clone(),
        object_id: Some(object_id),
        policy_revision: binding_policy_rev,
        timestamp_epoch_ms: req.timestamp_epoch_ms,
    }
}

fn parse_requested_scopes_for_policy(
    raw: &BTreeSet<String>,
) -> (
    Option<BTreeSet<ServiceBindingScope>>,
    BTreeSet<DomainServiceScope>,
) {
    if raw.is_empty() {
        return (None, BTreeSet::new());
    }
    let mut fine = BTreeSet::new();
    let mut domain = BTreeSet::new();
    let mut all_valid = true;
    for scope in raw {
        match ServiceBindingScope::parse(scope) {
            Ok(parsed) => {
                fine.insert(parsed);
                domain.insert(parsed.to_domain_scope());
            }
            Err(_) => {
                all_valid = false;
                let normalized = scope.trim().replace(':', ".");
                let fallback = DomainServiceScope::parse(&normalized).unwrap_or_else(|_| {
                    if is_forbidden_write_scope_str(scope) {
                        DomainServiceScope::parse("trade.write").expect("valid fallback scope")
                    } else {
                        DomainServiceScope::parse("unsupported.scope")
                            .expect("valid fallback scope")
                    }
                });
                domain.insert(fallback);
            }
        }
    }
    (if all_valid { Some(fine) } else { None }, domain)
}

fn parse_valid_scopes_subset(raw: &BTreeSet<String>) -> BTreeSet<ServiceBindingScope> {
    raw.iter()
        .filter_map(|scope| ServiceBindingScope::parse(scope).ok())
        .collect()
}

fn to_domain_scope_set(scopes: &BTreeSet<ServiceBindingScope>) -> BTreeSet<DomainServiceScope> {
    scopes.iter().map(|scope| scope.to_domain_scope()).collect()
}

fn header_protected_object(
    header: &ServiceBindingHeader,
    revoked_as_deleted: bool,
) -> Result<ProtectedObject, ServiceBindingError> {
    let resource_id = ResourceId::parse(&header.binding_id)
        .map_err(|_| ServiceBindingError::CorruptData("invalid binding_id"))?;
    let owner = PrincipalId::parse(&header.owner_principal_id)
        .map_err(|_| ServiceBindingError::CorruptData("invalid owner_principal_id"))?;
    let mut object = ProtectedObject::private(resource_id, ProtectedSurface::Rest, owner);
    if revoked_as_deleted {
        object.visibility = terminalq_domain::policy::ObjectVisibility::DeletedOrRevoked;
    }
    Ok(object)
}

fn deleted_placeholder_object(binding_id: &str) -> ProtectedObject {
    let resource_id = ResourceId::parse(binding_id)
        .unwrap_or_else(|_| ResourceId::parse("bnd_invalid").expect("static id"));
    ProtectedObject {
        object_id: resource_id,
        surface: ProtectedSurface::Rest,
        visibility: terminalq_domain::policy::ObjectVisibility::DeletedOrRevoked,
        required_read_role: terminalq_domain::policy::PrincipalRole::Owner,
        required_write_role: terminalq_domain::policy::PrincipalRole::Owner,
    }
}

#[allow(clippy::too_many_arguments)]
fn deny_direct(
    mode: PolicyMode,
    reason: PolicyDenialReason,
    surface: ProtectedSurface,
    operation: OperationKind,
    principal_id: Option<PrincipalId>,
    acting_bot_id: Option<BotId>,
    room_id: Option<RoomId>,
    originating_execution: Option<BotRunId>,
    object_id: Option<ResourceId>,
    policy_revision: Revision,
    timestamp_epoch_ms: u64,
) -> ServiceBindingError {
    ServiceBindingError::Unauthorized(Box::new(PolicyDenial::new(
        reason,
        PolicyAuditRecord {
            outcome: PolicyOutcome::Deny,
            reason: Some(reason),
            mode,
            surface,
            operation,
            principal_id,
            acting_bot_id,
            room_id,
            originating_execution,
            object_id,
            destination_kind: None,
            policy_revision,
            timestamp_epoch_ms,
        },
    )))
}

async fn has_active_room_membership(
    connection: &mut SqliteConnection,
    room_id: &str,
    principal_id: &str,
) -> Result<bool, ServiceBindingError> {
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1
             FROM room_members AS rm
             JOIN room_member_details AS rmd
               ON rmd.room_id = rm.room_id AND rmd.principal_id = rm.principal_id
             JOIN room_settings AS rs
               ON rs.room_id = rm.room_id
             WHERE rm.room_id = ?
               AND rm.principal_id = ?
               AND rmd.status = 'active'
               AND rs.room_status = 'active'
         )",
    )
    .bind(room_id)
    .bind(principal_id)
    .fetch_one(&mut *connection)
    .await?;
    Ok(active)
}

async fn advance_policy_epoch(
    connection: &mut SqliteConnection,
    owner_id: &PrincipalId,
    bump_policy: bool,
    bump_revocation: bool,
    now: &str,
) -> Result<(Revision, u64), ServiceBindingError> {
    let policy_delta = i64::from(bump_policy);
    let revocation_delta = i64::from(bump_revocation);

    let updated: Option<(i64, i64)> = sqlx::query_as(
        "UPDATE privacy_policy_epochs
         SET policy_version = policy_version + ?,
             revocation_epoch = revocation_epoch + ?,
             updated_at = ?
         WHERE owner_principal_id = ?
         RETURNING policy_version, revocation_epoch",
    )
    .bind(policy_delta)
    .bind(revocation_delta)
    .bind(now)
    .bind(owner_id.as_str())
    .fetch_optional(&mut *connection)
    .await?;

    let (policy_version, revocation_epoch) = match updated {
        Some(pair) => pair,
        None => {
            let initial_policy = 1 + policy_delta;
            let initial_revocation_base =
                i64::try_from(crate::INITIAL_REVOCATION_EPOCH).map_err(|_| {
                    ServiceBindingError::CorruptData("invalid initial revocation_epoch")
                })?;
            let initial_revocation = initial_revocation_base
                .checked_add(revocation_delta)
                .ok_or(ServiceBindingError::CorruptData(
                    "revocation_epoch overflow",
                ))?;
            sqlx::query_as(
                "INSERT INTO privacy_policy_epochs (
                     owner_principal_id, policy_version, revocation_epoch, updated_at
                 ) VALUES (?, ?, ?, ?)
                 RETURNING policy_version, revocation_epoch",
            )
            .bind(owner_id.as_str())
            .bind(initial_policy)
            .bind(initial_revocation)
            .bind(now)
            .fetch_one(&mut *connection)
            .await?
        }
    };

    let rev = Revision::from_i64(policy_version)
        .map_err(|_| ServiceBindingError::CorruptData("invalid policy_version epoch"))?;
    let epoch = u64::try_from(revocation_epoch)
        .map_err(|_| ServiceBindingError::CorruptData("invalid revocation_epoch"))?;
    if epoch < crate::INITIAL_REVOCATION_EPOCH {
        return Err(ServiceBindingError::CorruptData("invalid revocation_epoch"));
    }
    Ok((rev, epoch))
}

#[allow(clippy::too_many_arguments)]
async fn append_activity(
    connection: &mut SqliteConnection,
    binding_id: &str,
    actor_principal_id: Option<&str>,
    bot_id: Option<&str>,
    room_id: Option<&str>,
    run_id: Option<&str>,
    outcome: ServiceActivityOutcome,
    summary: &str,
    policy_version: Revision,
    occurred_at: &str,
) -> Result<(), ServiceBindingError> {
    let safe_summary = redact_diagnostic_text(summary);
    let truncated: String = safe_summary
        .chars()
        .take(MAX_ACTIVITY_SUMMARY_LEN)
        .collect();
    let mut seq: i64 =
        sqlx::query_scalar("SELECT COALESCE(MAX(rowid), 0) + 1 FROM service_binding_activity")
            .fetch_one(&mut *connection)
            .await?;
    let activity_id = loop {
        let candidate = format!("act_svc_{seq:012}");
        let taken: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM service_binding_activity WHERE activity_id = ?)",
        )
        .bind(&candidate)
        .fetch_one(&mut *connection)
        .await?;
        if !taken {
            break candidate;
        }
        seq = seq
            .checked_add(1)
            .ok_or(ServiceBindingError::CorruptData("activity id overflow"))?;
    };

    sqlx::query(
        "INSERT INTO service_binding_activity (
             activity_id, binding_id, actor_principal_id, bot_id, room_id,
             run_id, outcome, summary, policy_version, occurred_at
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&activity_id)
    .bind(binding_id)
    .bind(actor_principal_id)
    .bind(bot_id)
    .bind(room_id)
    .bind(run_id)
    .bind(outcome.as_str())
    .bind(&truncated)
    .bind(i64::try_from(policy_version.get()).unwrap_or(1))
    .bind(occurred_at)
    .execute(&mut *connection)
    .await?;
    Ok(())
}

async fn load_bot_grants_map(
    connection: &mut SqliteConnection,
    binding_id: &str,
) -> Result<BTreeMap<BotId, Vec<ServiceBindingScope>>, ServiceBindingError> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT bot_id, granted_scopes_json
         FROM service_binding_bot_grants
         WHERE binding_id = ?
         ORDER BY bot_id ASC",
    )
    .bind(binding_id)
    .fetch_all(&mut *connection)
    .await?;
    let mut map = BTreeMap::new();
    for (bot_id_raw, scopes_json) in rows {
        let bot_id = BotId::parse(&bot_id_raw)
            .map_err(|_| ServiceBindingError::CorruptData("invalid bot_id in grant"))?;
        let scopes = parse_persisted_scopes(&scopes_json)?;
        map.insert(bot_id, scopes);
    }
    Ok(map)
}

struct ServiceBindingHeader {
    binding_id: String,
    owner_principal_id: String,
    provider: ServiceProviderKind,
    account_ref: String,
    account_label: String,
    granted_scopes: Vec<ServiceBindingScope>,
    read_only: bool,
    status: ServiceConnectionStatus,
    vault_ref: VaultRef,
    vault_status: VaultStatus,
    processing_policy: ServiceProcessingPolicy,
    expires_at: Option<String>,
    revoked_at: Option<String>,
    policy_version: u64,
    revision: u64,
    created_at: String,
    updated_at: String,
}

fn decode_binding_header(
    row: &sqlx::sqlite::SqliteRow,
    now_for_expiry: Option<DateTime<Utc>>,
) -> Result<ServiceBindingHeader, ServiceBindingError> {
    let binding_id: String = row.try_get("binding_id")?;
    let owner_principal_id: String = row.try_get("owner_principal_id")?;
    let provider_raw: String = row.try_get("provider")?;
    let account_ref: String = row.try_get("account_ref")?;
    let account_label: String = row.try_get("account_label")?;
    let granted_scopes_json: String = row.try_get("granted_scopes_json")?;
    let read_only_int: i64 = row.try_get("read_only")?;
    let status_raw: String = row.try_get("status")?;
    let vault_ref_raw: String = row.try_get("vault_ref")?;
    let vault_status_raw: String = row.try_get("vault_status")?;
    let processing_policy_json: String = row.try_get("processing_policy_json")?;
    let expires_at: Option<String> = row.try_get("expires_at")?;
    let revoked_at: Option<String> = row.try_get("revoked_at")?;
    let policy_version_i64: i64 = row.try_get("policy_version")?;
    let revision_i64: i64 = row.try_get("revision")?;
    let created_at: String = row.try_get("created_at")?;
    let updated_at: String = row.try_get("updated_at")?;

    let provider = ServiceProviderKind::parse(&provider_raw)
        .map_err(|_| ServiceBindingError::CorruptData("invalid provider in service_bindings"))?;
    let granted_scopes = parse_persisted_scopes(&granted_scopes_json)?;
    let mut status = ServiceConnectionStatus::parse(&status_raw)?;
    if status == ServiceConnectionStatus::Connected {
        if let (Some(now_dt), Some(exp)) = (now_for_expiry, expires_at.as_deref()) {
            let exp_dt = parse_persisted_utc_timestamp(exp)?;
            if exp_dt <= now_dt {
                status = ServiceConnectionStatus::Expired;
            }
        }
    }
    let vault_ref = VaultRef::parse(&vault_ref_raw)
        .map_err(|_| ServiceBindingError::CorruptData("invalid vault_ref in service_bindings"))?;
    let vault_status = VaultStatus::parse(&vault_status_raw)?;
    let processing_policy: ServiceProcessingPolicy = serde_json::from_str(&processing_policy_json)
        .map_err(|_| {
            ServiceBindingError::CorruptData("invalid processing_policy_json in service_bindings")
        })?;
    let policy_version = u64::try_from(policy_version_i64)
        .map_err(|_| ServiceBindingError::CorruptData("invalid policy_version"))?;
    let revision = u64::try_from(revision_i64)
        .map_err(|_| ServiceBindingError::CorruptData("invalid revision"))?;

    Ok(ServiceBindingHeader {
        binding_id,
        owner_principal_id,
        provider,
        account_ref,
        account_label,
        granted_scopes,
        read_only: read_only_int == 1,
        status,
        vault_ref,
        vault_status,
        processing_policy,
        expires_at,
        revoked_at,
        policy_version,
        revision,
        created_at,
        updated_at,
    })
}

async fn load_binding_header(
    connection: &mut SqliteConnection,
    binding_id: &str,
    now_for_expiry: Option<DateTime<Utc>>,
) -> Result<Option<ServiceBindingHeader>, ServiceBindingError> {
    let row = sqlx::query(
        "SELECT binding_id, owner_principal_id, provider, account_ref, account_label,
                granted_scopes_json, read_only, status, vault_ref, vault_status,
                processing_policy_json, expires_at, revoked_at, policy_version,
                revision, created_at, updated_at
         FROM service_bindings
         WHERE binding_id = ?",
    )
    .bind(binding_id)
    .fetch_optional(&mut *connection)
    .await?;

    row.as_ref()
        .map(|row| decode_binding_header(row, now_for_expiry))
        .transpose()
}

async fn load_owner_binding_headers(
    connection: &mut SqliteConnection,
    owner_principal_id: &str,
    now_for_expiry: Option<DateTime<Utc>>,
) -> Result<Vec<ServiceBindingHeader>, ServiceBindingError> {
    let rows = sqlx::query(
        "SELECT binding_id, owner_principal_id, provider, account_ref, account_label,
                granted_scopes_json, read_only, status, vault_ref, vault_status,
                processing_policy_json, expires_at, revoked_at, policy_version,
                revision, created_at, updated_at
         FROM service_bindings
         WHERE owner_principal_id = ?
         ORDER BY created_at ASC, binding_id ASC",
    )
    .bind(owner_principal_id)
    .fetch_all(&mut *connection)
    .await?;

    rows.iter()
        .map(|row| decode_binding_header(row, now_for_expiry))
        .collect()
}

async fn hydrate_binding(
    connection: &mut SqliteConnection,
    header: ServiceBindingHeader,
) -> Result<ServiceBinding, ServiceBindingError> {
    let permitted_bot_ids: Vec<String> = sqlx::query_scalar(
        "SELECT bot_id FROM service_binding_bot_grants
         WHERE binding_id = ?
         ORDER BY bot_id ASC",
    )
    .bind(&header.binding_id)
    .fetch_all(&mut *connection)
    .await?;

    let permitted_room_ids: Vec<String> = sqlx::query_scalar(
        "SELECT room_id FROM service_binding_room_grants
         WHERE binding_id = ?
         ORDER BY room_id ASC",
    )
    .bind(&header.binding_id)
    .fetch_all(&mut *connection)
    .await?;

    let activity_rows = sqlx::query(
        "SELECT activity_id, binding_id, actor_principal_id, bot_id, room_id,
                run_id, outcome, summary, policy_version, occurred_at
         FROM service_binding_activity
         WHERE binding_id = ?
         ORDER BY occurred_at DESC, activity_id DESC
         LIMIT ?",
    )
    .bind(&header.binding_id)
    .bind(MAX_RECENT_ACTIVITY)
    .fetch_all(&mut *connection)
    .await?;

    let mut recent_activity = Vec::with_capacity(activity_rows.len());
    for act in activity_rows {
        let outcome_raw: String = act.try_get("outcome")?;
        let act_policy_v: i64 = act.try_get("policy_version")?;
        recent_activity.push(ServiceActivityEntry {
            activity_id: act.try_get("activity_id")?,
            binding_id: act.try_get("binding_id")?,
            actor_principal_id: act.try_get("actor_principal_id")?,
            bot_id: act.try_get("bot_id")?,
            room_id: act.try_get("room_id")?,
            run_id: act.try_get("run_id")?,
            outcome: ServiceActivityOutcome::parse(&outcome_raw)?,
            summary: act.try_get("summary")?,
            policy_version: u64::try_from(act_policy_v)
                .map_err(|_| ServiceBindingError::CorruptData("invalid activity policy_version"))?,
            occurred_at: act.try_get("occurred_at")?,
        });
    }

    Ok(ServiceBinding {
        binding_id: header.binding_id,
        owner_principal_id: header.owner_principal_id,
        provider: header.provider,
        account_ref: header.account_ref,
        account_label: header.account_label,
        granted_scopes: header.granted_scopes,
        read_only: header.read_only,
        status: header.status,
        vault_ref: header.vault_ref,
        vault_status: header.vault_status,
        permitted_bot_ids,
        permitted_room_ids,
        processing_policy: header.processing_policy,
        expires_at: header.expires_at,
        revoked_at: header.revoked_at,
        policy_version: header.policy_version,
        revision: header.revision,
        recent_activity,
        created_at: header.created_at,
        updated_at: header.updated_at,
    })
}

async fn load_binding_by_id(
    connection: &mut SqliteConnection,
    binding_id: &str,
    now_for_expiry: Option<DateTime<Utc>>,
) -> Result<Option<ServiceBinding>, ServiceBindingError> {
    let Some(header) = load_binding_header(connection, binding_id, now_for_expiry).await? else {
        return Ok(None);
    };
    Ok(Some(hydrate_binding(connection, header).await?))
}

fn parse_and_validate_provider_scopes(
    provider: ServiceProviderKind,
    raw_scopes: &[String],
) -> Result<Vec<ServiceBindingScope>, ServiceBindingError> {
    if raw_scopes.is_empty() {
        return Err(ServiceBindingError::Validation(ServiceValidationError {
            field: "granted_scopes",
            code: "empty_scopes",
            detail: "at least one read-only scope is required",
        }));
    }
    let mut deduped = BTreeSet::new();
    for raw in raw_scopes {
        let scope = ServiceBindingScope::parse(raw)?;
        if scope.provider() != provider {
            return Err(ServiceBindingError::Validation(ServiceValidationError {
                field: "granted_scopes",
                code: "provider_scope_mismatch",
                detail: "granted scopes must belong to the selected service provider",
            }));
        }
        deduped.insert(scope);
    }
    Ok(deduped.into_iter().collect())
}

fn parse_persisted_scopes(json: &str) -> Result<Vec<ServiceBindingScope>, ServiceBindingError> {
    let raw: Vec<String> = serde_json::from_str(json)
        .map_err(|_| ServiceBindingError::CorruptData("invalid granted_scopes_json"))?;
    let mut parsed = Vec::with_capacity(raw.len());
    for item in raw {
        parsed
            .push(ServiceBindingScope::parse(&item).map_err(|_| {
                ServiceBindingError::CorruptData("invalid persisted service scope")
            })?);
    }
    Ok(parsed)
}

fn serialize_scopes(scopes: &[ServiceBindingScope]) -> Result<String, ServiceBindingError> {
    let strings: Vec<&str> = scopes.iter().map(|s| s.as_str()).collect();
    serde_json::to_string(&strings)
        .map_err(|_| ServiceBindingError::CorruptData("failed to serialize scopes"))
}

fn validate_prefixed_identifier(
    value: &str,
    field: &'static str,
) -> Result<(), ServiceBindingError> {
    if value.len() < 3 || value.len() > MAX_IDENTIFIER_LEN {
        return Err(ServiceBindingError::Validation(ServiceValidationError {
            field,
            code: "invalid_identifier",
            detail: "identifier must match ^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$",
        }));
    }
    let Some((prefix, suffix)) = value.split_once('_') else {
        return Err(ServiceBindingError::Validation(ServiceValidationError {
            field,
            code: "invalid_identifier",
            detail: "identifier must contain a lowercase prefix and '_' separator",
        }));
    };
    let prefix_ok = !prefix.is_empty()
        && prefix.as_bytes()[0].is_ascii_lowercase()
        && prefix
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    let suffix_ok = !suffix.is_empty()
        && (suffix.as_bytes()[0].is_ascii_lowercase() || suffix.as_bytes()[0].is_ascii_digit())
        && suffix.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        });
    if !prefix_ok || !suffix_ok {
        return Err(ServiceBindingError::Validation(ServiceValidationError {
            field,
            code: "invalid_identifier",
            detail: "identifier must match ^[a-z][a-z0-9]*_[a-z0-9][a-z0-9_.-]*$",
        }));
    }
    Ok(())
}

fn is_valid_lowercase_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_IDENTIFIER_LEN
        && value.as_bytes()[0].is_ascii_lowercase()
        && value.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
}

fn validate_account_ref(value: &str) -> Result<(), ServiceBindingError> {
    if value.is_empty() || value.len() > MAX_IDENTIFIER_LEN {
        return Err(ServiceBindingError::Validation(ServiceValidationError {
            field: "account_ref",
            code: "invalid_account_ref",
            detail: "account_ref must match ^[a-z0-9][a-z0-9_.:-]{0,127}$",
        }));
    }
    let bytes = value.as_bytes();
    let first_ok = bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit();
    let all_ok = bytes.iter().all(|b| {
        b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b':' | b'-')
    });
    if !first_ok || !all_ok {
        return Err(ServiceBindingError::Validation(ServiceValidationError {
            field: "account_ref",
            code: "invalid_account_ref",
            detail: "account_ref must match ^[a-z0-9][a-z0-9_.:-]{0,127}$",
        }));
    }
    if contains_sensitive_marker(value) {
        return Err(ServiceBindingError::Validation(ServiceValidationError {
            field: "account_ref",
            code: "credential_material_rejected",
            detail: "account_ref must be a safe opaque reference without credential values",
        }));
    }
    Ok(())
}

fn validate_account_label(value: &str) -> Result<(), ServiceBindingError> {
    if value.trim().is_empty()
        || value.chars().count() > MAX_ACCOUNT_LABEL_LEN
        || value.contains('\0')
    {
        return Err(ServiceBindingError::Validation(ServiceValidationError {
            field: "account_label",
            code: "invalid_account_label",
            detail: "account_label must be 1..=120 non-blank characters",
        }));
    }
    if contains_sensitive_marker(value) {
        return Err(ServiceBindingError::Validation(ServiceValidationError {
            field: "account_label",
            code: "credential_material_rejected",
            detail: "account_label must not contain raw credentials or secret markers",
        }));
    }
    Ok(())
}

fn validate_utc_timestamp(
    value: &str,
    field: &'static str,
) -> Result<DateTime<Utc>, ServiceBindingError> {
    if !value.ends_with('Z') || value.len() < 20 {
        return Err(ServiceBindingError::Validation(ServiceValidationError {
            field,
            code: "invalid_timestamp",
            detail: "timestamp must be RFC 3339 UTC ending with Z",
        }));
    }
    let parsed = DateTime::parse_from_rfc3339(value).map_err(|_| {
        ServiceBindingError::Validation(ServiceValidationError {
            field,
            code: "invalid_timestamp",
            detail: "timestamp must be valid RFC 3339 UTC",
        })
    })?;
    if parsed.offset().local_minus_utc() != 0 {
        return Err(ServiceBindingError::Validation(ServiceValidationError {
            field,
            code: "invalid_timestamp",
            detail: "timestamp offset must be UTC (Z)",
        }));
    }
    Ok(parsed.with_timezone(&Utc))
}

fn parse_persisted_utc_timestamp(value: &str) -> Result<DateTime<Utc>, ServiceBindingError> {
    if !value.ends_with('Z') {
        return Err(ServiceBindingError::CorruptData(
            "persisted timestamp is not UTC",
        ));
    }
    let parsed = DateTime::parse_from_rfc3339(value)
        .map_err(|_| ServiceBindingError::CorruptData("invalid persisted UTC timestamp"))?;
    Ok(parsed.with_timezone(&Utc))
}
