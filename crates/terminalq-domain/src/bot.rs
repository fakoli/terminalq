//! Stable bot identities, immutable versioned bot definitions, room-narrowed
//! effective permissions and local-first processing policies.

use crate::identity::{Principal, PrincipalId, PrincipalKind};
use crate::ids::Revision;
use crate::room::RoomId;
use crate::validate_lowercase_identifier;
use std::collections::BTreeSet;
use std::fmt;

/// Maximum ASCII byte length of validated tool version strings.
const MAX_VERSION_LEN: usize = 64;

/// Default local Anvil router endpoint identifier.
pub const DEFAULT_LOCAL_ENDPOINT_ID: &str = "local_anvil";

fn is_blank(value: &str) -> bool {
    value.trim().is_empty()
}

/// Stable identifier of a registered bot across all immutable versions.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BotId(String);

/// Error returned when a bot identifier is malformed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidBotId;

impl fmt::Display for InvalidBotId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("bot identifiers must be 1-128 chars, start lowercase, and use ascii lowercase, digits, . _ -")
    }
}

impl std::error::Error for InvalidBotId {}

impl BotId {
    /// Parses a stable bot identifier such as `bot_macro_analyst`.
    pub fn parse(value: impl AsRef<str>) -> Result<Self, InvalidBotId> {
        let value = value.as_ref();
        if !validate_lowercase_identifier(value) {
            return Err(InvalidBotId);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BotId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Monotonic positive version number of an immutable [`BotDefinition`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BotVersion(u32);

/// Error returned when a bot version number is zero or overflows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidBotVersion;

impl fmt::Display for InvalidBotVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("bot versions must be positive integers (>= 1)")
    }
}

impl std::error::Error for InvalidBotVersion {}

impl BotVersion {
    /// First version of a newly registered bot definition.
    pub const fn initial() -> Self {
        Self(1)
    }

    /// Validates a positive bot version number.
    pub fn new(value: u32) -> Result<Self, InvalidBotVersion> {
        if value == 0 {
            return Err(InvalidBotVersion);
        }
        Ok(Self(value))
    }

    pub const fn get(self) -> u32 {
        self.0
    }

    /// Returns the next monotonic version or fails on overflow.
    pub fn checked_next(self) -> Result<Self, InvalidBotVersion> {
        self.0
            .checked_add(1)
            .ok_or(InvalidBotVersion)
            .and_then(Self::new)
    }
}

impl fmt::Display for BotVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Stable identifier of a harness adapter (for example `synthetic` or `local_anvil`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HarnessId(String);

/// Error returned when a harness identifier is malformed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidHarnessId;

impl fmt::Display for InvalidHarnessId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("harness identifiers must be 1-128 chars, start lowercase, and use ascii lowercase, digits, . _ -")
    }
}

impl std::error::Error for InvalidHarnessId {}

impl HarnessId {
    pub fn parse(value: impl AsRef<str>) -> Result<Self, InvalidHarnessId> {
        let value = value.as_ref();
        if !validate_lowercase_identifier(value) {
            return Err(InvalidHarnessId);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for HarnessId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Stable identifier of an operator-approved tool manifest.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ToolId(String);

/// Error returned when a tool identifier is malformed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidToolId;

impl fmt::Display for InvalidToolId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("tool identifiers must be 1-128 chars, start lowercase, and use ascii lowercase, digits, . _ -")
    }
}

impl std::error::Error for InvalidToolId {}

impl ToolId {
    pub fn parse(value: impl AsRef<str>) -> Result<Self, InvalidToolId> {
        let value = value.as_ref();
        if !validate_lowercase_identifier(value) {
            return Err(InvalidToolId);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ToolId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Exact version string of an operator-approved tool manifest.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ToolVersion(String);

/// Error returned when a tool version string is malformed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidToolVersion;

impl fmt::Display for InvalidToolVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("tool versions must be 1-64 ASCII characters starting with alphanumeric and using . _ + -")
    }
}

impl std::error::Error for InvalidToolVersion {}

impl ToolVersion {
    pub fn parse(value: impl AsRef<str>) -> Result<Self, InvalidToolVersion> {
        let value = value.as_ref();
        if value.is_empty() || value.len() > MAX_VERSION_LEN {
            return Err(InvalidToolVersion);
        }
        let mut chars = value.chars();
        let first = chars.next().ok_or(InvalidToolVersion)?;
        if !first.is_ascii_alphanumeric() {
            return Err(InvalidToolVersion);
        }
        if !chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '+' | '-')) {
            return Err(InvalidToolVersion);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ToolVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Declared model selection for a bot version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSelection {
    provider_alias: String,
    model_id: String,
}

impl ModelSelection {
    /// Creates a validated model selection with non-blank provider alias and model id.
    pub fn new(
        provider_alias: impl Into<String>,
        model_id: impl Into<String>,
    ) -> Result<Self, BotDefinitionError> {
        let provider_alias = provider_alias.into();
        let model_id = model_id.into();
        if is_blank(&provider_alias) {
            return Err(BotDefinitionError::EmptyModelProviderAlias);
        }
        if is_blank(&model_id) {
            return Err(BotDefinitionError::EmptyModelId);
        }
        Ok(Self {
            provider_alias,
            model_id,
        })
    }

    pub fn provider_alias(&self) -> &str {
        &self.provider_alias
    }

    pub fn model_id(&self) -> &str {
        &self.model_id
    }
}

/// Capabilities that a bot may declare and a room may selectively grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BotCapability {
    ReadRoomContext,
    ReadMemory,
    ReadDocuments,
    InspectPortfolio,
    DeterministicCalculation,
    DelegateHandoff,
    PublishContribution,
}

impl BotCapability {
    pub const fn as_str(self) -> &'static str {
        match self {
            BotCapability::ReadRoomContext => "read_room_context",
            BotCapability::ReadMemory => "read_memory",
            BotCapability::ReadDocuments => "read_documents",
            BotCapability::InspectPortfolio => "inspect_portfolio",
            BotCapability::DeterministicCalculation => "deterministic_calculation",
            BotCapability::DelegateHandoff => "delegate_handoff",
            BotCapability::PublishContribution => "publish_contribution",
        }
    }
}

impl fmt::Display for BotCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Output types a bot version declares it can emit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BotOutputType {
    Contribution,
    EvidenceSummary,
    Dissent,
    CalculationReport,
    HandoffRequest,
}

impl BotOutputType {
    pub const fn as_str(self) -> &'static str {
        match self {
            BotOutputType::Contribution => "contribution",
            BotOutputType::EvidenceSummary => "evidence_summary",
            BotOutputType::Dissent => "dissent",
            BotOutputType::CalculationReport => "calculation_report",
            BotOutputType::HandoffRequest => "handoff_request",
        }
    }
}

impl fmt::Display for BotOutputType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Processing destination for model inference or tool execution.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ProcessingDestination {
    /// Local self-hosted processing (default in v1).
    Local { endpoint_id: String },
    /// Non-local destination requiring explicit selection and disclosure authorization.
    External { destination_id: String },
    /// Paid external API destination (disabled in v1; also requires opt-in and spending cap).
    PaidApi {
        provider_id: String,
        destination_id: String,
    },
}

impl ProcessingDestination {
    /// Default local processing destination (`local_anvil`).
    pub fn local_default() -> Self {
        Self::Local {
            endpoint_id: DEFAULT_LOCAL_ENDPOINT_ID.to_owned(),
        }
    }

