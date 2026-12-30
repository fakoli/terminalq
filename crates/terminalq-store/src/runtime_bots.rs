//! Durable versioned bot definitions, room-narrowed grants and safe operator
//! disablement (`terminalq-03-runtime:T309`, R001, R005).
//!
//! Historical rows in `bot_versions` are strictly immutable. Room grants in
//! `bot_room_grants` narrow effective capabilities, tools and processing
//! destinations without overwriting declared bot capabilities. Disabling a bot
//! blocks new dispatches while keeping historical definitions, runs and audit
//! receipts inspectable.

#![forbid(unsafe_code)]

use chrono::DateTime;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{SqliteConnection, SqlitePool};
use std::collections::BTreeSet;
use std::fmt;
use terminalq_domain::bot::{
    BotCapability, BotDefinition, BotDefinitionError, BotDefinitionSpec, BotId, BotOutputType,
    BotVersion, DEFAULT_LOCAL_ENDPOINT_ID, EffectiveBotPermissions, HarnessId, ModelSelection,
    ProcessingDestination, ProcessingPolicy, ProcessingPolicyError, RoomBotGrants, SpendingPolicy,
    ToolId,
};
use terminalq_domain::identity::{Principal, PrincipalId};
use terminalq_domain::ids::Revision;
use terminalq_domain::room::RoomId;

const MAX_DISPLAY_NAME_CHARS: usize = 120;
const MAX_ROLE_CHARS: usize = 240;
const MAX_INSTRUCTIONS_CHARS: usize = 16_000;
const MAX_INSTRUCTIONS_SUMMARY_CHARS: usize = 500;
const MAX_MODEL_FIELD_CHARS: usize = 128;
const MAX_REASON_CHARS: usize = 240;
const MAX_IDENTIFIER_BYTES: usize = 128;

/// Closed conflict codes matching `RuntimeConflictProblem.code` in `contracts/openapi.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeConflictCode {
    ConflictingIdempotencyKey,
    StaleRevision,
    StalePolicyRevision,
    StaleExecutionGeneration,
    VersionAlreadyExists,
    BotDisabled,
    ToolDisabled,
    ApprovalNotPending,
    ApprovalExpired,
    ApprovalCancelled,
    ApprovalRevoked,
    AllowanceExhausted,
    BindingMismatch,
    UncertainExternalEffect,
    BudgetExceeded,
    IsolationUnavailable,
}

impl RuntimeConflictCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ConflictingIdempotencyKey => "conflicting_idempotency_key",
            Self::StaleRevision => "stale_revision",
            Self::StalePolicyRevision => "stale_policy_revision",
            Self::StaleExecutionGeneration => "stale_execution_generation",
            Self::VersionAlreadyExists => "version_already_exists",
            Self::BotDisabled => "bot_disabled",
            Self::ToolDisabled => "tool_disabled",
            Self::ApprovalNotPending => "approval_not_pending",
            Self::ApprovalExpired => "approval_expired",
            Self::ApprovalCancelled => "approval_cancelled",
            Self::ApprovalRevoked => "approval_revoked",
            Self::AllowanceExhausted => "allowance_exhausted",
            Self::BindingMismatch => "binding_mismatch",
            Self::UncertainExternalEffect => "uncertain_external_effect",
            Self::BudgetExceeded => "budget_exceeded",
            Self::IsolationUnavailable => "isolation_unavailable",
        }
    }
}

impl fmt::Display for RuntimeConflictCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Non-echoing field-level validation error returned by runtime store mutations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeValidationError {
    pub field: &'static str,
    pub code: &'static str,
    pub message: &'static str,
}

impl RuntimeValidationError {
    pub const fn new(field: &'static str, code: &'static str, message: &'static str) -> Self {
        Self {
            field,
            code,
            message,
        }
    }
}

/// Controlled failures returned by [`RuntimeBotStore`].
#[derive(Debug)]
pub enum RuntimeBotStoreError {
    Validation(Vec<RuntimeValidationError>),
    Conflict {
        code: RuntimeConflictCode,
        detail: String,
    },
    Forbidden(String),
    NotFound(String),
    Storage(sqlx::Error),
    CorruptData(&'static str),
}

impl fmt::Display for RuntimeBotStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(errors) => {
                write!(
                    f,
                    "runtime bot validation failed ({} error(s))",
                    errors.len()
                )
            }
            Self::Conflict { code, detail } => write!(f, "runtime conflict ({code}): {detail}"),
            Self::Forbidden(detail) => write!(f, "forbidden: {detail}"),
            Self::NotFound(detail) => write!(f, "not found: {detail}"),
            Self::Storage(error) => write!(f, "runtime bot storage error: {error}"),
            Self::CorruptData(detail) => write!(f, "corrupt runtime bot data: {detail}"),
        }
    }
}

impl std::error::Error for RuntimeBotStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(error) => Some(error),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for RuntimeBotStoreError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

/// Operator lifecycle status of a registered bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotLifecycleStatus {
    Active,
    Disabled,
}

impl BotLifecycleStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Disabled => "disabled",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "active" => Some(Self::Active),
            "disabled" => Some(Self::Disabled),
            _ => None,
        }
    }
}

impl fmt::Display for BotLifecycleStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Wire-compatible model selection matching `contracts/openapi.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSelectionRecord {
    pub provider_alias: String,
    pub model_id: String,
}

impl From<&ModelSelection> for ModelSelectionRecord {
    fn from(value: &ModelSelection) -> Self {
        Self {
            provider_alias: value.provider_alias().to_owned(),
            model_id: value.model_id().to_owned(),
        }
    }
}

/// Processing destination boundary classification matching `contracts/openapi.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessingDestinationKind {
    Local,
    External,
    PaidApi,
}

impl ProcessingDestinationKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::External => "external",
            Self::PaidApi => "paid_api",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "local" => Some(Self::Local),
            "external" => Some(Self::External),
            "paid_api" => Some(Self::PaidApi),
            _ => None,
        }
    }
}

/// Wire-compatible processing destination matching `contracts/openapi.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessingDestinationRecord {
    pub kind: ProcessingDestinationKind,
    #[serde(default)]
    pub endpoint_id: Option<String>,
    #[serde(default)]
    pub destination_id: Option<String>,
    #[serde(default)]
    pub provider_id: Option<String>,
}

impl ProcessingDestinationRecord {
    pub fn local_default() -> Self {
        Self {
            kind: ProcessingDestinationKind::Local,
            endpoint_id: Some(DEFAULT_LOCAL_ENDPOINT_ID.to_owned()),
            destination_id: None,
            provider_id: None,
        }
    }

    pub fn local(endpoint_id: impl Into<String>) -> Self {
        Self {
            kind: ProcessingDestinationKind::Local,
            endpoint_id: Some(endpoint_id.into()),
            destination_id: None,
            provider_id: None,
        }
    }

    pub fn external(destination_id: impl Into<String>) -> Self {
        Self {
            kind: ProcessingDestinationKind::External,
            endpoint_id: None,
            destination_id: Some(destination_id.into()),
            provider_id: None,
        }
    }

    pub fn paid_api(provider_id: impl Into<String>, destination_id: impl Into<String>) -> Self {
        Self {
            kind: ProcessingDestinationKind::PaidApi,
            endpoint_id: None,
            destination_id: Some(destination_id.into()),
            provider_id: Some(provider_id.into()),
        }
    }

    pub fn from_domain(value: &ProcessingDestination) -> Self {
        match value {
            ProcessingDestination::Local { endpoint_id } => Self::local(endpoint_id.clone()),
            ProcessingDestination::External { destination_id } => {
                Self::external(destination_id.clone())
            }
            ProcessingDestination::PaidApi {
                provider_id,
                destination_id,
            } => Self::paid_api(provider_id.clone(), destination_id.clone()),
        }
    }

    pub fn to_domain(&self) -> Result<ProcessingDestination, RuntimeValidationError> {
        match self.kind {
            ProcessingDestinationKind::Local => {
                if self.destination_id.is_some() || self.provider_id.is_some() {
                    return Err(RuntimeValidationError::new(
                        "destination",
                        "invalid_destination_fields",
                        "local destination must not set external or paid provider fields",
                    ));
                }
                let Some(endpoint_id) = self.endpoint_id.as_deref() else {
                    return Err(RuntimeValidationError::new(
                        "destination.endpoint_id",
                        "required",
                        "local destination requires endpoint_id",
                    ));
                };
                ProcessingDestination::local(endpoint_id).map_err(|_| {
                    RuntimeValidationError::new(
                        "destination.endpoint_id",
                        "invalid_identifier",
                        "local endpoint_id must be a lowercase runtime slug",
                    )
                })
            }
            ProcessingDestinationKind::External => {
                if self.endpoint_id.is_some() || self.provider_id.is_some() {
                    return Err(RuntimeValidationError::new(
                        "destination",
                        "invalid_destination_fields",
                        "external destination must not set endpoint_id or provider_id",
                    ));
                }
                let Some(destination_id) = self.destination_id.as_deref() else {
                    return Err(RuntimeValidationError::new(
                        "destination.destination_id",
                        "required",
                        "external destination requires destination_id",
                    ));
                };
                if destination_id.trim().is_empty()
                    || destination_id.chars().count() > MAX_MODEL_FIELD_CHARS
                {
                    return Err(RuntimeValidationError::new(
                        "destination.destination_id",
                        "invalid_length",
                        "external destination_id must be 1..=128 non-blank characters",
                    ));
                }
                ProcessingDestination::external(destination_id).map_err(|_| {
                    RuntimeValidationError::new(
                        "destination.destination_id",
                        "invalid_value",
                        "external destination_id must not be blank",
                    )
                })
            }
            ProcessingDestinationKind::PaidApi => {
                if self.endpoint_id.is_some() {
                    return Err(RuntimeValidationError::new(
                        "destination",
                        "invalid_destination_fields",
                        "paid_api destination must not set endpoint_id",
                    ));
                }
                let (Some(provider_id), Some(destination_id)) =
                    (self.provider_id.as_deref(), self.destination_id.as_deref())
                else {
                    return Err(RuntimeValidationError::new(
                        "destination",
                        "required",
                        "paid_api destination requires provider_id and destination_id",
                    ));
                };
                if provider_id.trim().is_empty()
                    || provider_id.chars().count() > MAX_MODEL_FIELD_CHARS
                    || destination_id.trim().is_empty()
                    || destination_id.chars().count() > MAX_MODEL_FIELD_CHARS
                {
                    return Err(RuntimeValidationError::new(
                        "destination",
                        "invalid_length",
                        "paid_api identifiers must be 1..=128 non-blank characters",
                    ));
                }
                ProcessingDestination::paid_api(provider_id, destination_id).map_err(|_| {
                    RuntimeValidationError::new(
                        "destination",
                        "invalid_value",
                        "paid_api identifiers must not be blank",
                    )
                })
            }
        }
    }
}

/// Enforceable spending cap record matching `contracts/openapi.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpendingPolicyRecord {
    pub max_spend_micros: u64,
    pub currency: String,
}

impl SpendingPolicyRecord {
    pub fn from_domain(value: &SpendingPolicy) -> Self {
        Self {
            max_spend_micros: value.max_spend_micros(),
            currency: value.currency().to_owned(),
        }
    }

    pub fn to_domain(&self) -> Result<SpendingPolicy, RuntimeValidationError> {
        if self.currency.len() != 3 || !self.currency.bytes().all(|b| b.is_ascii_uppercase()) {
            return Err(RuntimeValidationError::new(
                "processing_policy.spending_policy.currency",
                "invalid_currency",
                "currency must be a 3-letter uppercase ISO code",
            ));
        }
        SpendingPolicy::new(self.max_spend_micros, self.currency.clone()).map_err(|_| {
            RuntimeValidationError::new(
                "processing_policy.spending_policy",
                "invalid_spending_cap",
                "spending policy requires a positive SQLite-compatible cap",
            )
        })
    }
}

/// Wire-compatible local-first processing policy matching `contracts/openapi.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessingPolicyRecord {
    pub default_destination: ProcessingDestinationRecord,
    pub allowed_local_endpoints: Vec<String>,
    pub selected_external_destinations: Vec<String>,
    pub paid_api_opt_in: bool,
    pub paid_api_disabled_in_v1: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spending_policy: Option<SpendingPolicyRecord>,
}

impl ProcessingPolicyRecord {
    pub fn local_default() -> Self {
        Self::from_domain(&ProcessingPolicy::local_default())
    }

    pub fn from_domain(value: &ProcessingPolicy) -> Self {
        Self {
            default_destination: ProcessingDestinationRecord::from_domain(
                value.default_destination(),
            ),
            allowed_local_endpoints: value.allowed_local_endpoints().iter().cloned().collect(),
            selected_external_destinations: value
                .selected_external_destinations()
                .iter()
                .cloned()
                .collect(),
            paid_api_opt_in: value.has_paid_api_opt_in(),
            paid_api_disabled_in_v1: value.is_paid_api_disabled_in_v1(),
            spending_policy: value
                .spending_policy()
                .map(SpendingPolicyRecord::from_domain),
        }
    }

    /// Validates and canonicalizes the policy record, enforcing local-first v1
    /// invariants and disabled paid APIs.
    pub fn normalized(&self) -> Result<Self, Vec<RuntimeValidationError>> {
        let mut errors = Vec::new();
        if !self.paid_api_disabled_in_v1 {
            errors.push(RuntimeValidationError::new(
                "processing_policy.paid_api_disabled_in_v1",
                "paid_api_disabled_in_v1",
                "paid_api_disabled_in_v1 must remain true in v1",
            ));
        }

        let domain_default = match self.default_destination.to_domain() {
            Ok(destination) => Some(destination),
            Err(error) => {
                errors.push(error);
                None
            }
        };

        let mut allowed_local = BTreeSet::new();
        for endpoint in &self.allowed_local_endpoints {
            if !is_valid_runtime_slug(endpoint) {
                errors.push(RuntimeValidationError::new(
                    "processing_policy.allowed_local_endpoints",
                    "invalid_identifier",
                    "allowed local endpoints must be lowercase runtime slugs",
                ));
                break;
            }
            allowed_local.insert(endpoint.clone());
        }
        if allowed_local.is_empty() {
            errors.push(RuntimeValidationError::new(
                "processing_policy.allowed_local_endpoints",
                "required",
                "processing policy must declare at least one allowed local endpoint",
            ));
        }

        if let Some(ProcessingDestination::Local { endpoint_id }) = &domain_default {
            if !allowed_local.contains(endpoint_id) {
                errors.push(RuntimeValidationError::new(
                    "processing_policy.default_destination",
                    "local_endpoint_not_allowed",
                    "default local endpoint must be present in allowed_local_endpoints",
                ));
            }
        } else if domain_default.is_some() {
            errors.push(RuntimeValidationError::new(
                "processing_policy.default_destination",
                "local_default_required",
                "local processing must remain the default destination in v1",
            ));
        }

        let mut selected_external = BTreeSet::new();
        for dest in &self.selected_external_destinations {
            if dest.trim().is_empty() || dest.chars().count() > MAX_MODEL_FIELD_CHARS {
                errors.push(RuntimeValidationError::new(
                    "processing_policy.selected_external_destinations",
                    "invalid_value",
                    "selected external destinations must be 1..=128 non-blank characters",
                ));
                break;
            }
            selected_external.insert(dest.clone());
        }

        let spending_policy = match &self.spending_policy {
            Some(policy) => match policy.to_domain() {
                Ok(domain) => Some(SpendingPolicyRecord::from_domain(&domain)),
                Err(error) => {
                    errors.push(error);
                    None
                }
            },
            None => {
                if self.paid_api_opt_in {
                    errors.push(RuntimeValidationError::new(
                        "processing_policy.spending_policy",
                        "required",
                        "paid_api_opt_in requires an enforceable spending_policy",
                    ));
                }
                None
            }
        };

        if !errors.is_empty() {
            return Err(errors);
        }

        Ok(Self {
            default_destination: self.default_destination.clone(),
            allowed_local_endpoints: allowed_local.into_iter().collect(),
            selected_external_destinations: selected_external.into_iter().collect(),
            paid_api_opt_in: self.paid_api_opt_in,
            paid_api_disabled_in_v1: true,
            spending_policy,
        })
    }

    /// Strict intersection of two processing policies (never widens local
    /// endpoints, external destinations, paid opt-in or spending cap).
    pub fn intersect(&self, other: &Self) -> Self {
        let left_local: BTreeSet<&str> = self
            .allowed_local_endpoints
            .iter()
            .map(String::as_str)
            .collect();
        let right_local: BTreeSet<&str> = other
            .allowed_local_endpoints
            .iter()
            .map(String::as_str)
            .collect();
        let allowed_local_endpoints: Vec<String> = left_local
            .intersection(&right_local)
            .map(|value| (*value).to_owned())
            .collect();

        let default_destination = match self.default_destination.endpoint_id.as_deref() {
            Some(endpoint)
                if self.default_destination.kind == ProcessingDestinationKind::Local
                    && allowed_local_endpoints.iter().any(|item| item == endpoint) =>
            {
                self.default_destination.clone()
            }
            _ => allowed_local_endpoints
                .first()
                .map(|endpoint| ProcessingDestinationRecord::local(endpoint.clone()))
                .unwrap_or_else(|| self.default_destination.clone()),
        };

        let left_ext: BTreeSet<&str> = self
            .selected_external_destinations
            .iter()
            .map(String::as_str)
            .collect();
        let right_ext: BTreeSet<&str> = other
            .selected_external_destinations
            .iter()
            .map(String::as_str)
            .collect();
        let selected_external_destinations: Vec<String> = left_ext
            .intersection(&right_ext)
            .map(|value| (*value).to_owned())
            .collect();

        let spending_policy = match (&self.spending_policy, &other.spending_policy) {
            (Some(left), Some(right)) if left.currency == right.currency => {
                Some(SpendingPolicyRecord {
                    max_spend_micros: left.max_spend_micros.min(right.max_spend_micros),
                    currency: left.currency.clone(),
                })
            }
            _ => None,
        };
        let paid_api_opt_in =
            self.paid_api_opt_in && other.paid_api_opt_in && spending_policy.is_some();

        Self {
            default_destination,
            allowed_local_endpoints,
            selected_external_destinations,
            paid_api_opt_in,
            paid_api_disabled_in_v1: true,
            spending_policy,
        }
    }

    /// Converts to a domain [`ProcessingPolicy`] when a permitted local endpoint
    /// is present in `allowed_local_endpoints`.
    pub fn to_domain(&self) -> Result<ProcessingPolicy, ProcessingPolicyError> {
        if !self.paid_api_disabled_in_v1 {
            return Err(ProcessingPolicyError::PaidApiDisabledInV1 {
                provider_id: "v1".to_owned(),
            });
        }
        if self.allowed_local_endpoints.is_empty() {
            return Err(ProcessingPolicyError::EmptyDestinationIdentifier);
        }
        let primary_endpoint = match self.default_destination.endpoint_id.as_deref() {
            Some(endpoint) if self.default_destination.kind == ProcessingDestinationKind::Local => {
                if !self
                    .allowed_local_endpoints
                    .iter()
                    .any(|allowed| allowed == endpoint)
                {
                    return Err(ProcessingPolicyError::LocalEndpointNotAllowed {
                        endpoint_id: endpoint.to_owned(),
                    });
                }
                endpoint
            }
            _ => self
                .allowed_local_endpoints
                .first()
                .map(String::as_str)
                .ok_or(ProcessingPolicyError::EmptyDestinationIdentifier)?,
        };
        let mut policy = ProcessingPolicy::local_only(primary_endpoint)?;
        if !self.selected_external_destinations.is_empty() {
            policy = policy
                .with_selected_external_destinations(self.selected_external_destinations.clone())?;
        }
        if self.paid_api_opt_in {
            let spending = self
                .spending_policy
                .as_ref()
                .ok_or(ProcessingPolicyError::InvalidSpendingCap)?;
            let domain_spending =
                SpendingPolicy::new(spending.max_spend_micros, spending.currency.clone())?;
            policy = policy.with_paid_api_opt_in(domain_spending);
        }
        Ok(policy)
    }
}

/// Immutable versioned bot definition record matching `contracts/openapi.yaml`.
///
/// Exposes `instructions_summary` and `instructions_digest` without leaking
/// full hidden prompt instructions in serialized API or chat receipts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotVersionRecord {
    pub bot_id: String,
    pub version: u32,
    pub operator_principal_id: String,
    pub display_name: String,
    pub role: String,
    pub instructions_summary: String,
    pub instructions_digest: String,
    pub harness_id: String,
    pub model_selection: ModelSelectionRecord,
    pub declared_capabilities: Vec<String>,
    pub required_tools: Vec<String>,
    pub supported_output_types: Vec<String>,
    pub processing_policy: ProcessingPolicyRecord,
    pub created_at: String,
}

impl BotVersionRecord {
    pub fn parsed_declared_capabilities(
        &self,
    ) -> Result<BTreeSet<BotCapability>, RuntimeBotStoreError> {
        self.declared_capabilities
            .iter()
            .map(|value| {
                parse_bot_capability(value)
                    .ok_or(RuntimeBotStoreError::CorruptData("unknown bot capability"))
            })
            .collect()
    }

    pub fn parsed_required_tools(&self) -> Result<BTreeSet<ToolId>, RuntimeBotStoreError> {
        self.required_tools
            .iter()
            .map(|value| {
                ToolId::parse(value)
                    .map_err(|_| RuntimeBotStoreError::CorruptData("invalid required tool id"))
            })
            .collect()
    }

    pub fn parsed_output_types(&self) -> Result<BTreeSet<BotOutputType>, RuntimeBotStoreError> {
        self.supported_output_types
            .iter()
            .map(|value| {
                parse_bot_output_type(value)
                    .ok_or(RuntimeBotStoreError::CorruptData("unknown bot output type"))
            })
            .collect()
    }