    /// Creates a validated local processing destination.
    pub fn local(endpoint_id: impl Into<String>) -> Result<Self, ProcessingPolicyError> {
        let endpoint_id = endpoint_id.into();
        if !validate_lowercase_identifier(&endpoint_id) {
            return Err(ProcessingPolicyError::InvalidLocalEndpointIdentifier { endpoint_id });
        }
        Ok(Self::Local { endpoint_id })
    }

    /// Creates a validated external processing destination.
    pub fn external(destination_id: impl Into<String>) -> Result<Self, ProcessingPolicyError> {
        let destination_id = destination_id.into();
        if is_blank(&destination_id) {
            return Err(ProcessingPolicyError::EmptyDestinationIdentifier);
        }
        Ok(Self::External { destination_id })
    }

    /// Creates a validated paid API processing destination.
    pub fn paid_api(
        provider_id: impl Into<String>,
        destination_id: impl Into<String>,
    ) -> Result<Self, ProcessingPolicyError> {
        let provider_id = provider_id.into();
        let destination_id = destination_id.into();
        if is_blank(&provider_id) || is_blank(&destination_id) {
            return Err(ProcessingPolicyError::EmptyDestinationIdentifier);
        }
        Ok(Self::PaidApi {
            provider_id,
            destination_id,
        })
    }

    /// True only when processing stays local.
    pub fn is_local(&self) -> bool {
        matches!(self, Self::Local { .. })
    }

    /// True when all embedded destination identifiers are valid.
    pub fn has_valid_identifiers(&self) -> bool {
        match self {
            Self::Local { endpoint_id } => validate_lowercase_identifier(endpoint_id),
            Self::External { destination_id } => !is_blank(destination_id),
            Self::PaidApi {
                provider_id,
                destination_id,
            } => !is_blank(provider_id) && !is_blank(destination_id),
        }
    }
}

/// Enforceable spending cap required if paid API processing is ever enabled beyond v1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpendingPolicy {
    max_spend_micros: u64,
    currency: String,
}

impl SpendingPolicy {
    pub fn new(
        max_spend_micros: u64,
        currency: impl Into<String>,
    ) -> Result<Self, ProcessingPolicyError> {
        let currency = currency.into();
        if max_spend_micros == 0 || max_spend_micros > i64::MAX as u64 {
            return Err(ProcessingPolicyError::InvalidSpendingCap);
        }
        if is_blank(&currency) {
            return Err(ProcessingPolicyError::InvalidSpendingCap);
        }
        Ok(Self {
            max_spend_micros,
            currency,
        })
    }

    pub const fn max_spend_micros(&self) -> u64 {
        self.max_spend_micros
    }

    pub fn currency(&self) -> &str {
        &self.currency
    }
}

/// Explicit human disclosure authorization for sending affected data to an external destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisclosureAuthorization {
    authorizer: PrincipalId,
    destination_id: String,
    data_scope: String,
    policy_revision: Revision,
}

impl DisclosureAuthorization {
    /// Grants disclosure authorization for an external destination; bots cannot self-authorize.
    pub fn grant(
        authorizer: &Principal,
        destination_id: impl Into<String>,
        data_scope: impl Into<String>,
        policy_revision: Revision,
    ) -> Result<Self, ProcessingPolicyError> {
        if authorizer.kind() != PrincipalKind::Human {
            return Err(ProcessingPolicyError::BotDisclosureAuthorizationForbidden {
                principal: authorizer.id().clone(),
            });
        }
        let destination_id = destination_id.into();
        let data_scope = data_scope.into();
        if is_blank(&destination_id) {
            return Err(ProcessingPolicyError::EmptyDestinationIdentifier);
        }
        if is_blank(&data_scope) {
            return Err(ProcessingPolicyError::EmptyDisclosureScope);
        }
        Ok(Self {
            authorizer: authorizer.id().clone(),
            destination_id,
            data_scope,
            policy_revision,
        })
    }

    pub fn authorizer(&self) -> &PrincipalId {
        &self.authorizer
    }

    pub fn destination_id(&self) -> &str {
        &self.destination_id
    }

    pub fn data_scope(&self) -> &str {
        &self.data_scope
    }

    pub const fn policy_revision(&self) -> Revision {
        self.policy_revision
    }
}

/// Policy errors returned when processing destination authorization fails closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessingPolicyError {
    EmptyDestinationIdentifier,
    InvalidLocalEndpointIdentifier {
        endpoint_id: String,
    },
    LocalEndpointNotAllowed {
        endpoint_id: String,
    },
    EmptyDisclosureScope,
    InvalidSpendingCap,
    BotDisclosureAuthorizationForbidden {
        principal: PrincipalId,
    },
    ExternalProcessingNotAuthorized {
        destination_id: String,
    },
    ExternalDestinationNotSelected {
        destination_id: String,
    },
    DisclosureAuthorizationRequired {
        destination_id: String,
    },
    DisclosureDestinationMismatch {
        expected: String,
        actual: String,
    },
    DisclosureScopeMismatch {
        expected: String,
        actual: String,
    },
    PolicyRevisionMismatch {
        expected: Revision,
        actual: Revision,
    },
    PaidApiDisabledInV1 {
        provider_id: String,
    },
}