    /// Reconstructs a domain [`BotDefinition`] using the stored full instructions.
    pub fn to_domain_definition(
        &self,
        operator: &Principal,
        instructions: impl Into<String>,
    ) -> Result<BotDefinition, RuntimeBotStoreError> {
        let bot_id = BotId::parse(&self.bot_id)
            .map_err(|_| RuntimeBotStoreError::CorruptData("invalid bot_id"))?;
        let version = BotVersion::new(self.version)
            .map_err(|_| RuntimeBotStoreError::CorruptData("invalid bot version"))?;
        let harness = HarnessId::parse(&self.harness_id)
            .map_err(|_| RuntimeBotStoreError::CorruptData("invalid harness_id"))?;
        let model_selection = ModelSelection::new(
            self.model_selection.provider_alias.clone(),
            self.model_selection.model_id.clone(),
        )
        .map_err(|_| RuntimeBotStoreError::CorruptData("invalid model_selection"))?;
        let processing_policy = self
            .processing_policy
            .to_domain()
            .map_err(|_| RuntimeBotStoreError::CorruptData("invalid processing_policy"))?;
        let spec = BotDefinitionSpec {
            role: self.role.clone(),
            instructions: instructions.into(),
            harness,
            model_selection,
            declared_capabilities: self.parsed_declared_capabilities()?,
            required_tools: self.parsed_required_tools()?,
            supported_output_types: self.parsed_output_types()?,
            processing_policy,
        };
        BotDefinition::new(bot_id, version, operator, spec).map_err(|error| match error {
            BotDefinitionError::BotOperatorMustBeHuman { .. } => {
                RuntimeBotStoreError::Forbidden("bot operator must be a human principal".to_owned())
            }
            _ => RuntimeBotStoreError::CorruptData("stored bot definition violates domain rules"),
        })
    }
}

/// Room-narrowed effective permissions matching `contracts/openapi.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectiveBotPermissionsRecord {
    pub room_id: String,
    pub policy_revision: u64,
    pub granted_capabilities: Vec<String>,
    pub denied_capabilities: Vec<String>,
    pub allowed_tool_ids: Vec<String>,
    pub effective_processing_policy: ProcessingPolicyRecord,
    pub personal_resource_access_granted: bool,
    pub private_publish_permission_granted: bool,
}

/// Stored room grant row from `bot_room_grants`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredBotRoomGrant {
    pub room_id: String,
    pub bot_id: String,
    pub policy_revision: u64,
    pub granted_capabilities: Vec<String>,
    pub denied_capabilities: Vec<String>,
    pub allowed_tool_ids: Vec<String>,
    pub effective_processing_policy: ProcessingPolicyRecord,
    pub personal_resource_access_granted: bool,
    pub private_publish_permission_granted: bool,
    pub granted_by_principal_id: String,
    pub updated_at: String,
}

/// Side-by-side declared capabilities vs. room-narrowed effective permissions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedBotRoomPermissions {
    pub bot_id: BotId,
    pub bot_version: BotVersion,
    pub bot_status: BotLifecycleStatus,
    pub declared_capabilities: BTreeSet<BotCapability>,
    pub declared_required_tools: BTreeSet<ToolId>,
    pub missing_required_tools: BTreeSet<ToolId>,
    pub effective_permissions: EffectiveBotPermissionsRecord,
}

impl ResolvedBotRoomPermissions {
    pub fn effective_capabilities(&self) -> Result<BTreeSet<BotCapability>, RuntimeBotStoreError> {
        self.effective_permissions
            .granted_capabilities
            .iter()
            .map(|value| {
                parse_bot_capability(value)
                    .ok_or(RuntimeBotStoreError::CorruptData("unknown bot capability"))
            })
            .collect()
    }

    pub fn denied_capabilities(&self) -> Result<BTreeSet<BotCapability>, RuntimeBotStoreError> {
        self.effective_permissions
            .denied_capabilities
            .iter()
            .map(|value| {
                parse_bot_capability(value)
                    .ok_or(RuntimeBotStoreError::CorruptData("unknown bot capability"))
            })
            .collect()
    }
}

/// Current versioned bot summary matching `contracts/openapi.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotSummaryRecord {
    pub bot_id: String,
    pub principal_id: String,
    pub status: BotLifecycleStatus,
    pub current_version: u32,
    pub revision: u64,
    pub definition: BotVersionRecord,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_permissions: Option<EffectiveBotPermissionsRecord>,
    pub updated_at: String,
}

/// Full bot detail including immutable version history matching `contracts/openapi.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotDetailRecord {
    pub bot: BotSummaryRecord,
    pub versions: Vec<BotVersionRecord>,
}

/// Command to register version 1 of a new specialist bot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterBotCommand {
    pub bot_id: BotId,
    /// Optional explicit bot principal id. When omitted, a deterministic bot
    /// principal id is created atomically in `principals`.
    pub principal_id: Option<PrincipalId>,
    pub operator_principal_id: PrincipalId,
    pub display_name: String,
    pub role: String,
    pub instructions: String,
    pub instructions_summary: String,
    pub harness_id: HarnessId,
    pub model_selection: ModelSelection,
    pub declared_capabilities: BTreeSet<BotCapability>,
    pub required_tools: BTreeSet<ToolId>,
    pub supported_output_types: BTreeSet<BotOutputType>,
    pub processing_policy: ProcessingPolicyRecord,
    pub occurred_at: String,
}

/// Command to publish the next immutable version of an existing bot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishBotVersionCommand {
    pub bot_id: BotId,
    pub operator_principal_id: PrincipalId,
    pub expected_version: BotVersion,
    pub expected_revision: Revision,
    /// Optional explicit target version. Defaults to `expected_version + 1`.
    /// Supplying an existing version (`<= current_version`) fails closed with
    /// `RuntimeConflictCode::VersionAlreadyExists`.
    pub target_version: Option<BotVersion>,
    pub display_name: String,
    pub role: String,
    pub instructions: String,
    pub instructions_summary: String,
    pub harness_id: HarnessId,
    pub model_selection: ModelSelection,
    pub declared_capabilities: BTreeSet<BotCapability>,
    pub required_tools: BTreeSet<ToolId>,
    pub supported_output_types: BTreeSet<BotOutputType>,
    pub processing_policy: ProcessingPolicyRecord,
    pub occurred_at: String,
}

/// Command to enable or safely disable an existing bot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetBotStatusCommand {
    pub bot_id: BotId,
    pub operator_principal_id: PrincipalId,
    pub status: BotLifecycleStatus,
    pub expected_revision: Revision,
    pub expected_version: Option<BotVersion>,
    pub reason: Option<String>,
    pub occurred_at: String,
}

/// Command to persist or update room-narrowed grants for a registered bot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpsertBotRoomGrantCommand {
    pub room_id: RoomId,
    pub bot_id: BotId,
    pub granted_by_principal_id: PrincipalId,
    pub policy_revision: Revision,
    pub expected_policy_revision: Option<Revision>,
    pub allowed_capabilities: BTreeSet<BotCapability>,
    pub allowed_tool_ids: BTreeSet<ToolId>,
    pub room_processing_policy: ProcessingPolicyRecord,
    pub personal_resource_access_granted: bool,
    pub private_publish_permission_granted: bool,
    pub updated_at: String,
}

/// Optional filters for listing registered bots.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListBotsFilter {
    pub room_id: Option<RoomId>,
    pub status: Option<BotLifecycleStatus>,
}

/// Cloneable SQLite store for immutable versioned bots and room grants.
#[derive(Debug, Clone)]
pub struct RuntimeBotStore {
    pool: SqlitePool,
}