impl fmt::Display for ProcessingPolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyDestinationIdentifier => {
                f.write_str("processing destination identifier must not be blank")
            }
            Self::InvalidLocalEndpointIdentifier { endpoint_id } => write!(
                f,
                "local endpoint identifier {endpoint_id:?} must be 1-128 chars, start lowercase, and use ascii lowercase, digits, . _ -"
            ),
            Self::LocalEndpointNotAllowed { endpoint_id } => write!(
                f,
                "local processing endpoint {endpoint_id} is not allowed by the active policy"
            ),
            Self::EmptyDisclosureScope => f.write_str("disclosure data scope must not be blank"),
            Self::InvalidSpendingCap => f.write_str(
                "spending policy requires a positive SQLite-compatible cap and non-blank currency",
            ),
            Self::BotDisclosureAuthorizationForbidden { principal } => {
                write!(
                    f,
                    "bot principal {principal} cannot grant external disclosure authorization"
                )
            }
            Self::ExternalProcessingNotAuthorized { destination_id } => {
                write!(
                    f,
                    "external processing destination {destination_id} is refused without explicit consent"
                )
            }
            Self::ExternalDestinationNotSelected { destination_id } => {
                write!(
                    f,
                    "external processing destination {destination_id} is not in the selected destination allowlist"
                )
            }
            Self::DisclosureAuthorizationRequired { destination_id } => {
                write!(
                    f,
                    "external processing destination {destination_id} requires explicit disclosure authorization"
                )
            }
            Self::DisclosureDestinationMismatch { expected, actual } => {
                write!(
                    f,
                    "disclosure authorization destination {actual} does not match requested destination {expected}"
                )
            }
            Self::DisclosureScopeMismatch { expected, actual } => {
                write!(
                    f,
                    "disclosure authorization scope {actual} does not match requested scope {expected}"
                )
            }
            Self::PolicyRevisionMismatch { expected, actual } => {
                write!(
                    f,
                    "disclosure authorization policy revision {actual} does not match active revision {expected}"
                )
            }
            Self::PaidApiDisabledInV1 { provider_id } => {
                write!(
                    f,
                    "paid API processing for provider {provider_id} is disabled in v1"
                )
            }
        }
    }
}

impl std::error::Error for ProcessingPolicyError {}

/// Local-first processing policy that refuses unauthorized external destinations,
/// pins allowed local endpoints, and keeps paid APIs disabled in v1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessingPolicy {
    default_destination: ProcessingDestination,
    allowed_local_endpoints: BTreeSet<String>,
    selected_external_destinations: BTreeSet<String>,
    paid_api_opt_in: bool,
    spending_policy: Option<SpendingPolicy>,
}

impl Default for ProcessingPolicy {
    fn default() -> Self {
        Self::local_default()
    }
}

impl ProcessingPolicy {
    /// Local-first v1 default: local Anvil router, external processing blocked,
    /// and paid APIs disabled.
    pub fn local_default() -> Self {
        Self {
            default_destination: ProcessingDestination::local_default(),
            allowed_local_endpoints: BTreeSet::from([DEFAULT_LOCAL_ENDPOINT_ID.to_owned()]),
            selected_external_destinations: BTreeSet::new(),
            paid_api_opt_in: false,
            spending_policy: None,
        }
    }

    /// Creates a local-first policy pinned to an explicit local endpoint identifier.
    pub fn local_only(endpoint_id: impl Into<String>) -> Result<Self, ProcessingPolicyError> {
        let endpoint_id = endpoint_id.into();
        let default_destination = ProcessingDestination::local(endpoint_id.clone())?;
        Ok(Self {
            default_destination,
            allowed_local_endpoints: BTreeSet::from([endpoint_id]),
            selected_external_destinations: BTreeSet::new(),
            paid_api_opt_in: false,
            spending_policy: None,
        })
    }

    /// Explicitly opts into a bounded allowlist of non-paid external destinations
    /// while keeping local processing as the default and paid APIs disabled in v1.
    pub fn with_selected_external_destinations<I, S>(
        mut self,
        destinations: I,
    ) -> Result<Self, ProcessingPolicyError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut selected = BTreeSet::new();
        for destination in destinations {
            let destination = destination.into();
            if is_blank(&destination) {
                return Err(ProcessingPolicyError::EmptyDestinationIdentifier);
            }
            selected.insert(destination);
        }
        if selected.is_empty() {
            return Err(ProcessingPolicyError::EmptyDestinationIdentifier);
        }
        self.selected_external_destinations = selected;
        Ok(self)
    }

    /// Records a separate affirmative paid-API opt-in and spending policy.
    /// Paid APIs remain disabled in v1 regardless of opt-in.
    pub fn with_paid_api_opt_in(mut self, spending_policy: SpendingPolicy) -> Self {
        self.paid_api_opt_in = true;
        self.spending_policy = Some(spending_policy);
        self
    }

    pub fn default_destination(&self) -> &ProcessingDestination {
        &self.default_destination
    }

    pub fn allowed_local_endpoints(&self) -> &BTreeSet<String> {
        &self.allowed_local_endpoints
    }

    pub fn allows_external_processing(&self) -> bool {
        !self.selected_external_destinations.is_empty()
    }

    pub fn selected_external_destinations(&self) -> &BTreeSet<String> {
        &self.selected_external_destinations
    }

    pub const fn is_paid_api_disabled_in_v1(&self) -> bool {
        true
    }

    pub const fn has_paid_api_opt_in(&self) -> bool {
        self.paid_api_opt_in
    }

    pub fn spending_policy(&self) -> Option<&SpendingPolicy> {
        self.spending_policy.as_ref()
    }

    /// Intersects two policies, keeping only local endpoints and external
    /// destinations that both policies permit.
    pub fn intersect(&self, other: &Self) -> Self {
        let allowed_local_endpoints: BTreeSet<String> = self
            .allowed_local_endpoints
            .intersection(&other.allowed_local_endpoints)
            .cloned()
            .collect();
        let default_destination = match &self.default_destination {
            ProcessingDestination::Local { endpoint_id }
                if allowed_local_endpoints.contains(endpoint_id) =>
            {
                self.default_destination.clone()
            }
            _ => allowed_local_endpoints
                .iter()
                .next()
                .map(|endpoint_id| ProcessingDestination::Local {
                    endpoint_id: endpoint_id.clone(),
                })
                .unwrap_or_else(|| self.default_destination.clone()),
        };
        let selected_external_destinations: BTreeSet<String> = self
            .selected_external_destinations
            .intersection(&other.selected_external_destinations)
            .cloned()
            .collect();
        let paid_api_opt_in = self.paid_api_opt_in && other.paid_api_opt_in;
        let spending_policy = match (&self.spending_policy, &other.spending_policy) {
            (Some(left), Some(right)) if left.currency == right.currency => Some(SpendingPolicy {
                max_spend_micros: left.max_spend_micros.min(right.max_spend_micros),
                currency: left.currency.clone(),
            }),
            _ => None,
        };
        Self {
            default_destination,
            allowed_local_endpoints,
            selected_external_destinations,
            paid_api_opt_in,
            spending_policy,
        }
    }

    /// Resolves and authorizes a requested processing destination.
    ///
    /// When `requested` is `None`, local processing is chosen by default and
    /// verified against `allowed_local_endpoints`. External destinations fail
    /// closed without explicit consent, destination selection, and matching
    /// human disclosure authorization for the requested data scope. Paid APIs
    /// always fail closed in v1.
    pub fn authorize_destination(
        &self,
        requested: Option<&ProcessingDestination>,
        disclosure: Option<&DisclosureAuthorization>,
        requested_data_scope: Option<&str>,
        active_policy_revision: Revision,
    ) -> Result<ProcessingDestination, ProcessingPolicyError> {
        let candidate = requested.unwrap_or(&self.default_destination);
        match candidate {
            ProcessingDestination::Local { endpoint_id } => {
                if !validate_lowercase_identifier(endpoint_id) {
                    return Err(ProcessingPolicyError::InvalidLocalEndpointIdentifier {
                        endpoint_id: endpoint_id.clone(),
                    });
                }
                if !self.allowed_local_endpoints.contains(endpoint_id) {
                    return Err(ProcessingPolicyError::LocalEndpointNotAllowed {
                        endpoint_id: endpoint_id.clone(),
                    });
                }
                Ok(candidate.clone())
            }
            ProcessingDestination::External { destination_id } => {
                self.authorize_external(
                    destination_id,
                    disclosure,
                    requested_data_scope,
                    active_policy_revision,
                )?;
                Ok(candidate.clone())
            }
            ProcessingDestination::PaidApi { provider_id, .. } => {
                Err(ProcessingPolicyError::PaidApiDisabledInV1 {
                    provider_id: provider_id.clone(),
                })
            }
        }
    }

    fn authorize_external(
        &self,
        destination_id: &str,
        disclosure: Option<&DisclosureAuthorization>,
        requested_data_scope: Option<&str>,
        active_policy_revision: Revision,
    ) -> Result<(), ProcessingPolicyError> {
        if is_blank(destination_id) {
            return Err(ProcessingPolicyError::EmptyDestinationIdentifier);
        }
        if !self.allows_external_processing() {
            return Err(ProcessingPolicyError::ExternalProcessingNotAuthorized {
                destination_id: destination_id.to_owned(),
            });
        }
        if !self.selected_external_destinations.contains(destination_id) {
            return Err(ProcessingPolicyError::ExternalDestinationNotSelected {
                destination_id: destination_id.to_owned(),
            });
        }
        let Some(disclosure) = disclosure else {
            return Err(ProcessingPolicyError::DisclosureAuthorizationRequired {
                destination_id: destination_id.to_owned(),
            });
        };
        if disclosure.destination_id() != destination_id {
            return Err(ProcessingPolicyError::DisclosureDestinationMismatch {
                expected: destination_id.to_owned(),
                actual: disclosure.destination_id().to_owned(),
            });
        }
        let Some(expected_scope) = requested_data_scope.filter(|scope| !is_blank(scope)) else {
            return Err(ProcessingPolicyError::EmptyDisclosureScope);
        };
        if disclosure.data_scope() != expected_scope {
            return Err(ProcessingPolicyError::DisclosureScopeMismatch {
                expected: expected_scope.to_owned(),
                actual: disclosure.data_scope().to_owned(),
            });
        }
        if disclosure.policy_revision() != active_policy_revision {
            return Err(ProcessingPolicyError::PolicyRevisionMismatch {
                expected: active_policy_revision,
                actual: disclosure.policy_revision(),
            });
        }
        Ok(())
    }
}