impl RuntimeBotStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Registers a new bot and its immutable version 1 atomically.
    pub async fn register_bot(
        &self,
        cmd: RegisterBotCommand,
    ) -> Result<BotDetailRecord, RuntimeBotStoreError> {
        let validated = validate_version_fields(
            &cmd.bot_id,
            &cmd.display_name,
            &cmd.role,
            &cmd.instructions,
            &cmd.instructions_summary,
            &cmd.harness_id,
            &cmd.model_selection,
            &cmd.supported_output_types,
            &cmd.processing_policy,
            &cmd.occurred_at,
        )?;
        if let Some(principal_id) = cmd.principal_id.as_ref() {
            if !is_valid_contract_identifier(principal_id.as_str()) {
                return Err(RuntimeBotStoreError::Validation(vec![
                    RuntimeValidationError::new(
                        "principal_id",
                        "invalid_identifier",
                        "principal_id must match the contract identifier pattern",
                    ),
                ]));
            }
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        ensure_human_principal_tx(&mut tx, &cmd.operator_principal_id, "operator_principal_id")
            .await?;

        let existing_bot: Option<String> =
            sqlx::query_scalar("SELECT bot_id FROM bots WHERE bot_id = ?")
                .bind(cmd.bot_id.as_str())
                .fetch_optional(&mut *tx)
                .await?;
        if existing_bot.is_some() {
            return Err(RuntimeBotStoreError::Conflict {
                code: RuntimeConflictCode::VersionAlreadyExists,
                detail: format!("bot {} is already registered", cmd.bot_id),
            });
        }

        let principal_id = match cmd.principal_id {
            Some(explicit) => explicit,
            None => derive_bot_principal_id(&cmd.bot_id)?,
        };
        ensure_or_create_bot_principal_tx(
            &mut tx,
            &principal_id,
            &cmd.display_name,
            &cmd.occurred_at,
        )
        .await?;

        let principal_already_bound: Option<String> =
            sqlx::query_scalar("SELECT bot_id FROM bots WHERE principal_id = ?")
                .bind(principal_id.as_str())
                .fetch_optional(&mut *tx)
                .await?;
        if principal_already_bound.is_some() {
            return Err(RuntimeBotStoreError::Conflict {
                code: RuntimeConflictCode::BindingMismatch,
                detail: format!(
                    "bot principal {} is already bound to another bot",
                    principal_id
                ),
            });
        }

        sqlx::query(
            "INSERT INTO bots (
                bot_id, principal_id, operator_principal_id, status,
                current_version, revision, created_at, updated_at, disabled_at
             ) VALUES (?, ?, ?, 'active', 1, 1, ?, ?, NULL)",
        )
        .bind(cmd.bot_id.as_str())
        .bind(principal_id.as_str())
        .bind(cmd.operator_principal_id.as_str())
        .bind(&cmd.occurred_at)
        .bind(&cmd.occurred_at)
        .execute(&mut *tx)
        .await?;

        let version_record = insert_bot_version_tx(
            &mut tx,
            &cmd.bot_id,
            BotVersion::initial(),
            &cmd.operator_principal_id,
            &cmd.display_name,
            &cmd.role,
            &cmd.instructions,
            &cmd.instructions_summary,
            &validated.instructions_digest,
            &cmd.harness_id,
            &cmd.model_selection,
            &cmd.declared_capabilities,
            &cmd.required_tools,
            &cmd.supported_output_types,
            &validated.processing_policy,
            &cmd.occurred_at,
        )
        .await?;

        insert_bot_audit_record_tx(
            &mut tx,
            &cmd.operator_principal_id,
            &cmd.bot_id,
            BotVersion::initial(),
            "bot_registered",
            "allow",
            0,
            "bot_registered",
            "Registered immutable version 1 of bot.",
            &cmd.occurred_at,
            1,
        )
        .await?;

        tx.commit().await?;

        Ok(BotDetailRecord {
            bot: BotSummaryRecord {
                bot_id: cmd.bot_id.as_str().to_owned(),
                principal_id: principal_id.as_str().to_owned(),
                status: BotLifecycleStatus::Active,
                current_version: 1,
                revision: 1,
                definition: version_record.clone(),
                effective_permissions: None,
                updated_at: cmd.occurred_at,
            },
            versions: vec![version_record],
        })
    }

    /// Appends the next immutable version for an existing bot, rejecting stale
    /// revisions or any attempt to overwrite an existing version in place.
    pub async fn publish_bot_version(
        &self,
        cmd: PublishBotVersionCommand,
    ) -> Result<BotDetailRecord, RuntimeBotStoreError> {
        let validated = validate_version_fields(
            &cmd.bot_id,
            &cmd.display_name,
            &cmd.role,
            &cmd.instructions,
            &cmd.instructions_summary,
            &cmd.harness_id,
            &cmd.model_selection,
            &cmd.supported_output_types,
            &cmd.processing_policy,
            &cmd.occurred_at,
        )?;

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        ensure_human_principal_tx(&mut tx, &cmd.operator_principal_id, "operator_principal_id")
            .await?;

        let bot = load_bot_header_tx(&mut tx, &cmd.bot_id).await?;
        let next_expected_version = bot
            .current_version
            .checked_next()
            .map_err(|_| RuntimeBotStoreError::CorruptData("bot version counter overflow"))?;

        if let Some(target_version) = cmd.target_version {
            if target_version <= bot.current_version {
                return Err(RuntimeBotStoreError::Conflict {
                    code: RuntimeConflictCode::VersionAlreadyExists,
                    detail: format!(
                        "bot {} version {} is immutable and already exists (current version {})",
                        cmd.bot_id, target_version, bot.current_version
                    ),
                });
            }
            if target_version != next_expected_version {
                return Err(RuntimeBotStoreError::Validation(vec![
                    RuntimeValidationError::new(
                        "target_version",
                        "non_contiguous_version",
                        "new bot versions must increment current_version by exactly 1",
                    ),
                ]));
            }
        }

        if cmd.expected_revision != bot.revision {
            return Err(RuntimeBotStoreError::Conflict {
                code: RuntimeConflictCode::StaleRevision,
                detail: format!(
                    "stale bot revision: expected {}, actual {}",
                    cmd.expected_revision, bot.revision
                ),
            });
        }
        if cmd.expected_version != bot.current_version {
            return Err(RuntimeBotStoreError::Conflict {
                code: RuntimeConflictCode::StaleRevision,
                detail: format!(
                    "stale bot version: expected {}, actual {}",
                    cmd.expected_version, bot.current_version
                ),
            });
        }

        let next_revision = bot
            .revision
            .checked_next()
            .map_err(|_| RuntimeBotStoreError::CorruptData("bot revision counter overflow"))?;

        let _new_version = insert_bot_version_tx(
            &mut tx,
            &cmd.bot_id,
            next_expected_version,
            &cmd.operator_principal_id,
            &cmd.display_name,
            &cmd.role,
            &cmd.instructions,
            &cmd.instructions_summary,
            &validated.instructions_digest,
            &cmd.harness_id,
            &cmd.model_selection,
            &cmd.declared_capabilities,
            &cmd.required_tools,
            &cmd.supported_output_types,
            &validated.processing_policy,
            &cmd.occurred_at,
        )
        .await?;

        let updated = sqlx::query(
            "UPDATE bots
             SET operator_principal_id = ?,
                 current_version = ?,
                 revision = ?,
                 updated_at = ?
             WHERE bot_id = ? AND current_version = ? AND revision = ?",
        )
        .bind(cmd.operator_principal_id.as_str())
        .bind(i64::from(next_expected_version.get()))
        .bind(next_revision.as_i64())
        .bind(&cmd.occurred_at)
        .bind(cmd.bot_id.as_str())
        .bind(i64::from(bot.current_version.get()))
        .bind(bot.revision.as_i64())
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(RuntimeBotStoreError::Conflict {
                code: RuntimeConflictCode::StaleRevision,
                detail: "bot changed concurrently inside transaction".to_owned(),
            });
        }

        insert_bot_audit_record_tx(
            &mut tx,
            &cmd.operator_principal_id,
            &cmd.bot_id,
            next_expected_version,
            "bot_version_published",
            "allow",
            0,
            "bot_version_published",
            "Published next immutable bot version.",
            &cmd.occurred_at,
            next_revision.get(),
        )
        .await?;

        let detail = load_bot_detail_tx(&mut tx, &cmd.bot_id, None).await?;
        tx.commit().await?;
        Ok(detail)
    }

    /// Enables or safely disables a registered bot while preserving all
    /// historical versions, room grants, runs and audit records.
    pub async fn set_bot_status(
        &self,
        cmd: SetBotStatusCommand,
    ) -> Result<BotSummaryRecord, RuntimeBotStoreError> {
        let mut errors = Vec::new();
        if let Err(err) = validate_utc_timestamp(&cmd.occurred_at, "occurred_at") {
            errors.push(err);
        }
        if let Some(reason) = cmd.reason.as_deref() {
            if reason.chars().count() > MAX_REASON_CHARS {
                errors.push(RuntimeValidationError::new(
                    "reason",
                    "too_long",
                    "reason must be at most 240 characters",
                ));
            }
        }
        if !errors.is_empty() {
            return Err(RuntimeBotStoreError::Validation(errors));
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        ensure_human_principal_tx(&mut tx, &cmd.operator_principal_id, "operator_principal_id")
            .await?;

        let bot = load_bot_header_tx(&mut tx, &cmd.bot_id).await?;
        if cmd.expected_revision != bot.revision {
            return Err(RuntimeBotStoreError::Conflict {
                code: RuntimeConflictCode::StaleRevision,
                detail: format!(
                    "stale bot revision: expected {}, actual {}",
                    cmd.expected_revision, bot.revision
                ),
            });
        }
        if let Some(expected_version) = cmd.expected_version {
            if expected_version != bot.current_version {
                return Err(RuntimeBotStoreError::Conflict {
                    code: RuntimeConflictCode::StaleRevision,
                    detail: format!(
                        "stale bot version: expected {}, actual {}",
                        expected_version, bot.current_version
                    ),
                });
            }
        }

        let next_revision = bot
            .revision
            .checked_next()
            .map_err(|_| RuntimeBotStoreError::CorruptData("bot revision counter overflow"))?;
        if cmd.status == BotLifecycleStatus::Disabled {
            let coordinates_room: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM room_settings WHERE room_status = 'active'
                    AND coordinator_principal_id = ?)",
            )
            .bind(bot.principal_id.as_str())
            .fetch_one(&mut *tx)
            .await?;
            if bot.principal_id.as_str()
                == crate::room_lifecycle::DEFAULT_NIGHT_WIRE_COORDINATOR_PRINCIPAL_ID
                || coordinates_room
            {
                return Err(RuntimeBotStoreError::Validation(vec![
                    RuntimeValidationError::new(
                        "status",
                        "lead_required",
                        "The desk chief and active room coordinators stay available.",
                    ),
                ]));
            }
        }
        let disabled_at = match cmd.status {
            BotLifecycleStatus::Disabled => Some(cmd.occurred_at.as_str()),
            BotLifecycleStatus::Active => None,
        };

        let updated = sqlx::query(
            "UPDATE bots
             SET operator_principal_id = ?,
                 status = ?,
                 revision = ?,
                 updated_at = ?,
                 disabled_at = ?
             WHERE bot_id = ? AND revision = ?",
        )
        .bind(cmd.operator_principal_id.as_str())
        .bind(cmd.status.as_str())
        .bind(next_revision.as_i64())
        .bind(&cmd.occurred_at)
        .bind(disabled_at)
        .bind(cmd.bot_id.as_str())
        .bind(bot.revision.as_i64())
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(RuntimeBotStoreError::Conflict {
                code: RuntimeConflictCode::StaleRevision,
                detail: "bot changed concurrently inside transaction".to_owned(),
            });
        }

        let (outcome_code, summary) = match cmd.status {
            BotLifecycleStatus::Disabled => (
                "bot_disabled",
                cmd.reason
                    .as_deref()
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or("Operator disabled bot; new dispatches blocked while history remains preserved."),
            ),
            BotLifecycleStatus::Active => (
                "bot_enabled",
                cmd.reason
                    .as_deref()
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or("Operator re-enabled bot for dispatch."),
            ),
        };
        insert_bot_audit_record_tx(
            &mut tx,
            &cmd.operator_principal_id,
            &cmd.bot_id,
            bot.current_version,
            "bot_status_changed",
            "allow",
            0,
            outcome_code,
            summary,
            &cmd.occurred_at,
            next_revision.get(),
        )
        .await?;

        let summary_record = load_bot_summary_tx(&mut tx, &cmd.bot_id, None).await?;
        tx.commit().await?;
        Ok(summary_record)
    }

    /// Convenience wrapper to disable a bot.
    pub async fn disable_bot(
        &self,
        bot_id: BotId,
        operator_principal_id: PrincipalId,
        expected_revision: Revision,
        occurred_at: impl Into<String>,
    ) -> Result<BotSummaryRecord, RuntimeBotStoreError> {
        self.set_bot_status(SetBotStatusCommand {
            bot_id,
            operator_principal_id,
            status: BotLifecycleStatus::Disabled,
            expected_revision,
            expected_version: None,
            reason: None,
            occurred_at: occurred_at.into(),
        })
        .await
    }

    /// Convenience wrapper to re-enable a disabled bot.
    pub async fn enable_bot(
        &self,
        bot_id: BotId,
        operator_principal_id: PrincipalId,
        expected_revision: Revision,
        occurred_at: impl Into<String>,
    ) -> Result<BotSummaryRecord, RuntimeBotStoreError> {
        self.set_bot_status(SetBotStatusCommand {
            bot_id,
            operator_principal_id,
            status: BotLifecycleStatus::Active,
            expected_revision,
            expected_version: None,
            reason: None,
            occurred_at: occurred_at.into(),
        })
        .await
    }

    /// Persists or narrows room-scoped bot grants without modifying declared
    /// capabilities on the immutable bot version.
    pub async fn upsert_room_grant(
        &self,
        cmd: UpsertBotRoomGrantCommand,
    ) -> Result<StoredBotRoomGrant, RuntimeBotStoreError> {
        let mut errors = Vec::new();
        if let Err(err) = validate_utc_timestamp(&cmd.updated_at, "updated_at") {
            errors.push(err);
        }
        let normalized_room_policy = match cmd.room_processing_policy.normalized() {
            Ok(policy) => Some(policy),
            Err(policy_errors) => {
                errors.extend(policy_errors);
                None
            }
        };
        if !errors.is_empty() {
            return Err(RuntimeBotStoreError::Validation(errors));
        }
        let normalized_room_policy = normalized_room_policy
            .expect("normalized policy present when validation errors are empty");

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        ensure_human_principal_tx(
            &mut tx,
            &cmd.granted_by_principal_id,
            "granted_by_principal_id",
        )
        .await?;
        ensure_room_exists_tx(&mut tx, &cmd.room_id).await?;

        let bot = load_bot_header_tx(&mut tx, &cmd.bot_id).await?;
        let current_def = load_bot_version_tx(&mut tx, &cmd.bot_id, bot.current_version).await?;

        let existing: Option<i64> = sqlx::query_scalar(
            "SELECT policy_revision FROM bot_room_grants WHERE room_id = ? AND bot_id = ?",
        )
        .bind(cmd.room_id.as_str())
        .bind(cmd.bot_id.as_str())
        .fetch_optional(&mut *tx)
        .await?;

        if let Some(existing_rev) = existing {
            let existing_rev = Revision::from_i64(existing_rev)
                .map_err(|_| RuntimeBotStoreError::CorruptData("invalid stored policy_revision"))?;
            if let Some(expected_rev) = cmd.expected_policy_revision {
                if expected_rev != existing_rev {
                    return Err(RuntimeBotStoreError::Conflict {
                        code: RuntimeConflictCode::StalePolicyRevision,
                        detail: format!(
                            "stale room grant policy_revision: expected {}, actual {}",
                            expected_rev, existing_rev
                        ),
                    });
                }
            }
            if cmd.policy_revision <= existing_rev {
                return Err(RuntimeBotStoreError::Conflict {
                    code: RuntimeConflictCode::StalePolicyRevision,
                    detail: format!(
                        "policy_revision {} must strictly exceed existing {}",
                        cmd.policy_revision, existing_rev
                    ),
                });
            }
        } else if let Some(expected_rev) = cmd.expected_policy_revision {
            if expected_rev.get() != 0 {
                return Err(RuntimeBotStoreError::Conflict {
                    code: RuntimeConflictCode::StalePolicyRevision,
                    detail: format!(
                        "expected existing room grant at policy_revision {}, none found",
                        expected_rev
                    ),
                });
            }
        }

        // Strict intersection against declared bot capabilities, required tools and policy.
        let declared_caps = current_def.parsed_declared_capabilities()?;
        let granted_caps: BTreeSet<BotCapability> = declared_caps
            .intersection(&cmd.allowed_capabilities)
            .copied()
            .collect();
        let denied_caps: BTreeSet<BotCapability> =
            declared_caps.difference(&granted_caps).copied().collect();

        let declared_tools = current_def.parsed_required_tools()?;
        let effective_tools: BTreeSet<ToolId> = declared_tools
            .intersection(&cmd.allowed_tool_ids)
            .cloned()
            .collect();

        let effective_policy = current_def
            .processing_policy
            .intersect(&normalized_room_policy);
        if effective_policy.allowed_local_endpoints.is_empty() {
            return Err(RuntimeBotStoreError::Validation(vec![
                RuntimeValidationError::new(
                    "room_processing_policy.allowed_local_endpoints",
                    "disjoint_local_endpoints",
                    "room processing policy shares no allowed local endpoint with the bot definition",
                ),
            ]));
        }

        let granted_caps_vec: Vec<String> = granted_caps
            .iter()
            .map(|cap| cap.as_str().to_owned())
            .collect();
        let denied_caps_vec: Vec<String> = denied_caps
            .iter()
            .map(|cap| cap.as_str().to_owned())
            .collect();
        let allowed_tools_vec: Vec<String> = effective_tools
            .iter()
            .map(|tool| tool.as_str().to_owned())
            .collect();

        let granted_caps_json = serde_json::to_string(&granted_caps_vec)
            .map_err(|_| RuntimeBotStoreError::CorruptData("serialize granted_capabilities"))?;
        let denied_caps_json = serde_json::to_string(&denied_caps_vec)
            .map_err(|_| RuntimeBotStoreError::CorruptData("serialize denied_capabilities"))?;
        let allowed_tools_json = serde_json::to_string(&allowed_tools_vec)
            .map_err(|_| RuntimeBotStoreError::CorruptData("serialize allowed_tool_ids"))?;
        let effective_policy_json = serde_json::to_string(&effective_policy).map_err(|_| {
            RuntimeBotStoreError::CorruptData("serialize effective_processing_policy")
        })?;

        if existing.is_some() {
            sqlx::query(
                "UPDATE bot_room_grants
                 SET policy_revision = ?,
                     granted_capabilities_json = ?,
                     denied_capabilities_json = ?,
                     allowed_tool_ids_json = ?,
                     effective_processing_policy_json = ?,
                     personal_resource_access_granted = ?,
                     private_publish_permission_granted = ?,
                     granted_by_principal_id = ?,
                     updated_at = ?
                 WHERE room_id = ? AND bot_id = ?",
            )
            .bind(cmd.policy_revision.as_i64())
            .bind(&granted_caps_json)
            .bind(&denied_caps_json)
            .bind(&allowed_tools_json)
            .bind(&effective_policy_json)
            .bind(i64::from(cmd.personal_resource_access_granted))
            .bind(i64::from(cmd.private_publish_permission_granted))
            .bind(cmd.granted_by_principal_id.as_str())
            .bind(&cmd.updated_at)
            .bind(cmd.room_id.as_str())
            .bind(cmd.bot_id.as_str())
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                "INSERT INTO bot_room_grants (
                    room_id, bot_id, policy_revision,
                    granted_capabilities_json, denied_capabilities_json, allowed_tool_ids_json,
                    effective_processing_policy_json,
                    personal_resource_access_granted, private_publish_permission_granted,
                    granted_by_principal_id, updated_at
                 ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(cmd.room_id.as_str())
            .bind(cmd.bot_id.as_str())
            .bind(cmd.policy_revision.as_i64())
            .bind(&granted_caps_json)
            .bind(&denied_caps_json)
            .bind(&allowed_tools_json)
            .bind(&effective_policy_json)
            .bind(i64::from(cmd.personal_resource_access_granted))
            .bind(i64::from(cmd.private_publish_permission_granted))
            .bind(cmd.granted_by_principal_id.as_str())
            .bind(&cmd.updated_at)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;

        Ok(StoredBotRoomGrant {
            room_id: cmd.room_id.as_str().to_owned(),
            bot_id: cmd.bot_id.as_str().to_owned(),
            policy_revision: cmd.policy_revision.get(),
            granted_capabilities: granted_caps_vec,
            denied_capabilities: denied_caps_vec,
            allowed_tool_ids: allowed_tools_vec,
            effective_processing_policy: effective_policy,
            personal_resource_access_granted: cmd.personal_resource_access_granted,
            private_publish_permission_granted: cmd.private_publish_permission_granted,
            granted_by_principal_id: cmd.granted_by_principal_id.as_str().to_owned(),
            updated_at: cmd.updated_at,
        })
    }

    /// Reads the raw stored room grant for `(room_id, bot_id)` if present.
    pub async fn get_room_grant(
        &self,
        room_id: &RoomId,
        bot_id: &BotId,
    ) -> Result<Option<StoredBotRoomGrant>, RuntimeBotStoreError> {
        let mut conn = self.pool.acquire().await?;
        load_room_grant_tx(&mut conn, room_id, bot_id).await
    }

    /// Resolves declared capabilities alongside room-narrowed effective
    /// permissions for a specific (or current) bot version.
    ///
    /// Always re-intersects the stored room grant against the target version's
    /// declared capabilities, required tools and processing policy so newly
    /// published bot versions never silently inherit ungranted room privileges.
    pub async fn resolve_effective_permissions(
        &self,
        room_id: &RoomId,
        bot_id: &BotId,
        version: Option<BotVersion>,
    ) -> Result<ResolvedBotRoomPermissions, RuntimeBotStoreError> {
        let mut conn = self.pool.acquire().await?;
        ensure_room_exists_tx(&mut conn, room_id).await?;
        let bot = load_bot_header_tx(&mut conn, bot_id).await?;
        let target_version = version.unwrap_or(bot.current_version);
        let definition = load_bot_version_tx(&mut conn, bot_id, target_version).await?;
        let grant = load_room_grant_tx(&mut conn, room_id, bot_id).await?;
        compute_resolved_permissions(room_id, &bot, &definition, grant.as_ref())
    }

    /// Reads the current bot summary, optionally enriched with effective
    /// permissions for a specific room.
    pub async fn get_bot_summary(
        &self,
        bot_id: &BotId,
        room_id: Option<&RoomId>,
    ) -> Result<BotSummaryRecord, RuntimeBotStoreError> {
        let mut conn = self.pool.acquire().await?;
        load_bot_summary_tx(&mut conn, bot_id, room_id).await
    }

    /// Reads the bot summary and full immutable version history.
    pub async fn get_bot_detail(
        &self,
        bot_id: &BotId,
        room_id: Option<&RoomId>,
    ) -> Result<BotDetailRecord, RuntimeBotStoreError> {
        let mut conn = self.pool.acquire().await?;
        load_bot_detail_tx(&mut conn, bot_id, room_id).await
    }

    /// Reads a specific immutable bot version record.
    pub async fn get_bot_version(
        &self,
        bot_id: &BotId,
        version: BotVersion,
    ) -> Result<BotVersionRecord, RuntimeBotStoreError> {
        let mut conn = self.pool.acquire().await?;
        load_bot_version_tx(&mut conn, bot_id, version).await
    }

    /// Reads the private full prompt instructions for an immutable bot version
    /// (for trusted harness assembly only; never exposed in chat receipts).
    pub async fn get_bot_version_instructions(
        &self,
        bot_id: &BotId,
        version: BotVersion,
    ) -> Result<String, RuntimeBotStoreError> {
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT instructions FROM bot_versions WHERE bot_id = ? AND version = ?",
        )
        .bind(bot_id.as_str())
        .bind(i64::from(version.get()))
        .fetch_optional(&self.pool)
        .await?;
        row.map(|(instructions,)| instructions).ok_or_else(|| {
            RuntimeBotStoreError::NotFound(format!("bot {} version {} not found", bot_id, version))
        })
    }

    /// Lists registered bots deterministically by `bot_id`, optionally filtered
    /// by lifecycle status and enriched with room-narrowed effective permissions.
    pub async fn list_bots(
        &self,
        filter: ListBotsFilter,
    ) -> Result<Vec<BotSummaryRecord>, RuntimeBotStoreError> {
        let mut conn = self.pool.acquire().await?;
        if let Some(room_id) = filter.room_id.as_ref() {
            ensure_room_exists_tx(&mut conn, room_id).await?;
        }
        let rows: Vec<BotHeaderRow> = match filter.status {
            Some(status) => {
                sqlx::query_as(
                    "SELECT bot_id, principal_id, status, current_version, revision, updated_at
                     FROM bots
                     WHERE status = ?
                     ORDER BY bot_id ASC",
                )
                .bind(status.as_str())
                .fetch_all(&mut *conn)
                .await?
            }
            None => {
                sqlx::query_as(
                    "SELECT bot_id, principal_id, status, current_version, revision, updated_at
                     FROM bots
                     ORDER BY bot_id ASC",
                )
                .fetch_all(&mut *conn)
                .await?
            }
        };

        let mut summaries = Vec::with_capacity(rows.len());
        for row in rows {
            let bot = decode_bot_header_row(row)?;
            let definition =
                load_bot_version_tx(&mut conn, &bot.bot_id, bot.current_version).await?;
            let effective_permissions = match filter.room_id.as_ref() {
                Some(room_id) => {
                    let grant = load_room_grant_tx(&mut conn, room_id, &bot.bot_id).await?;
                    Some(
                        compute_resolved_permissions(room_id, &bot, &definition, grant.as_ref())?
                            .effective_permissions,
                    )
                }
                None => None,
            };
            summaries.push(BotSummaryRecord {
                bot_id: bot.bot_id.as_str().to_owned(),
                principal_id: bot.principal_id.as_str().to_owned(),
                status: bot.status,
                current_version: bot.current_version.get(),
                revision: bot.revision.get(),
                definition,
                effective_permissions,
                updated_at: bot.updated_at,
            });
        }
        Ok(summaries)
    }

    /// Verifies that a bot is active and dispatchable, returning the target (or
    /// current) immutable version definition. Rejects disabled bots with
    /// [`RuntimeConflictCode::BotDisabled`].
    pub async fn ensure_bot_dispatchable(
        &self,
        bot_id: &BotId,
        version: Option<BotVersion>,
    ) -> Result<BotVersionRecord, RuntimeBotStoreError> {
        let mut conn = self.pool.acquire().await?;
        let bot = load_bot_header_tx(&mut conn, bot_id).await?;
        if bot.status == BotLifecycleStatus::Disabled {
            return Err(RuntimeBotStoreError::Conflict {
                code: RuntimeConflictCode::BotDisabled,
                detail: format!(
                    "bot {} is disabled and cannot accept new dispatches",
                    bot_id
                ),
            });
        }
        let target_version = version.unwrap_or(bot.current_version);
        load_bot_version_tx(&mut conn, bot_id, target_version).await
    }

    /// Computes domain [`EffectiveBotPermissions`] using full instructions and
    /// room-narrowed grants for a specific versioned bot.
    pub async fn resolve_domain_effective_permissions(
        &self,
        room_id: &RoomId,
        bot_id: &BotId,
        version: Option<BotVersion>,
        operator: &Principal,
    ) -> Result<EffectiveBotPermissions, RuntimeBotStoreError> {
        let mut conn = self.pool.acquire().await?;
        ensure_room_exists_tx(&mut conn, room_id).await?;
        let bot = load_bot_header_tx(&mut conn, bot_id).await?;
        let target_version = version.unwrap_or(bot.current_version);
        let (definition_record, instructions) =
            load_bot_version_with_instructions_tx(&mut conn, bot_id, target_version).await?;
        let definition = definition_record.to_domain_definition(operator, instructions)?;
        let grant = load_room_grant_tx(&mut conn, room_id, bot_id).await?;

        let effective_policy_record = effective_processing_policy_for_room(
            &definition_record.processing_policy,
            grant.as_ref(),
        );
        if effective_policy_record.allowed_local_endpoints.is_empty() {
            return Err(RuntimeBotStoreError::Conflict {
                code: RuntimeConflictCode::StalePolicyRevision,
                detail: "bot version local endpoints are disjoint from the active room grant; update the room grant to match the new bot version".to_owned(),
            });
        }
        let policy = effective_policy_record
            .to_domain()
            .map_err(|_| RuntimeBotStoreError::CorruptData("invalid effective room policy"))?;

        let (policy_revision, allowed_caps, allowed_tools) = match grant {
            Some(grant) => {
                let policy_revision = Revision::new(grant.policy_revision).map_err(|_| {
                    RuntimeBotStoreError::CorruptData("invalid room grant policy_revision")
                })?;
                let caps: BTreeSet<BotCapability> = grant
                    .granted_capabilities
                    .iter()
                    .map(|value| {
                        parse_bot_capability(value)
                            .ok_or(RuntimeBotStoreError::CorruptData("unknown bot capability"))
                    })
                    .collect::<Result<_, _>>()?;
                let tools: BTreeSet<ToolId> = grant
                    .allowed_tool_ids
                    .iter()
                    .map(|value| {
                        ToolId::parse(value)
                            .map_err(|_| RuntimeBotStoreError::CorruptData("invalid tool id"))
                    })
                    .collect::<Result<_, _>>()?;
                (policy_revision, caps, tools)
            }
            None => (Revision::zero(), BTreeSet::new(), BTreeSet::new()),
        };

        let room_grants = RoomBotGrants::new(
            room_id.clone(),
            policy_revision,
            allowed_caps,
            allowed_tools,
            definition.supported_output_types().clone(),
            policy,
        );
        Ok(EffectiveBotPermissions::resolve(&definition, &room_grants))
    }
}