/// Errors returned when constructing or versioning a [`BotDefinition`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotDefinitionError {
    BotOperatorMustBeHuman { principal: PrincipalId },
    EmptyRole,
    EmptyInstructions,
    EmptyModelProviderAlias,
    EmptyModelId,
    EmptySupportedOutputTypes,
    VersionOverflow,
}

impl fmt::Display for BotDefinitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BotOperatorMustBeHuman { principal } => {
                write!(f, "bot operator {principal} must be a human principal")
            }
            Self::EmptyRole => f.write_str("bot role must not be blank"),
            Self::EmptyInstructions => f.write_str("bot instructions must not be blank"),
            Self::EmptyModelProviderAlias => {
                f.write_str("model selection provider alias must not be blank")
            }
            Self::EmptyModelId => f.write_str("model selection model id must not be blank"),
            Self::EmptySupportedOutputTypes => {
                f.write_str("bot definition must declare at least one supported output type")
            }
            Self::VersionOverflow => f.write_str("bot version counter overflowed"),
        }
    }
}

impl std::error::Error for BotDefinitionError {}

/// Specification payload used to construct an immutable [`BotDefinition`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotDefinitionSpec {
    pub role: String,
    pub instructions: String,
    pub harness: HarnessId,
    pub model_selection: ModelSelection,
    pub declared_capabilities: BTreeSet<BotCapability>,
    pub required_tools: BTreeSet<ToolId>,
    pub supported_output_types: BTreeSet<BotOutputType>,
    pub processing_policy: ProcessingPolicy,
}

/// Immutable, versioned definition of a specialist bot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotDefinition {
    bot_id: BotId,
    version: BotVersion,
    operator: PrincipalId,
    role: String,
    instructions: String,
    harness: HarnessId,
    model_selection: ModelSelection,
    declared_capabilities: BTreeSet<BotCapability>,
    required_tools: BTreeSet<ToolId>,
    supported_output_types: BTreeSet<BotOutputType>,
    processing_policy: ProcessingPolicy,
}