struct BotHeader {
    bot_id: BotId,
    principal_id: PrincipalId,
    status: BotLifecycleStatus,
    current_version: BotVersion,
    revision: Revision,
    updated_at: String,
}

struct ValidatedVersionFields {
    instructions_digest: String,
    processing_policy: ProcessingPolicyRecord,
}

#[allow(clippy::too_many_arguments)]
fn validate_version_fields(
    bot_id: &BotId,
    display_name: &str,
    role: &str,
    instructions: &str,
    instructions_summary: &str,
    harness_id: &HarnessId,
    model_selection: &ModelSelection,
    supported_output_types: &BTreeSet<BotOutputType>,
    processing_policy: &ProcessingPolicyRecord,
    occurred_at: &str,
) -> Result<ValidatedVersionFields, RuntimeBotStoreError> {
    let mut errors = Vec::new();
    if !is_valid_contract_identifier(bot_id.as_str()) {
        errors.push(RuntimeValidationError::new(
            "bot_id",
            "invalid_identifier",
            "bot_id must match the contract identifier pattern (prefix_suffix)",
        ));
    }
    if display_name.trim().is_empty() || display_name.chars().count() > MAX_DISPLAY_NAME_CHARS {
        errors.push(RuntimeValidationError::new(
            "display_name",
            "invalid_length",
            "display_name must be 1..=120 non-blank characters",
        ));
    }
    if role.trim().is_empty() || role.chars().count() > MAX_ROLE_CHARS {
        errors.push(RuntimeValidationError::new(
            "role",
            "invalid_length",
            "role must be 1..=240 non-blank characters",
        ));
    }
    if instructions.trim().is_empty() || instructions.chars().count() > MAX_INSTRUCTIONS_CHARS {
        errors.push(RuntimeValidationError::new(
            "instructions",
            "invalid_length",
            "instructions must be 1..=16000 non-blank characters",
        ));
    }
    if instructions_summary.trim().is_empty()
        || instructions_summary.chars().count() > MAX_INSTRUCTIONS_SUMMARY_CHARS
    {
        errors.push(RuntimeValidationError::new(
            "instructions_summary",
            "invalid_length",
            "instructions_summary must be 1..=500 non-blank characters",
        ));
    }
    if !is_valid_runtime_slug(harness_id.as_str()) {
        errors.push(RuntimeValidationError::new(
            "harness_id",
            "invalid_identifier",
            "harness_id must be a lowercase runtime slug",
        ));
    }
    if model_selection.provider_alias().trim().is_empty()
        || model_selection.provider_alias().chars().count() > MAX_MODEL_FIELD_CHARS
    {
        errors.push(RuntimeValidationError::new(
            "model_selection.provider_alias",
            "invalid_length",
            "model provider_alias must be 1..=128 non-blank characters",
        ));
    }
    if model_selection.model_id().trim().is_empty()
        || model_selection.model_id().chars().count() > MAX_MODEL_FIELD_CHARS
    {
        errors.push(RuntimeValidationError::new(
            "model_selection.model_id",
            "invalid_length",
            "model_id must be 1..=128 non-blank characters",
        ));
    }
    if supported_output_types.is_empty() {
        errors.push(RuntimeValidationError::new(
            "supported_output_types",
            "required",
            "bot version must declare at least one supported output type",
        ));
    }
    if let Err(err) = validate_utc_timestamp(occurred_at, "occurred_at") {
        errors.push(err);
    }
    let normalized_policy = match processing_policy.normalized() {
        Ok(policy) => Some(policy),
        Err(policy_errors) => {
            errors.extend(policy_errors);
            None
        }
    };
    if !errors.is_empty() {
        return Err(RuntimeBotStoreError::Validation(errors));
    }

    let digest = Sha256::digest(instructions.as_bytes());
    Ok(ValidatedVersionFields {
        instructions_digest: encode_hex(&digest),
        processing_policy: normalized_policy
            .expect("normalized policy present when validation errors are empty"),
    })
}

#[allow(clippy::too_many_arguments)]
async fn insert_bot_version_tx(
    conn: &mut SqliteConnection,
    bot_id: &BotId,
    version: BotVersion,
    operator_principal_id: &PrincipalId,
    display_name: &str,
    role: &str,
    instructions: &str,
    instructions_summary: &str,
    instructions_digest: &str,
    harness_id: &HarnessId,
    model_selection: &ModelSelection,
    declared_capabilities: &BTreeSet<BotCapability>,
    required_tools: &BTreeSet<ToolId>,
    supported_output_types: &BTreeSet<BotOutputType>,
    processing_policy: &ProcessingPolicyRecord,
    created_at: &str,
) -> Result<BotVersionRecord, RuntimeBotStoreError> {
    let declared_caps_vec: Vec<String> = declared_capabilities
        .iter()
        .map(|cap| cap.as_str().to_owned())
        .collect();
    let required_tools_vec: Vec<String> = required_tools
        .iter()
        .map(|tool| tool.as_str().to_owned())
        .collect();
    let output_types_vec: Vec<String> = supported_output_types
        .iter()
        .map(|out| out.as_str().to_owned())
        .collect();

    let declared_caps_json = serde_json::to_string(&declared_caps_vec)
        .map_err(|_| RuntimeBotStoreError::CorruptData("serialize declared_capabilities"))?;
    let required_tools_json = serde_json::to_string(&required_tools_vec)
        .map_err(|_| RuntimeBotStoreError::CorruptData("serialize required_tools"))?;
    let output_types_json = serde_json::to_string(&output_types_vec)
        .map_err(|_| RuntimeBotStoreError::CorruptData("serialize supported_output_types"))?;
    let processing_policy_json = serde_json::to_string(processing_policy)
        .map_err(|_| RuntimeBotStoreError::CorruptData("serialize processing_policy"))?;

    sqlx::query(
        "INSERT INTO bot_versions (
            bot_id, version, operator_principal_id, display_name, role,
            instructions, instructions_summary, instructions_digest,
            harness_id, model_provider_alias, model_id,
            declared_capabilities_json, required_tools_json, supported_output_types_json,
            processing_policy_json, default_destination_kind, paid_api_disabled_in_v1, created_at
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?)",
    )
    .bind(bot_id.as_str())
    .bind(i64::from(version.get()))
    .bind(operator_principal_id.as_str())
    .bind(display_name)
    .bind(role)
    .bind(instructions)
    .bind(instructions_summary)
    .bind(instructions_digest)
    .bind(harness_id.as_str())
    .bind(model_selection.provider_alias())
    .bind(model_selection.model_id())
    .bind(&declared_caps_json)
    .bind(&required_tools_json)
    .bind(&output_types_json)
    .bind(&processing_policy_json)
    .bind(processing_policy.default_destination.kind.as_str())
    .bind(created_at)
    .execute(conn)
    .await?;

    Ok(BotVersionRecord {
        bot_id: bot_id.as_str().to_owned(),
        version: version.get(),
        operator_principal_id: operator_principal_id.as_str().to_owned(),
        display_name: display_name.to_owned(),
        role: role.to_owned(),
        instructions_summary: instructions_summary.to_owned(),
        instructions_digest: instructions_digest.to_owned(),
        harness_id: harness_id.as_str().to_owned(),
        model_selection: ModelSelectionRecord::from(model_selection),
        declared_capabilities: declared_caps_vec,
        required_tools: required_tools_vec,
        supported_output_types: output_types_vec,
        processing_policy: processing_policy.clone(),
        created_at: created_at.to_owned(),
    })
}

type BotHeaderRow = (String, String, String, i64, i64, String);

fn decode_bot_header_row(row: BotHeaderRow) -> Result<BotHeader, RuntimeBotStoreError> {
    let (raw_bot_id, raw_principal_id, raw_status, current_version, revision, updated_at) = row;
    let bot_id = BotId::parse(raw_bot_id)
        .map_err(|_| RuntimeBotStoreError::CorruptData("invalid stored bot_id"))?;
    let principal_id = PrincipalId::parse(raw_principal_id)
        .map_err(|_| RuntimeBotStoreError::CorruptData("invalid stored bot principal_id"))?;
    let status = BotLifecycleStatus::parse(&raw_status).ok_or(
        RuntimeBotStoreError::CorruptData("invalid stored bot status"),
    )?;
    let current_version = u32::try_from(current_version)
        .ok()
        .and_then(|value| BotVersion::new(value).ok())
        .ok_or(RuntimeBotStoreError::CorruptData(
            "invalid stored bot current_version",
        ))?;
    let revision = Revision::from_i64(revision)
        .map_err(|_| RuntimeBotStoreError::CorruptData("invalid stored bot revision"))?;
    Ok(BotHeader {
        bot_id,
        principal_id,
        status,
        current_version,
        revision,
        updated_at,
    })
}