impl BotDefinition {
    /// Creates an immutable bot definition version owned by a human operator.
    pub fn new(
        bot_id: BotId,
        version: BotVersion,
        operator: &Principal,
        spec: BotDefinitionSpec,
    ) -> Result<Self, BotDefinitionError> {
        if operator.kind() != PrincipalKind::Human {
            return Err(BotDefinitionError::BotOperatorMustBeHuman {
                principal: operator.id().clone(),
            });
        }
        if is_blank(&spec.role) {
            return Err(BotDefinitionError::EmptyRole);
        }
        if is_blank(&spec.instructions) {
            return Err(BotDefinitionError::EmptyInstructions);
        }
        if spec.supported_output_types.is_empty() {
            return Err(BotDefinitionError::EmptySupportedOutputTypes);
        }
        Ok(Self {
            bot_id,
            version,
            operator: operator.id().clone(),
            role: spec.role,
            instructions: spec.instructions,
            harness: spec.harness,
            model_selection: spec.model_selection,
            declared_capabilities: spec.declared_capabilities,
            required_tools: spec.required_tools,
            supported_output_types: spec.supported_output_types,
            processing_policy: spec.processing_policy,
        })
    }

    /// Produces the next immutable version for the same stable `BotId` without
    /// mutating the historical version.
    pub fn next_version(
        &self,
        operator: &Principal,
        spec: BotDefinitionSpec,
    ) -> Result<Self, BotDefinitionError> {
        let next_version = self
            .version
            .checked_next()
            .map_err(|_| BotDefinitionError::VersionOverflow)?;
        Self::new(self.bot_id.clone(), next_version, operator, spec)
    }

    pub fn bot_id(&self) -> &BotId {
        &self.bot_id
    }

    pub const fn version(&self) -> BotVersion {
        self.version
    }

    pub fn operator(&self) -> &PrincipalId {
        &self.operator
    }

    pub fn role(&self) -> &str {
        &self.role
    }

    pub fn instructions(&self) -> &str {
        &self.instructions
    }

    pub fn harness(&self) -> &HarnessId {
        &self.harness
    }

    pub fn model_selection(&self) -> &ModelSelection {
        &self.model_selection
    }

    pub fn declared_capabilities(&self) -> &BTreeSet<BotCapability> {
        &self.declared_capabilities
    }

    pub fn required_tools(&self) -> &BTreeSet<ToolId> {
        &self.required_tools
    }

    pub fn supported_output_types(&self) -> &BTreeSet<BotOutputType> {
        &self.supported_output_types
    }

    pub fn processing_policy(&self) -> &ProcessingPolicy {
        &self.processing_policy
    }
}

/// Room-level permission grants that narrow a bot's declared capabilities and tools.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomBotGrants {
    room_id: RoomId,
    policy_revision: Revision,
    allowed_capabilities: BTreeSet<BotCapability>,
    allowed_tools: BTreeSet<ToolId>,
    allowed_output_types: BTreeSet<BotOutputType>,
    processing_policy: ProcessingPolicy,
}

impl RoomBotGrants {
    pub fn new(
        room_id: RoomId,
        policy_revision: Revision,
        allowed_capabilities: BTreeSet<BotCapability>,
        allowed_tools: BTreeSet<ToolId>,
        allowed_output_types: BTreeSet<BotOutputType>,
        processing_policy: ProcessingPolicy,
    ) -> Self {
        Self {
            room_id,
            policy_revision,
            allowed_capabilities,
            allowed_tools,
            allowed_output_types,
            processing_policy,
        }
    }

    pub fn room_id(&self) -> &RoomId {
        &self.room_id
    }

    pub const fn policy_revision(&self) -> Revision {
        self.policy_revision
    }

    pub fn allowed_capabilities(&self) -> &BTreeSet<BotCapability> {
        &self.allowed_capabilities
    }

    pub fn allowed_tools(&self) -> &BTreeSet<ToolId> {
        &self.allowed_tools
    }

    pub fn allowed_output_types(&self) -> &BTreeSet<BotOutputType> {
        &self.allowed_output_types
    }

    pub fn processing_policy(&self) -> &ProcessingPolicy {
        &self.processing_policy
    }
}

/// Room-narrowed effective permissions for a specific versioned bot, keeping
/// declared capabilities and effective room permissions explicitly distinguishable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveBotPermissions {
    room_id: RoomId,
    bot_id: BotId,
    bot_version: BotVersion,
    policy_revision: Revision,
    declared_capabilities: BTreeSet<BotCapability>,
    effective_capabilities: BTreeSet<BotCapability>,
    denied_capabilities: BTreeSet<BotCapability>,
    declared_required_tools: BTreeSet<ToolId>,
    effective_tools: BTreeSet<ToolId>,
    missing_required_tools: BTreeSet<ToolId>,
    declared_output_types: BTreeSet<BotOutputType>,
    effective_output_types: BTreeSet<BotOutputType>,
    effective_processing_policy: ProcessingPolicy,
}