async fn load_bot_header_tx(
    conn: &mut SqliteConnection,
    bot_id: &BotId,
) -> Result<BotHeader, RuntimeBotStoreError> {
    let row: Option<BotHeaderRow> = sqlx::query_as(
        "SELECT bot_id, principal_id, status, current_version, revision, updated_at
         FROM bots WHERE bot_id = ?",
    )
    .bind(bot_id.as_str())
    .fetch_optional(conn)
    .await?;
    let Some(row) = row else {
        return Err(RuntimeBotStoreError::NotFound(format!(
            "bot {} not found",
            bot_id
        )));
    };
    decode_bot_header_row(row)
}

type BotVersionRow = (
    String,
    i64,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
);

fn decode_bot_version_row(row: BotVersionRow) -> Result<BotVersionRecord, RuntimeBotStoreError> {
    let (
        bot_id,
        version,
        operator_principal_id,
        display_name,
        role,
        instructions_summary,
        instructions_digest,
        harness_id,
        model_provider_alias,
        model_id,
        declared_capabilities_json,
        required_tools_json,
        supported_output_types_json,
        processing_policy_json,
        created_at,
    ) = row;
    let version = u32::try_from(version)
        .ok()
        .filter(|value| *value >= 1)
        .ok_or(RuntimeBotStoreError::CorruptData(
            "invalid stored bot_version number",
        ))?;
    let declared_capabilities: Vec<String> = serde_json::from_str(&declared_capabilities_json)
        .map_err(|_| RuntimeBotStoreError::CorruptData("invalid declared_capabilities_json"))?;
    let required_tools: Vec<String> = serde_json::from_str(&required_tools_json)
        .map_err(|_| RuntimeBotStoreError::CorruptData("invalid required_tools_json"))?;
    let supported_output_types: Vec<String> = serde_json::from_str(&supported_output_types_json)
        .map_err(|_| RuntimeBotStoreError::CorruptData("invalid supported_output_types_json"))?;
    let processing_policy: ProcessingPolicyRecord =
        serde_json::from_str(&processing_policy_json)
            .map_err(|_| RuntimeBotStoreError::CorruptData("invalid processing_policy_json"))?;
    Ok(BotVersionRecord {
        bot_id,
        version,
        operator_principal_id,
        display_name,
        role,
        instructions_summary,
        instructions_digest,
        harness_id,
        model_selection: ModelSelectionRecord {
            provider_alias: model_provider_alias,
            model_id,
        },
        declared_capabilities,
        required_tools,
        supported_output_types,
        processing_policy,
        created_at,
    })
}

#[derive(sqlx::FromRow)]
struct BotVersionWithInstructionsRow {
    bot_id: String,
    version: i64,
    operator_principal_id: String,
    display_name: String,
    role: String,
    instructions: String,
    instructions_summary: String,
    instructions_digest: String,
    harness_id: String,
    model_provider_alias: String,
    model_id: String,
    declared_capabilities_json: String,
    required_tools_json: String,
    supported_output_types_json: String,
    processing_policy_json: String,
    created_at: String,
}

async fn load_bot_version_with_instructions_tx(
    conn: &mut SqliteConnection,
    bot_id: &BotId,
    version: BotVersion,
) -> Result<(BotVersionRecord, String), RuntimeBotStoreError> {
    let row: Option<BotVersionWithInstructionsRow> = sqlx::query_as(
        "SELECT bot_id, version, operator_principal_id, display_name, role,
                instructions, instructions_summary, instructions_digest,
                harness_id, model_provider_alias, model_id,
                declared_capabilities_json, required_tools_json, supported_output_types_json,
                processing_policy_json, created_at
         FROM bot_versions
         WHERE bot_id = ? AND version = ?",
    )
    .bind(bot_id.as_str())
    .bind(i64::from(version.get()))
    .fetch_optional(conn)
    .await?;
    let Some(row) = row else {
        return Err(RuntimeBotStoreError::NotFound(format!(
            "bot {} version {} not found",
            bot_id, version
        )));
    };
    let instructions = row.instructions;
    let record = decode_bot_version_row((
        row.bot_id,
        row.version,
        row.operator_principal_id,
        row.display_name,
        row.role,
        row.instructions_summary,
        row.instructions_digest,
        row.harness_id,
        row.model_provider_alias,
        row.model_id,
        row.declared_capabilities_json,
        row.required_tools_json,
        row.supported_output_types_json,
        row.processing_policy_json,
        row.created_at,
    ))?;
    Ok((record, instructions))
}

async fn load_bot_version_tx(
    conn: &mut SqliteConnection,
    bot_id: &BotId,
    version: BotVersion,
) -> Result<BotVersionRecord, RuntimeBotStoreError> {
    let row: Option<BotVersionRow> = sqlx::query_as(
        "SELECT bot_id, version, operator_principal_id, display_name, role,
                instructions_summary, instructions_digest,
                harness_id, model_provider_alias, model_id,
                declared_capabilities_json, required_tools_json, supported_output_types_json,
                processing_policy_json, created_at
         FROM bot_versions
         WHERE bot_id = ? AND version = ?",
    )
    .bind(bot_id.as_str())
    .bind(i64::from(version.get()))
    .fetch_optional(conn)
    .await?;
    let Some(row) = row else {
        return Err(RuntimeBotStoreError::NotFound(format!(
            "bot {} version {} not found",
            bot_id, version
        )));
    };
    decode_bot_version_row(row)
}

async fn load_bot_versions_tx(
    conn: &mut SqliteConnection,
    bot_id: &BotId,
) -> Result<Vec<BotVersionRecord>, RuntimeBotStoreError> {
    let rows: Vec<BotVersionRow> = sqlx::query_as(
        "SELECT bot_id, version, operator_principal_id, display_name, role,
                instructions_summary, instructions_digest,
                harness_id, model_provider_alias, model_id,
                declared_capabilities_json, required_tools_json, supported_output_types_json,
                processing_policy_json, created_at
         FROM bot_versions
         WHERE bot_id = ?
         ORDER BY version ASC",
    )
    .bind(bot_id.as_str())
    .fetch_all(conn)
    .await?;
    rows.into_iter().map(decode_bot_version_row).collect()
}

type RoomGrantRow = (
    String,
    String,
    i64,
    String,
    String,
    String,
    String,
    i64,
    i64,
    String,
    String,
);

pub(crate) async fn load_room_grant_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
    bot_id: &BotId,
) -> Result<Option<StoredBotRoomGrant>, RuntimeBotStoreError> {
    let row: Option<RoomGrantRow> = sqlx::query_as(
        "SELECT room_id, bot_id, policy_revision,
                granted_capabilities_json, denied_capabilities_json, allowed_tool_ids_json,
                effective_processing_policy_json,
                personal_resource_access_granted, private_publish_permission_granted,
                granted_by_principal_id, updated_at
         FROM bot_room_grants
         WHERE room_id = ? AND bot_id = ?",
    )
    .bind(room_id.as_str())
    .bind(bot_id.as_str())
    .fetch_optional(conn)
    .await?;
    let Some((
        room_id,
        bot_id,
        policy_revision,
        granted_capabilities_json,
        denied_capabilities_json,
        allowed_tool_ids_json,
        effective_processing_policy_json,
        personal_resource_access_granted,
        private_publish_permission_granted,
        granted_by_principal_id,
        updated_at,
    )) = row
    else {
        return Ok(None);
    };
    let policy_revision = u64::try_from(policy_revision)
        .map_err(|_| RuntimeBotStoreError::CorruptData("negative policy_revision"))?;
    let granted_capabilities: Vec<String> = serde_json::from_str(&granted_capabilities_json)
        .map_err(|_| RuntimeBotStoreError::CorruptData("invalid granted_capabilities_json"))?;
    let denied_capabilities: Vec<String> = serde_json::from_str(&denied_capabilities_json)
        .map_err(|_| RuntimeBotStoreError::CorruptData("invalid denied_capabilities_json"))?;
    let allowed_tool_ids: Vec<String> = serde_json::from_str(&allowed_tool_ids_json)
        .map_err(|_| RuntimeBotStoreError::CorruptData("invalid allowed_tool_ids_json"))?;
    let effective_processing_policy: ProcessingPolicyRecord =
        serde_json::from_str(&effective_processing_policy_json).map_err(|_| {
            RuntimeBotStoreError::CorruptData("invalid effective_processing_policy_json")
        })?;
    Ok(Some(StoredBotRoomGrant {
        room_id,
        bot_id,
        policy_revision,
        granted_capabilities,
        denied_capabilities,
        allowed_tool_ids,
        effective_processing_policy,
        personal_resource_access_granted: personal_resource_access_granted != 0,
        private_publish_permission_granted: private_publish_permission_granted != 0,
        granted_by_principal_id,
        updated_at,
    }))
}

/// Computes the room-narrowed effective processing policy from a bot's declared
/// policy and an optional room grant. When no room grant exists, fails closed
/// to local-only processing by stripping external destinations and paid-API
/// opt-in while preserving the bot's declared local endpoints.
pub(crate) fn effective_processing_policy_for_room(
    declared: &ProcessingPolicyRecord,
    grant: Option<&StoredBotRoomGrant>,
) -> ProcessingPolicyRecord {
    match grant {
        Some(grant) => declared.intersect(&grant.effective_processing_policy),
        None => ProcessingPolicyRecord {
            default_destination: declared.default_destination.clone(),
            allowed_local_endpoints: declared.allowed_local_endpoints.clone(),
            selected_external_destinations: Vec::new(),
            paid_api_opt_in: false,
            paid_api_disabled_in_v1: true,
            spending_policy: None,
        },
    }
}