impl EffectiveBotPermissions {
    /// Computes the strict intersection of a bot's declared specification and a
    /// room's narrower grants while preserving both declared and effective sets.
    pub fn resolve(definition: &BotDefinition, grants: &RoomBotGrants) -> Self {
        let declared_capabilities = definition.declared_capabilities().clone();
        let effective_capabilities: BTreeSet<_> = declared_capabilities
            .intersection(grants.allowed_capabilities())
            .copied()
            .collect();
        let denied_capabilities: BTreeSet<_> = declared_capabilities
            .difference(&effective_capabilities)
            .copied()
            .collect();

        let declared_required_tools = definition.required_tools().clone();
        let effective_tools: BTreeSet<_> = declared_required_tools
            .intersection(grants.allowed_tools())
            .cloned()
            .collect();
        let missing_required_tools: BTreeSet<_> = declared_required_tools
            .difference(&effective_tools)
            .cloned()
            .collect();

        let declared_output_types = definition.supported_output_types().clone();
        let effective_output_types: BTreeSet<_> = declared_output_types
            .intersection(grants.allowed_output_types())
            .copied()
            .collect();

        let effective_processing_policy = definition
            .processing_policy()
            .intersect(grants.processing_policy());

        Self {
            room_id: grants.room_id().clone(),
            bot_id: definition.bot_id().clone(),
            bot_version: definition.version(),
            policy_revision: grants.policy_revision(),
            declared_capabilities,
            effective_capabilities,
            denied_capabilities,
            declared_required_tools,
            effective_tools,
            missing_required_tools,
            declared_output_types,
            effective_output_types,
            effective_processing_policy,
        }
    }

    pub fn room_id(&self) -> &RoomId {
        &self.room_id
    }

    pub fn bot_id(&self) -> &BotId {
        &self.bot_id
    }

    pub const fn bot_version(&self) -> BotVersion {
        self.bot_version
    }

    pub const fn policy_revision(&self) -> Revision {
        self.policy_revision
    }

    pub fn declared_capabilities(&self) -> &BTreeSet<BotCapability> {
        &self.declared_capabilities
    }

    pub fn effective_capabilities(&self) -> &BTreeSet<BotCapability> {
        &self.effective_capabilities
    }

    pub fn denied_capabilities(&self) -> &BTreeSet<BotCapability> {
        &self.denied_capabilities
    }

    pub fn declared_required_tools(&self) -> &BTreeSet<ToolId> {
        &self.declared_required_tools
    }

    pub fn effective_tools(&self) -> &BTreeSet<ToolId> {
        &self.effective_tools
    }

    pub fn missing_required_tools(&self) -> &BTreeSet<ToolId> {
        &self.missing_required_tools
    }

    pub fn declared_output_types(&self) -> &BTreeSet<BotOutputType> {
        &self.declared_output_types
    }

    pub fn effective_output_types(&self) -> &BTreeSet<BotOutputType> {
        &self.effective_output_types
    }

    pub fn effective_processing_policy(&self) -> &ProcessingPolicy {
        &self.effective_processing_policy
    }

    pub fn has_declared_capability(&self, capability: BotCapability) -> bool {
        self.declared_capabilities.contains(&capability)
    }

    pub fn has_effective_capability(&self, capability: BotCapability) -> bool {
        self.effective_capabilities.contains(&capability)
    }

    pub fn can_use_tool(&self, tool_id: &ToolId) -> bool {
        self.effective_tools.contains(tool_id)
    }

    pub fn all_required_tools_granted(&self) -> bool {
        self.missing_required_tools.is_empty()
    }

    /// Evaluates a processing destination against the room-narrowed policy.
    pub fn authorize_processing(
        &self,
        requested: Option<&ProcessingDestination>,
        disclosure: Option<&DisclosureAuthorization>,
        requested_data_scope: Option<&str>,
    ) -> Result<ProcessingDestination, ProcessingPolicyError> {
        self.effective_processing_policy.authorize_destination(
            requested,
            disclosure,
            requested_data_scope,
            self.policy_revision,
        )
    }
}