fn compute_resolved_permissions(
    room_id: &RoomId,
    bot: &BotHeader,
    definition: &BotVersionRecord,
    grant: Option<&StoredBotRoomGrant>,
) -> Result<ResolvedBotRoomPermissions, RuntimeBotStoreError> {
    let declared_capabilities = definition.parsed_declared_capabilities()?;
    let declared_required_tools = definition.parsed_required_tools()?;
    let effective_processing_policy =
        effective_processing_policy_for_room(&definition.processing_policy, grant);

    let (
        policy_revision,
        granted_capabilities,
        allowed_tools,
        personal_resource_access_granted,
        private_publish_permission_granted,
    ) = match grant {
        Some(grant) => {
            let stored_granted: BTreeSet<BotCapability> = grant
                .granted_capabilities
                .iter()
                .map(|value| {
                    parse_bot_capability(value)
                        .ok_or(RuntimeBotStoreError::CorruptData("unknown bot capability"))
                })
                .collect::<Result<_, _>>()?;
            let stored_tools: BTreeSet<ToolId> = grant
                .allowed_tool_ids
                .iter()
                .map(|value| {
                    ToolId::parse(value)
                        .map_err(|_| RuntimeBotStoreError::CorruptData("invalid tool id"))
                })
                .collect::<Result<_, _>>()?;
            // Always intersect against the target version's declarations so
            // room grants can never exceed declared capabilities/tools/policy.
            let effective_caps: BTreeSet<BotCapability> = declared_capabilities
                .intersection(&stored_granted)
                .copied()
                .collect();
            let effective_tools: BTreeSet<ToolId> = declared_required_tools
                .intersection(&stored_tools)
                .cloned()
                .collect();
            (
                grant.policy_revision,
                effective_caps,
                effective_tools,
                grant.personal_resource_access_granted,
                grant.private_publish_permission_granted,
            )
        }
        None => (0, BTreeSet::new(), BTreeSet::new(), false, false),
    };

    let denied_capabilities: BTreeSet<BotCapability> = declared_capabilities
        .difference(&granted_capabilities)
        .copied()
        .collect();
    let missing_required_tools: BTreeSet<ToolId> = declared_required_tools
        .difference(&allowed_tools)
        .cloned()
        .collect();

    let bot_version = BotVersion::new(definition.version)
        .map_err(|_| RuntimeBotStoreError::CorruptData("invalid definition version"))?;

    Ok(ResolvedBotRoomPermissions {
        bot_id: bot.bot_id.clone(),
        bot_version,
        bot_status: bot.status,
        declared_capabilities,
        declared_required_tools,
        missing_required_tools,
        effective_permissions: EffectiveBotPermissionsRecord {
            room_id: room_id.as_str().to_owned(),
            policy_revision,
            granted_capabilities: granted_capabilities
                .iter()
                .map(|cap| cap.as_str().to_owned())
                .collect(),
            denied_capabilities: denied_capabilities
                .iter()
                .map(|cap| cap.as_str().to_owned())
                .collect(),
            allowed_tool_ids: allowed_tools
                .iter()
                .map(|tool| tool.as_str().to_owned())
                .collect(),
            effective_processing_policy,
            personal_resource_access_granted,
            private_publish_permission_granted,
        },
    })
}

async fn load_bot_summary_tx(
    conn: &mut SqliteConnection,
    bot_id: &BotId,
    room_id: Option<&RoomId>,
) -> Result<BotSummaryRecord, RuntimeBotStoreError> {
    let bot = load_bot_header_tx(conn, bot_id).await?;
    let definition = load_bot_version_tx(conn, bot_id, bot.current_version).await?;
    let effective_permissions = match room_id {
        Some(room_id) => {
            ensure_room_exists_tx(conn, room_id).await?;
            let grant = load_room_grant_tx(conn, room_id, bot_id).await?;
            Some(
                compute_resolved_permissions(room_id, &bot, &definition, grant.as_ref())?
                    .effective_permissions,
            )
        }
        None => None,
    };
    Ok(BotSummaryRecord {
        bot_id: bot.bot_id.as_str().to_owned(),
        principal_id: bot.principal_id.as_str().to_owned(),
        status: bot.status,
        current_version: bot.current_version.get(),
        revision: bot.revision.get(),
        definition,
        effective_permissions,
        updated_at: bot.updated_at,
    })
}

async fn load_bot_detail_tx(
    conn: &mut SqliteConnection,
    bot_id: &BotId,
    room_id: Option<&RoomId>,
) -> Result<BotDetailRecord, RuntimeBotStoreError> {
    let bot = load_bot_summary_tx(conn, bot_id, room_id).await?;
    let versions = load_bot_versions_tx(conn, bot_id).await?;
    if versions.is_empty() {
        return Err(RuntimeBotStoreError::CorruptData(
            "registered bot has zero version records",
        ));
    }
    Ok(BotDetailRecord { bot, versions })
}

pub(crate) async fn principal_kind_tx(
    conn: &mut SqliteConnection,
    principal_id: &PrincipalId,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT kind FROM principals WHERE id = ?")
        .bind(principal_id.as_str())
        .fetch_optional(conn)
        .await
}

pub(crate) async fn room_exists_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rooms WHERE id = ?)")
        .bind(room_id.as_str())
        .fetch_one(conn)
        .await
}

async fn ensure_human_principal_tx(
    conn: &mut SqliteConnection,
    principal_id: &PrincipalId,
    field: &'static str,
) -> Result<(), RuntimeBotStoreError> {
    match principal_kind_tx(conn, principal_id).await?.as_deref() {
        Some("human") => Ok(()),
        Some("bot") => Err(RuntimeBotStoreError::Forbidden(format!(
            "{field} must be a human principal, not a bot"
        ))),
        Some(_) => Err(RuntimeBotStoreError::CorruptData("unknown principal kind")),
        None => Err(RuntimeBotStoreError::NotFound(format!(
            "principal {} not found",
            principal_id
        ))),
    }
}

async fn ensure_or_create_bot_principal_tx(
    conn: &mut SqliteConnection,
    principal_id: &PrincipalId,
    display_name: &str,
    created_at: &str,
) -> Result<(), RuntimeBotStoreError> {
    match principal_kind_tx(&mut *conn, principal_id)
        .await?
        .as_deref()
    {
        Some("bot") => Ok(()),
        Some("human") => Err(RuntimeBotStoreError::Conflict {
            code: RuntimeConflictCode::BindingMismatch,
            detail: format!("principal {} is a human principal, not a bot", principal_id),
        }),
        Some(_) => Err(RuntimeBotStoreError::CorruptData("unknown principal kind")),
        None => {
            sqlx::query(
                "INSERT INTO principals (id, kind, display_name, created_at)
                 VALUES (?, 'bot', ?, ?)",
            )
            .bind(principal_id.as_str())
            .bind(display_name)
            .bind(created_at)
            .execute(conn)
            .await?;
            Ok(())
        }
    }
}

async fn ensure_room_exists_tx(
    conn: &mut SqliteConnection,
    room_id: &RoomId,
) -> Result<(), RuntimeBotStoreError> {
    if room_exists_tx(conn, room_id).await? {
        Ok(())
    } else {
        Err(RuntimeBotStoreError::NotFound(format!(
            "room {} not found",
            room_id
        )))
    }
}

#[allow(clippy::too_many_arguments)]
async fn insert_bot_audit_record_tx(
    conn: &mut SqliteConnection,
    operator_principal_id: &PrincipalId,
    bot_id: &BotId,
    bot_version: BotVersion,
    action_kind: &str,
    policy_decision: &str,
    policy_revision: i64,
    outcome_code: &str,
    outcome_summary: &str,
    occurred_at: &str,
    discriminator: u64,
) -> Result<(), RuntimeBotStoreError> {
    let audit_event_id = derive_audit_event_id(
        "bot",
        bot_id.as_str(),
        action_kind,
        occurred_at,
        discriminator,
    );
    sqlx::query(
        "INSERT INTO runtime_audit_records (
            audit_event_id, room_id, principal_id, authorizer_principal_id,
            bot_id, bot_version, run_id, execution_generation,
            tool_id, tool_version, tool_call_id, approval_id,
            action_kind, policy_decision, policy_revision,
            outcome_code, outcome_summary, redacted, occurred_at
         ) VALUES (
            ?, NULL, ?, ?, ?, ?, NULL, NULL,
            NULL, NULL, NULL, NULL,
            ?, ?, ?, ?, ?, 1, ?
         )",
    )
    .bind(&audit_event_id)
    .bind(operator_principal_id.as_str())
    .bind(operator_principal_id.as_str())
    .bind(bot_id.as_str())
    .bind(i64::from(bot_version.get()))
    .bind(action_kind)
    .bind(policy_decision)
    .bind(policy_revision)
    .bind(outcome_code)
    .bind(outcome_summary)
    .bind(occurred_at)
    .execute(conn)
    .await?;
    Ok(())
}

fn derive_bot_principal_id(bot_id: &BotId) -> Result<PrincipalId, RuntimeBotStoreError> {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:bot_principal:v1\0");
    hasher.update(bot_id.as_str().as_bytes());
    let digest = hasher.finalize();
    PrincipalId::parse(format!("botp_{}", encode_hex(&digest[..12])))
        .map_err(|_| RuntimeBotStoreError::CorruptData("derived bot principal id invalid"))
}

pub(crate) fn parse_bot_capability(value: &str) -> Option<BotCapability> {
    match value {
        "read_room_context" => Some(BotCapability::ReadRoomContext),
        "read_memory" => Some(BotCapability::ReadMemory),
        "read_documents" => Some(BotCapability::ReadDocuments),
        "inspect_portfolio" => Some(BotCapability::InspectPortfolio),
        "deterministic_calculation" => Some(BotCapability::DeterministicCalculation),
        "delegate_handoff" => Some(BotCapability::DelegateHandoff),
        "publish_contribution" => Some(BotCapability::PublishContribution),
        _ => None,
    }
}

pub(crate) fn parse_bot_output_type(value: &str) -> Option<BotOutputType> {
    match value {
        "contribution" => Some(BotOutputType::Contribution),
        "evidence_summary" => Some(BotOutputType::EvidenceSummary),
        "dissent" => Some(BotOutputType::Dissent),
        "calculation_report" => Some(BotOutputType::CalculationReport),
        "handoff_request" => Some(BotOutputType::HandoffRequest),
        _ => None,
    }
}

pub(crate) fn is_valid_runtime_slug(value: &str) -> bool {
    if value.is_empty() || value.len() > MAX_IDENTIFIER_BYTES {
        return false;
    }
    let bytes = value.as_bytes();
    bytes[0].is_ascii_lowercase()
        && bytes.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
}

pub(crate) fn is_valid_contract_identifier(value: &str) -> bool {
    if value.is_empty() || value.len() > MAX_IDENTIFIER_BYTES {
        return false;
    }
    let Some((prefix, suffix)) = value.split_once('_') else {
        return false;
    };
    !prefix.is_empty()
        && prefix.as_bytes()[0].is_ascii_lowercase()
        && prefix
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && !suffix.is_empty()
        && (suffix.as_bytes()[0].is_ascii_lowercase() || suffix.as_bytes()[0].is_ascii_digit())
        && suffix.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
}

pub(crate) fn is_valid_dotted_code(value: &str) -> bool {
    if value.is_empty() || value.len() > MAX_IDENTIFIER_BYTES {
        return false;
    }
    let bytes = value.as_bytes();
    bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.'))
}

pub(crate) fn validate_utc_timestamp(
    value: &str,
    field: &'static str,
) -> Result<DateTime<chrono::FixedOffset>, RuntimeValidationError> {
    if !crate::tx::has_canonical_utc_timestamp_shape(value) {
        return Err(RuntimeValidationError::new(
            field,
            "invalid_timestamp",
            "timestamp must be canonical RFC 3339 UTC ending in Z",
        ));
    }
    let parsed = DateTime::parse_from_rfc3339(value).map_err(|_| {
        RuntimeValidationError::new(
            field,
            "invalid_timestamp",
            "timestamp must be valid RFC 3339 UTC",
        )
    })?;
    if parsed.offset().local_minus_utc() != 0 {
        return Err(RuntimeValidationError::new(
            field,
            "invalid_timestamp",
            "timestamp offset must be UTC (Z)",
        ));
    }
    Ok(parsed)
}

pub(crate) fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

pub(crate) fn derive_audit_event_id(
    namespace: &str,
    entity_id: &str,
    action_kind: &str,
    occurred_at: &str,
    discriminator: u64,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"terminalq:runtime_audit:v1\0");
    hasher.update(namespace.as_bytes());
    hasher.update(b"\0");
    hasher.update(entity_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(action_kind.as_bytes());
    hasher.update(b"\0");
    hasher.update(occurred_at.as_bytes());
    hasher.update(b"\0");
    hasher.update(discriminator.to_be_bytes());
    let digest = hasher.finalize();
    format!("aud_{}", encode_hex(&digest[..12]))
}
