//! Centralized fail-closed Policy Service for principal attribution, object
//! visibility, intersectional service authorization, local-only processing
//! destinations, and redacted local audit records.
//!
//! This module lives in `terminalq-domain` and uses only the Rust standard
//! library plus sibling domain modules (zero HTTP, SQLite, crypto or OS
//! keychain dependencies).

use crate::bot::{
    BotId, DisclosureAuthorization, ProcessingDestination, ProcessingPolicy, ProcessingPolicyError,
};
use crate::bot_run::BotRunId;
use crate::identity::{Principal, PrincipalId, PrincipalKind};
use crate::ids::Revision;
use crate::room::{ResourceId, Room, RoomId};
use crate::validate_lowercase_identifier;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Initial v1 read-only service capabilities permitted by D003.
/// Any capability outside this explicit allowlist fails closed.
pub const SUPPORTED_READ_ONLY_SERVICE_SCOPES: &[&str] =
    &["portfolio.read", "watchlist.read", "market_data.read"];

/// Plain keyword markers that must never appear unredacted in diagnostic text.
const SENSITIVE_KEYWORD_MARKERS: &[&str] = &[
    "secret",
    "token",
    "password",
    "cookie",
    "bearer",
    "apikey",
    "api_key",
    "authorization:",
    "authorization=",
    "jwt",
    "tq_session",
];

/// Prefixed credential formats checked with token-boundary awareness so
/// ordinary hyphenated identifiers (`rm_desk-alpha`, `obj_task-1`) or CSS/JS
/// identifiers (`mask-image`, `task-list`) are not misclassified.
const SENSITIVE_TOKEN_PREFIXES: &[(&str, usize)] = &[("sk-", 6), ("ghp_", 6), ("xoxb-", 6)];

/// Operating mode observed by [`PolicyService`].
///
/// Synthetic and live modes execute identical identity, visibility,
/// intersectional service and destination enforcement paths (R020).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PolicyMode {
    Synthetic,
    Live,
}

impl PolicyMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Synthetic => "synthetic",
            Self::Live => "live",
        }
    }
}

/// Role held by an authenticated principal within the workspace or a room.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PrincipalRole {
    Reader,
    Member,
    Owner,
}

impl PrincipalRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reader => "reader",
            Self::Member => "member",
            Self::Owner => "owner",
        }
    }

    /// Returns true if `self` satisfies at least `required`.
    pub const fn satisfies(self, required: Self) -> bool {
        matches!(
            (self, required),
            (Self::Owner, _)
                | (Self::Member, Self::Member | Self::Reader)
                | (Self::Reader, Self::Reader)
        )
    }
}

/// Protected surfaces across which [`PolicyService`] enforces ownership,
/// membership, role and object visibility (R002).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProtectedSurface {
    Rest,
    SseSubscription,
    SseReplay,
    Snapshot,
    Search,
    Export,
    Artifact,
    Citation,
    ToolResult,
    Memory,
}

impl ProtectedSurface {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rest => "rest",
            Self::SseSubscription => "sse_subscription",
            Self::SseReplay => "sse_replay",
            Self::Snapshot => "snapshot",
            Self::Search => "search",
            Self::Export => "export",
            Self::Artifact => "artifact",
            Self::Citation => "citation",
            Self::ToolResult => "tool_result",
            Self::Memory => "memory",
        }
    }

    /// All protected surfaces covered by server-side policy enforcement.
    pub const ALL: [Self; 10] = [
        Self::Rest,
        Self::SseSubscription,
        Self::SseReplay,
        Self::Snapshot,
        Self::Search,
        Self::Export,
        Self::Artifact,
        Self::Citation,
        Self::ToolResult,
        Self::Memory,
    ];
}

/// Protected operation kind evaluated by [`PolicyService`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OperationKind {
    Read,
    Write,
    Delete,
    Publish,
    Export,
    ExecuteService,
    ProcessDestination,
}

impl OperationKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Delete => "delete",
            Self::Publish => "publish",
            Self::Export => "export",
            Self::ExecuteService => "execute_service",
            Self::ProcessDestination => "process_destination",
        }
    }
}

/// Complete attribution required for any bot-initiated or bot-executed action (R001).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotActionAttribution {
    acting_bot_principal: Principal,
    acting_bot_id: BotId,
    initiating_user: Principal,
    initiating_session_id: String,
    initiating_role: PrincipalRole,
    room_id: RoomId,
    originating_execution: BotRunId,
}

/// Validation errors when constructing authenticated caller identities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttributionError {
    ExpectedHumanPrincipal,
    ExpectedBotPrincipal,
    EmptySessionId,
    BotCannotBeInitiatingUser,
}

impl fmt::Display for AttributionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ExpectedHumanPrincipal => {
                f.write_str("expected an authenticated human principal")
            }
            Self::ExpectedBotPrincipal => f.write_str("expected a bot principal for acting_bot"),
            Self::EmptySessionId => {
                f.write_str("authenticated session identifier must not be blank")
            }
            Self::BotCannotBeInitiatingUser => {
                f.write_str("acting bot principal must be distinct from the initiating human user")
            }
        }
    }
}

impl std::error::Error for AttributionError {}

impl BotActionAttribution {
    /// Constructs validated attribution for a bot action, requiring a bot
    /// principal, a distinct initiating human principal, an active session ID,
    /// a room ID and an originating [`BotRunId`].
    pub fn new(
        acting_bot_principal: Principal,
        acting_bot_id: BotId,
        initiating_user: Principal,
        initiating_session_id: impl Into<String>,
        initiating_role: PrincipalRole,
        room_id: RoomId,
        originating_execution: BotRunId,
    ) -> Result<Self, AttributionError> {
        if acting_bot_principal.kind() != PrincipalKind::Bot {
            return Err(AttributionError::ExpectedBotPrincipal);
        }
        if initiating_user.kind() != PrincipalKind::Human {
            return Err(AttributionError::ExpectedHumanPrincipal);
        }
        if acting_bot_principal.id() == initiating_user.id() {
            return Err(AttributionError::BotCannotBeInitiatingUser);
        }
        let initiating_session_id = initiating_session_id.into();
        if initiating_session_id.trim().is_empty() {
            return Err(AttributionError::EmptySessionId);
        }
        Ok(Self {
            acting_bot_principal,
            acting_bot_id,
            initiating_user,
            initiating_session_id,
            initiating_role,
            room_id,
            originating_execution,
        })
    }

    pub fn acting_bot_principal(&self) -> &Principal {
        &self.acting_bot_principal
    }

    pub fn acting_bot_id(&self) -> &BotId {
        &self.acting_bot_id
    }

    pub fn initiating_user(&self) -> &Principal {
        &self.initiating_user
    }

    pub fn initiating_session_id(&self) -> &str {
        &self.initiating_session_id
    }

    pub const fn initiating_role(&self) -> PrincipalRole {
        self.initiating_role
    }

    pub fn room_id(&self) -> &RoomId {
        &self.room_id
    }

    pub fn originating_execution(&self) -> &BotRunId {
        &self.originating_execution
    }
}

/// Authenticated caller presented to [`PolicyService`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallerIdentity {
    Human {
        principal: Principal,
        session_id: String,
        role: PrincipalRole,
    },
    Bot(BotActionAttribution),
}

impl CallerIdentity {
    /// Creates an authenticated human caller identity.
    pub fn authenticated_human(
        principal: Principal,
        session_id: impl Into<String>,
        role: PrincipalRole,
    ) -> Result<Self, AttributionError> {
        if principal.kind() != PrincipalKind::Human {
            return Err(AttributionError::ExpectedHumanPrincipal);
        }
        let session_id = session_id.into();
        if session_id.trim().is_empty() {
            return Err(AttributionError::EmptySessionId);
        }
        Ok(Self::Human {
            principal,
            session_id,
            role,
        })
    }

    /// Creates an authenticated bot-action caller identity.
    pub fn bot_action(attribution: BotActionAttribution) -> Self {
        Self::Bot(attribution)
    }

    /// The authenticated human principal responsible for this call (either the
    /// caller directly or the bot's initiating human user).
    pub fn initiating_user_id(&self) -> &PrincipalId {
        match self {
            Self::Human { principal, .. } => principal.id(),
            Self::Bot(attr) => attr.initiating_user.id(),
        }
    }

    /// Returns the acting bot attribution when this is a bot action.
    pub fn bot_attribution(&self) -> Option<&BotActionAttribution> {
        match self {
            Self::Human { .. } => None,
            Self::Bot(attr) => Some(attr),
        }
    }

    /// Returns the caller's workspace role.
    pub const fn role(&self) -> PrincipalRole {
        match self {
            Self::Human { role, .. } => *role,
            Self::Bot(attr) => attr.initiating_role,
        }
    }
}

/// Caller resolution input proving that identity comes strictly from the
/// authenticated session and never from client-supplied user identifiers (R001).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerResolutionInput<'a> {
    pub authenticated_session: Option<CallerIdentity>,
    pub client_supplied_principal_ids: &'a [&'a str],
    pub surface: ProtectedSurface,
    pub operation: OperationKind,
    pub policy_revision: Revision,
    pub timestamp_epoch_ms: u64,
}

/// Resolved, server-authenticated caller produced exclusively by
/// [`PolicyService::resolve_caller`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCaller {
    identity: CallerIdentity,
}

impl ResolvedCaller {
    pub fn identity(&self) -> &CallerIdentity {
        &self.identity
    }

    pub fn initiating_user_id(&self) -> &PrincipalId {
        self.identity.initiating_user_id()
    }

    pub fn bot_attribution(&self) -> Option<&BotActionAttribution> {
        self.identity.bot_attribution()
    }

    pub const fn role(&self) -> PrincipalRole {
        self.identity.role()
    }

    pub fn is_bot_action(&self) -> bool {
        matches!(self.identity, CallerIdentity::Bot(_))
    }
}

/// Visibility policy attached to a protected object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObjectVisibility {
    /// Restricted to the owning human principal and explicitly granted bots
    /// acting on behalf of that exact owner.
    Private {
        owner: PrincipalId,
        allowed_bots: BTreeSet<BotId>,
    },
    /// Restricted to authenticated members of the specified room.
    Room { room_id: RoomId, owner: PrincipalId },
    /// Restricted to the owner, an explicit non-wildcard allowlist of human
    /// principals, and explicitly granted bots acting on behalf of an allowed
    /// principal.
    SharedGrant {
        owner: PrincipalId,
        allowed_principals: BTreeSet<PrincipalId>,
        allowed_bots: BTreeSet<BotId>,
    },
    /// Deleted, forgotten or revoked object; always fails closed.
    DeletedOrRevoked,
}

/// Protected object metadata evaluated by [`PolicyService`].
///
/// Deliberately carries only opaque identifiers and policy attributes—never
/// conversation text, holdings or previews.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectedObject {
    pub object_id: ResourceId,
    pub surface: ProtectedSurface,
    pub visibility: ObjectVisibility,
    pub required_read_role: PrincipalRole,
    pub required_write_role: PrincipalRole,
}

impl ProtectedObject {
    pub fn private(object_id: ResourceId, surface: ProtectedSurface, owner: PrincipalId) -> Self {
        Self {
            object_id,
            surface,
            visibility: ObjectVisibility::Private {
                owner,
                allowed_bots: BTreeSet::new(),
            },
            required_read_role: PrincipalRole::Reader,
            required_write_role: PrincipalRole::Owner,
        }
    }

    pub fn room_scoped(
        object_id: ResourceId,
        surface: ProtectedSurface,
        room_id: RoomId,
        owner: PrincipalId,
    ) -> Self {
        Self {
            object_id,
            surface,
            visibility: ObjectVisibility::Room { room_id, owner },
            required_read_role: PrincipalRole::Reader,
            required_write_role: PrincipalRole::Member,
        }
    }

    pub fn shared_grant(
        object_id: ResourceId,
        surface: ProtectedSurface,
        owner: PrincipalId,
        allowed_principals: BTreeSet<PrincipalId>,
    ) -> Self {
        Self {
            object_id,
            surface,
            visibility: ObjectVisibility::SharedGrant {
                owner,
                allowed_principals,
                allowed_bots: BTreeSet::new(),
            },
            required_read_role: PrincipalRole::Reader,
            required_write_role: PrincipalRole::Owner,
        }
    }

    /// Explicitly grants a named bot read access on a private or shared-grant
    /// object. Room-scoped objects govern bot access through [`RoomPolicyContext`].
    pub fn with_allowed_bot(mut self, bot_id: BotId) -> Self {
        match &mut self.visibility {
            ObjectVisibility::Private { allowed_bots, .. }
            | ObjectVisibility::SharedGrant { allowed_bots, .. } => {
                allowed_bots.insert(bot_id);
            }
            ObjectVisibility::Room { .. } | ObjectVisibility::DeletedOrRevoked => {}
        }
        self
    }
}

/// Room membership, role and bot-grant context used during object and service
/// authorization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomPolicyContext {
    room: Room,
    member_roles: BTreeMap<PrincipalId, PrincipalRole>,
    allowed_bots: BTreeSet<BotId>,
    policy_revision: Revision,
}

impl RoomPolicyContext {
    pub fn new(room: Room, policy_revision: Revision) -> Self {
        let mut member_roles = BTreeMap::new();
        for member in room.members() {
            let role = if member == room.owner() {
                PrincipalRole::Owner
            } else {
                PrincipalRole::Member
            };
            member_roles.insert(member.clone(), role);
        }
        Self {
            room,
            member_roles,
            allowed_bots: BTreeSet::new(),
            policy_revision,
        }
    }

    pub fn with_member_role(mut self, principal: PrincipalId, role: PrincipalRole) -> Self {
        if self.room.has_member(&principal) {
            self.member_roles.insert(principal, role);
        }
        self
    }

    pub fn with_allowed_bot(mut self, bot_id: BotId) -> Self {
        self.allowed_bots.insert(bot_id);
        self
    }

    pub fn room(&self) -> &Room {
        &self.room
    }

    pub fn role_for(&self, principal: &PrincipalId) -> Option<PrincipalRole> {
        if !self.room.has_member(principal) {
            return None;
        }
        self.member_roles.get(principal).copied()
    }

    pub fn allows_bot(&self, bot_id: &BotId) -> bool {
        self.allowed_bots.contains(bot_id)
    }

    pub const fn policy_revision(&self) -> Revision {
        self.policy_revision
    }
}

/// Validated service capability scope identifier (for example `portfolio.read`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ServiceScope(String);

/// Error returned when a service scope string is malformed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidServiceScope;

impl fmt::Display for InvalidServiceScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("service scopes must be 1-128 lowercase ASCII identifiers using . _ -")
    }
}

impl std::error::Error for InvalidServiceScope {}

impl ServiceScope {
    pub fn parse(value: impl AsRef<str>) -> Result<Self, InvalidServiceScope> {
        let value = value.as_ref();
        if !validate_lowercase_identifier(value) {
            return Err(InvalidServiceScope);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns true if this scope attempts trading, money movement, order
    /// placement or external account mutation (forbidden by D003/non-goals).
    pub fn is_forbidden_write_scope(&self) -> bool {
        let s = self.0.as_str();
        s.starts_with("trade.")
            || s.starts_with("order.")
            || s.starts_with("money.")
            || s.starts_with("transfer.")
            || s.ends_with(".write")
            || s.ends_with(".modify")
            || s.ends_with(".execute_order")
    }

    /// Returns true only for explicitly approved v1 read-only service
    /// capabilities (`portfolio.read`, `watchlist.read`, `market_data.read`).
    pub fn is_supported_read_only(&self) -> bool {
        SUPPORTED_READ_ONLY_SERVICE_SCOPES.contains(&self.0.as_str())
    }
}

impl fmt::Display for ServiceScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Outcome of a policy decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PolicyOutcome {
    Allow,
    Deny,
}

impl PolicyOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }
}

/// Machine-readable denial reason; never embeds restricted content, holdings
/// or identifying previews.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PolicyDenialReason {
    Unauthenticated,
    PrincipalSpoofingRejected,
    CrossPrincipalAccessDenied,
    RoomMembershipDenied,
    InsufficientRole,
    BotGrantRequired,
    BotNotAuthorizedInRoom,
    BotCrossRoomAccessDenied,
    BotMutationDenied,
    ResourceRevokedOrDeleted,
    BindingRevoked,
    HumanApprovalRequired,
    ApprovalExpired,
    PolicyRevisionMismatch,
    EmptyScopeRequest,
    ForbiddenWriteScope,
    UnsupportedServiceScope,
    ScopeIntersectionDenied,
    PaidAiDisabled,
    LocalEndpointNotAllowed,
    ExternalDestinationNotSelected,
    DisclosureAuthorizationRequired,
    DisclosureAuthorizerMismatch,
    DisclosureDestinationMismatch,
    DisclosureScopeMismatch,
}

impl PolicyDenialReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unauthenticated => "unauthenticated",
            Self::PrincipalSpoofingRejected => "principal_spoofing_rejected",
            Self::CrossPrincipalAccessDenied => "cross_principal_access_denied",
            Self::RoomMembershipDenied => "room_membership_denied",
            Self::InsufficientRole => "insufficient_role",
            Self::BotGrantRequired => "bot_grant_required",
            Self::BotNotAuthorizedInRoom => "bot_not_authorized_in_room",
            Self::BotCrossRoomAccessDenied => "bot_cross_room_access_denied",
            Self::BotMutationDenied => "bot_mutation_denied",
            Self::ResourceRevokedOrDeleted => "resource_revoked_or_deleted",
            Self::BindingRevoked => "binding_revoked",
            Self::HumanApprovalRequired => "human_approval_required",
            Self::ApprovalExpired => "approval_expired",
            Self::PolicyRevisionMismatch => "policy_revision_mismatch",
            Self::EmptyScopeRequest => "empty_scope_request",
            Self::ForbiddenWriteScope => "forbidden_write_scope",
            Self::UnsupportedServiceScope => "unsupported_service_scope",
            Self::ScopeIntersectionDenied => "scope_intersection_denied",
            Self::PaidAiDisabled => "paid_ai_disabled",
            Self::LocalEndpointNotAllowed => "local_endpoint_not_allowed",
            Self::ExternalDestinationNotSelected => "external_destination_not_selected",
            Self::DisclosureAuthorizationRequired => "disclosure_authorization_required",
            Self::DisclosureAuthorizerMismatch => "disclosure_authorizer_mismatch",
            Self::DisclosureDestinationMismatch => "disclosure_destination_mismatch",
            Self::DisclosureScopeMismatch => "disclosure_scope_mismatch",
        }
    }
}

impl fmt::Display for PolicyDenialReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Redacted local audit record emitted for every [`PolicyService`] decision.
///
/// Contains only validated identifiers, enum codes, policy revisions and
/// timestamps—never conversation text, holdings, previews or credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyAuditRecord {
    pub outcome: PolicyOutcome,
    pub reason: Option<PolicyDenialReason>,
    pub mode: PolicyMode,
    pub surface: ProtectedSurface,
    pub operation: OperationKind,
    pub principal_id: Option<PrincipalId>,
    pub acting_bot_id: Option<BotId>,
    pub room_id: Option<RoomId>,
    pub originating_execution: Option<BotRunId>,
    pub object_id: Option<ResourceId>,
    pub destination_kind: Option<&'static str>,
    pub policy_revision: Revision,
    pub timestamp_epoch_ms: u64,
}

impl PolicyAuditRecord {
    /// Canonical redacted JSON serializer shared across domain and API layers.
    pub fn to_redacted_json(&self) -> String {
        let mut out = String::with_capacity(256);
        out.push('{');
        push_json_str_field(&mut out, "outcome", self.outcome.as_str(), false);
        push_json_opt_str_field(
            &mut out,
            "reason",
            self.reason.map(PolicyDenialReason::as_str),
        );
        push_json_str_field(&mut out, "mode", self.mode.as_str(), true);
        push_json_str_field(&mut out, "surface", self.surface.as_str(), true);
        push_json_str_field(&mut out, "operation", self.operation.as_str(), true);
        push_json_opt_str_field(
            &mut out,
            "principal_id",
            self.principal_id.as_ref().map(PrincipalId::as_str),
        );
        push_json_opt_str_field(
            &mut out,
            "acting_bot_id",
            self.acting_bot_id.as_ref().map(BotId::as_str),
        );
        push_json_opt_str_field(
            &mut out,
            "room_id",
            self.room_id.as_ref().map(RoomId::as_str),
        );
        push_json_opt_str_field(
            &mut out,
            "originating_execution",
            self.originating_execution.as_ref().map(BotRunId::as_str),
        );
        push_json_opt_str_field(
            &mut out,
            "object_id",
            self.object_id.as_ref().map(ResourceId::as_str),
        );
        push_json_opt_str_field(&mut out, "destination_kind", self.destination_kind);
        out.push_str(",\"policy_revision\":");
        out.push_str(&self.policy_revision.get().to_string());
        out.push_str(",\"timestamp_epoch_ms\":");
        out.push_str(&self.timestamp_epoch_ms.to_string());
        out.push('}');
        out
    }

    /// Returns true if every optional identifier field is free of credential markers.
    pub fn is_free_of_sensitive_markers(&self) -> bool {
        let fields = [
            self.principal_id.as_ref().map(PrincipalId::as_str),
            self.acting_bot_id.as_ref().map(BotId::as_str),
            self.room_id.as_ref().map(RoomId::as_str),
            self.originating_execution.as_ref().map(BotRunId::as_str),
            self.object_id.as_ref().map(ResourceId::as_str),
        ];
        fields
            .into_iter()
            .flatten()
            .all(|value| !contains_sensitive_marker(value))
    }
}

/// Denial returned by [`PolicyService`]; carries only a safe reason and
/// redacted audit record, never restricted content or identifying previews.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyDenial {
    pub reason: PolicyDenialReason,
    pub audit: Box<PolicyAuditRecord>,
}

impl PolicyDenial {
    pub fn new(reason: PolicyDenialReason, audit: PolicyAuditRecord) -> Self {
        Self {
            reason,
            audit: Box::new(audit),
        }
    }
}

impl fmt::Display for PolicyDenial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "policy denied {} on {}: {}",
            self.audit.operation.as_str(),
            self.audit.surface.as_str(),
            self.reason.as_str()
        )
    }
}

impl std::error::Error for PolicyDenial {}

/// Evaluation context shared across object authorization and batch filtering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PolicyEvalContext<'a> {
    pub room_context: Option<&'a RoomPolicyContext>,
    pub operation: OperationKind,
    pub policy_revision: Revision,
    pub timestamp_epoch_ms: u64,
}

/// Request for intersectional service authorization:
/// `initiating user ∩ room policy ∩ bot grants ∩ binding scopes ∩ approval`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceAuthorizationRequest {
    pub caller: ResolvedCaller,
    pub binding_owner: PrincipalId,
    pub binding_revoked: bool,
    pub initiating_user_scopes: BTreeSet<ServiceScope>,
    pub room_policy_scopes: BTreeSet<ServiceScope>,
    pub bot_grant_scopes: BTreeSet<ServiceScope>,
    pub binding_scopes: BTreeSet<ServiceScope>,
    pub approval_scopes: BTreeSet<ServiceScope>,
    pub requested_scopes: BTreeSet<ServiceScope>,
    pub approval_granted_by_human: bool,
    pub approval_expired: bool,
    pub policy_revision_matches: bool,
    pub room_id: Option<RoomId>,
    pub object_id: Option<ResourceId>,
    pub policy_revision: Revision,
    pub timestamp_epoch_ms: u64,
}

/// Authorized service execution grant carrying strictly narrowed effective scopes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceAuthorizationGrant {
    pub effective_scopes: BTreeSet<ServiceScope>,
    pub granted_scopes: BTreeSet<ServiceScope>,
    pub audit: PolicyAuditRecord,
}

/// Request to evaluate whether a processing destination is permitted (R019, D007).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DestinationCheckRequest {
    pub caller: ResolvedCaller,
    pub destination: ProcessingDestination,
    pub policy: ProcessingPolicy,
    pub requested_data_scope: String,
    pub disclosure_authorization: Option<DisclosureAuthorization>,
    pub active_policy_revision: Revision,
    pub room_id: Option<RoomId>,
    pub object_id: Option<ResourceId>,
    pub timestamp_epoch_ms: u64,
}

/// Approved destination decision with redacted audit record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DestinationGrant {
    pub destination: ProcessingDestination,
    pub audit: PolicyAuditRecord,
}

/// Centralized pure-domain Policy Service enforcing R001, R002, R019 and R020.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PolicyService {
    mode: PolicyMode,
}

impl PolicyService {
    /// Creates a policy service for the given operating mode.
    /// Both modes execute identical fail-closed authorization logic.
    pub const fn new(mode: PolicyMode) -> Self {
        Self { mode }
    }

    pub const fn mode(&self) -> PolicyMode {
        self.mode
    }

    /// Resolves an authenticated caller (R001).
    ///
    /// Client-supplied principal identifiers never establish identity. Every
    /// supplied assertion is verified for consistency with the authenticated
    /// session; any mismatch fails closed.
    pub fn resolve_caller(
        &self,
        input: CallerResolutionInput<'_>,
    ) -> Result<(ResolvedCaller, PolicyAuditRecord), PolicyDenial> {
        let Some(identity) = input.authenticated_session else {
            let audit = PolicyAuditRecord {
                outcome: PolicyOutcome::Deny,
                reason: Some(PolicyDenialReason::Unauthenticated),
                mode: self.mode,
                surface: input.surface,
                operation: input.operation,
                principal_id: None,
                acting_bot_id: None,
                room_id: None,
                originating_execution: None,
                object_id: None,
                destination_kind: None,
                policy_revision: input.policy_revision,
                timestamp_epoch_ms: input.timestamp_epoch_ms,
            };
            return Err(PolicyDenial::new(
                PolicyDenialReason::Unauthenticated,
                audit,
            ));
        };

        let authenticated_user_id = identity.initiating_user_id().clone();
        let (acting_bot_id, room_id, originating_execution) = match &identity {
            CallerIdentity::Human { .. } => (None, None, None),
            CallerIdentity::Bot(attr) => (
                Some(attr.acting_bot_id.clone()),
                Some(attr.room_id.clone()),
                Some(attr.originating_execution.clone()),
            ),
        };

        for supplied in input.client_supplied_principal_ids {
            if supplied.trim() != authenticated_user_id.as_str() {
                let audit = PolicyAuditRecord {
                    outcome: PolicyOutcome::Deny,
                    reason: Some(PolicyDenialReason::PrincipalSpoofingRejected),
                    mode: self.mode,
                    surface: input.surface,
                    operation: input.operation,
                    principal_id: Some(authenticated_user_id),
                    acting_bot_id,
                    room_id,
                    originating_execution,
                    object_id: None,
                    destination_kind: None,
                    policy_revision: input.policy_revision,
                    timestamp_epoch_ms: input.timestamp_epoch_ms,
                };
                return Err(PolicyDenial::new(
                    PolicyDenialReason::PrincipalSpoofingRejected,
                    audit,
                ));
            }
        }

        let audit = PolicyAuditRecord {
            outcome: PolicyOutcome::Allow,
            reason: None,
            mode: self.mode,
            surface: input.surface,
            operation: input.operation,
            principal_id: Some(authenticated_user_id),
            acting_bot_id,
            room_id,
            originating_execution,
            object_id: None,
            destination_kind: None,
            policy_revision: input.policy_revision,
            timestamp_epoch_ms: input.timestamp_epoch_ms,
        };
        Ok((ResolvedCaller { identity }, audit))
    }

    /// Authorizes access to a protected object across any [`ProtectedSurface`] (R002).
    ///
    /// Unauthorized calls fail closed with a redacted [`PolicyDenial`] containing
    /// no restricted content or identifying previews.
    pub fn authorize_object_access(
        &self,
        caller: &ResolvedCaller,
        object: &ProtectedObject,
        room_context: Option<&RoomPolicyContext>,
        operation: OperationKind,
        policy_revision: Revision,
        timestamp_epoch_ms: u64,
    ) -> Result<PolicyAuditRecord, PolicyDenial> {
        let user_id = caller.initiating_user_id();
        let bot_attr = caller.bot_attribution();
        let audit_room_id = bot_attr
            .map(|attr| attr.room_id.clone())
            .or_else(|| room_context.map(|ctx| ctx.room.id().clone()));

        let make_audit =
            |outcome: PolicyOutcome, reason: Option<PolicyDenialReason>| PolicyAuditRecord {
                outcome,
                reason,
                mode: self.mode,
                surface: object.surface,
                operation,
                principal_id: Some(user_id.clone()),
                acting_bot_id: bot_attr.map(|attr| attr.acting_bot_id.clone()),
                room_id: audit_room_id.clone(),
                originating_execution: bot_attr.map(|attr| attr.originating_execution.clone()),
                object_id: Some(object.object_id.clone()),
                destination_kind: None,
                policy_revision,
                timestamp_epoch_ms,
            };

        let deny = |reason: PolicyDenialReason| {
            Err(PolicyDenial::new(
                reason,
                make_audit(PolicyOutcome::Deny, Some(reason)),
            ))
        };

        let is_mutating = matches!(
            operation,
            OperationKind::Write | OperationKind::Delete | OperationKind::Publish
        );
        let required_role = if is_mutating {
            object.required_write_role
        } else {
            object.required_read_role
        };

        match &object.visibility {
            ObjectVisibility::DeletedOrRevoked => {
                return deny(PolicyDenialReason::ResourceRevokedOrDeleted);
            }
            ObjectVisibility::Private {
                owner,
                allowed_bots,
            } => {
                if owner != user_id {
                    return deny(PolicyDenialReason::CrossPrincipalAccessDenied);
                }
                if let Some(attr) = bot_attr {
                    if !allowed_bots.contains(&attr.acting_bot_id) {
                        return deny(PolicyDenialReason::BotGrantRequired);
                    }
                    if is_mutating {
                        return deny(PolicyDenialReason::BotMutationDenied);
                    }
                }
                if !caller.role().satisfies(required_role) {
                    return deny(PolicyDenialReason::InsufficientRole);
                }
            }
            ObjectVisibility::SharedGrant {
                owner,
                allowed_principals,
                allowed_bots,
            } => {
                let is_owner = owner == user_id;
                let is_grantee = allowed_principals.contains(user_id);
                if !is_owner && !is_grantee {
                    return deny(PolicyDenialReason::CrossPrincipalAccessDenied);
                }
                if let Some(attr) = bot_attr {
                    if !allowed_bots.contains(&attr.acting_bot_id) {
                        return deny(PolicyDenialReason::BotGrantRequired);
                    }
                    if is_mutating {
                        return deny(PolicyDenialReason::BotMutationDenied);
                    }
                }
                if is_mutating && !is_owner {
                    return deny(PolicyDenialReason::InsufficientRole);
                }
                if !caller.role().satisfies(required_role) {
                    return deny(PolicyDenialReason::InsufficientRole);
                }
            }
            ObjectVisibility::Room { room_id, .. } => {
                let Some(ctx) = room_context else {
                    return deny(PolicyDenialReason::RoomMembershipDenied);
                };
                if ctx.room.id() != room_id {
                    return deny(PolicyDenialReason::RoomMembershipDenied);
                }
                if ctx.policy_revision() != policy_revision {
                    return deny(PolicyDenialReason::PolicyRevisionMismatch);
                }
                let Some(effective_role) = ctx.role_for(user_id) else {
                    return deny(PolicyDenialReason::RoomMembershipDenied);
                };
                if let Some(attr) = bot_attr {
                    if &attr.room_id != room_id {
                        return deny(PolicyDenialReason::BotCrossRoomAccessDenied);
                    }
                    if !ctx.allows_bot(&attr.acting_bot_id) {
                        return deny(PolicyDenialReason::BotNotAuthorizedInRoom);
                    }
                    if matches!(operation, OperationKind::Delete) {
                        return deny(PolicyDenialReason::BotMutationDenied);
                    }
                }
                if !effective_role.satisfies(required_role) {
                    return deny(PolicyDenialReason::InsufficientRole);
                }
            }
        }

        Ok(make_audit(PolicyOutcome::Allow, None))
    }

    /// Filters a collection of items, keeping only those the caller is
    /// authorized to access. Unauthorized items are omitted entirely so they
    /// never leak restricted content, identifying previews or ranking signals.
    pub fn filter_authorized<T, F>(
        &self,
        caller: &ResolvedCaller,
        items: Vec<T>,
        ctx: PolicyEvalContext<'_>,
        mut describe: F,
    ) -> Vec<T>
    where
        F: FnMut(&T) -> ProtectedObject,
    {
        items
            .into_iter()
            .filter(|item| {
                let object = describe(item);
                self.authorize_object_access(
                    caller,
                    &object,
                    ctx.room_context,
                    ctx.operation,
                    ctx.policy_revision,
                    ctx.timestamp_epoch_ms,
                )
                .is_ok()
            })
            .collect()
    }

    /// Evaluates intersectional service authorization strictly as:
    /// `initiating user ∩ room policy ∩ bot grants ∩ binding scopes ∩ approval`.
    ///
    /// Delegation never expands authority beyond any single factor, only
    /// approved v1 read-only capabilities are eligible, and model output / bot
    /// self-approval is rejected (`approval_granted_by_human` must be true).
    pub fn evaluate_service_authorization(
        &self,
        req: &ServiceAuthorizationRequest,
    ) -> Result<ServiceAuthorizationGrant, PolicyDenial> {
        let user_id = req.caller.initiating_user_id();
        let bot_attr = req.caller.bot_attribution();
        let resolved_room = resolve_execution_room(bot_attr, req.room_id.as_ref());
        let audit_room_id = match &resolved_room {
            Ok(room) => room.clone(),
            Err(_) => bot_attr.map(|attr| attr.room_id.clone()),
        };

        let make_audit =
            |outcome: PolicyOutcome, reason: Option<PolicyDenialReason>| PolicyAuditRecord {
                outcome,
                reason,
                mode: self.mode,
                surface: ProtectedSurface::ToolResult,
                operation: OperationKind::ExecuteService,
                principal_id: Some(user_id.clone()),
                acting_bot_id: bot_attr.map(|attr| attr.acting_bot_id.clone()),
                room_id: audit_room_id.clone(),
                originating_execution: bot_attr.map(|attr| attr.originating_execution.clone()),
                object_id: req.object_id.clone(),
                destination_kind: None,
                policy_revision: req.policy_revision,
                timestamp_epoch_ms: req.timestamp_epoch_ms,
            };

        let deny = |reason: PolicyDenialReason| {
            Err(PolicyDenial::new(
                reason,
                make_audit(PolicyOutcome::Deny, Some(reason)),
            ))
        };

        if let Err(reason) = resolved_room {
            return deny(reason);
        }
        if req.binding_revoked {
            return deny(PolicyDenialReason::BindingRevoked);
        }
        if &req.binding_owner != user_id {
            return deny(PolicyDenialReason::CrossPrincipalAccessDenied);
        }
        if !req.approval_granted_by_human {
            return deny(PolicyDenialReason::HumanApprovalRequired);
        }
        if req.approval_expired {
            return deny(PolicyDenialReason::ApprovalExpired);
        }
        if !req.policy_revision_matches {
            return deny(PolicyDenialReason::PolicyRevisionMismatch);
        }
        if req.requested_scopes.is_empty() {
            return deny(PolicyDenialReason::EmptyScopeRequest);
        }
        if req
            .requested_scopes
            .iter()
            .any(ServiceScope::is_forbidden_write_scope)
        {
            return deny(PolicyDenialReason::ForbiddenWriteScope);
        }
        if req
            .requested_scopes
            .iter()
            .any(|scope| !scope.is_supported_read_only())
        {
            return deny(PolicyDenialReason::UnsupportedServiceScope);
        }

        let effective_scopes: BTreeSet<ServiceScope> = req
            .initiating_user_scopes
            .iter()
            .filter(|scope| {
                scope.is_supported_read_only()
                    && req.room_policy_scopes.contains(*scope)
                    && req.bot_grant_scopes.contains(*scope)
                    && req.binding_scopes.contains(*scope)
                    && req.approval_scopes.contains(*scope)
            })
            .cloned()
            .collect();

        if !req.requested_scopes.is_subset(&effective_scopes) {
            return deny(PolicyDenialReason::ScopeIntersectionDenied);
        }

        Ok(ServiceAuthorizationGrant {
            effective_scopes,
            granted_scopes: req.requested_scopes.clone(),
            audit: make_audit(PolicyOutcome::Allow, None),
        })
    }

    /// Evaluates whether a processing destination is permitted (R019, D007) by
    /// delegating destination policy checks to [`ProcessingPolicy::authorize_destination`]
    /// and additionally verifying execution-room consistency and caller-authorizer
    /// alignment.
    pub fn evaluate_destination(
        &self,
        req: &DestinationCheckRequest,
    ) -> Result<DestinationGrant, PolicyDenial> {
        let user_id = req.caller.initiating_user_id();
        let bot_attr = req.caller.bot_attribution();
        let resolved_room = resolve_execution_room(bot_attr, req.room_id.as_ref());
        let audit_room_id = match &resolved_room {
            Ok(room) => room.clone(),
            Err(_) => bot_attr.map(|attr| attr.room_id.clone()),
        };

        let destination_kind = match &req.destination {
            ProcessingDestination::Local { .. } => "local",
            ProcessingDestination::External { .. } => "external",
            ProcessingDestination::PaidApi { .. } => "paid_api",
        };

        let make_audit =
            |outcome: PolicyOutcome, reason: Option<PolicyDenialReason>| PolicyAuditRecord {
                outcome,
                reason,
                mode: self.mode,
                surface: ProtectedSurface::Rest,
                operation: OperationKind::ProcessDestination,
                principal_id: Some(user_id.clone()),
                acting_bot_id: bot_attr.map(|attr| attr.acting_bot_id.clone()),
                room_id: audit_room_id.clone(),
                originating_execution: bot_attr.map(|attr| attr.originating_execution.clone()),
                object_id: req.object_id.clone(),
                destination_kind: Some(destination_kind),
                policy_revision: req.active_policy_revision,
                timestamp_epoch_ms: req.timestamp_epoch_ms,
            };

        let deny = |reason: PolicyDenialReason| {
            Err(PolicyDenial::new(
                reason,
                make_audit(PolicyOutcome::Deny, Some(reason)),
            ))
        };

        if let Err(reason) = resolved_room {
            return deny(reason);
        }

        let destination = match req.policy.authorize_destination(
            Some(&req.destination),
            req.disclosure_authorization.as_ref(),
            Some(req.requested_data_scope.as_str()),
            req.active_policy_revision,
        ) {
            Ok(destination) => destination,
            Err(error) => return deny(map_processing_policy_error(error)),
        };

        if matches!(destination, ProcessingDestination::External { .. }) {
            let Some(auth) = req.disclosure_authorization.as_ref() else {
                return deny(PolicyDenialReason::DisclosureAuthorizationRequired);
            };
            if auth.authorizer() != user_id {
                return deny(PolicyDenialReason::DisclosureAuthorizerMismatch);
            }
        }

        Ok(DestinationGrant {
            destination,
            audit: make_audit(PolicyOutcome::Allow, None),
        })
    }

    /// Convenience helper delegating to [`ProcessingDestination::local_default`].
    pub fn default_local_destination() -> ProcessingDestination {
        ProcessingDestination::local_default()
    }
}

fn resolve_execution_room(
    bot_attr: Option<&BotActionAttribution>,
    requested_room_id: Option<&RoomId>,
) -> Result<Option<RoomId>, PolicyDenialReason> {
    match (bot_attr, requested_room_id) {
        (Some(attr), Some(req_room)) if req_room != &attr.room_id => {
            Err(PolicyDenialReason::BotCrossRoomAccessDenied)
        }
        (Some(attr), _) => Ok(Some(attr.room_id.clone())),
        (None, requested) => Ok(requested.cloned()),
    }
}

fn map_processing_policy_error(error: ProcessingPolicyError) -> PolicyDenialReason {
    match error {
        ProcessingPolicyError::PaidApiDisabledInV1 { .. } => PolicyDenialReason::PaidAiDisabled,
        ProcessingPolicyError::InvalidLocalEndpointIdentifier { .. }
        | ProcessingPolicyError::LocalEndpointNotAllowed { .. } => {
            PolicyDenialReason::LocalEndpointNotAllowed
        }
        ProcessingPolicyError::EmptyDestinationIdentifier
        | ProcessingPolicyError::ExternalProcessingNotAuthorized { .. }
        | ProcessingPolicyError::ExternalDestinationNotSelected { .. } => {
            PolicyDenialReason::ExternalDestinationNotSelected
        }
        ProcessingPolicyError::DisclosureAuthorizationRequired { .. }
        | ProcessingPolicyError::BotDisclosureAuthorizationForbidden { .. } => {
            PolicyDenialReason::DisclosureAuthorizationRequired
        }
        ProcessingPolicyError::DisclosureDestinationMismatch { .. } => {
            PolicyDenialReason::DisclosureDestinationMismatch
        }
        ProcessingPolicyError::EmptyDisclosureScope
        | ProcessingPolicyError::DisclosureScopeMismatch { .. } => {
            PolicyDenialReason::DisclosureScopeMismatch
        }
        ProcessingPolicyError::PolicyRevisionMismatch { .. } => {
            PolicyDenialReason::PolicyRevisionMismatch
        }
        ProcessingPolicyError::InvalidSpendingCap => PolicyDenialReason::PaidAiDisabled,
    }
}

/// Returns true if `text` contains any forbidden credential/secret marker
/// (case-insensitive, with token-boundary checks for prefixed tokens like `sk-`
/// so ordinary hyphenated identifiers such as `rm_desk-alpha` or `mask-image`
/// do not trigger false positives).
pub fn contains_sensitive_marker(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if SENSITIVE_KEYWORD_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
    {
        return true;
    }
    SENSITIVE_TOKEN_PREFIXES
        .iter()
        .any(|&(prefix, min_payload_len)| {
            contains_prefixed_credential_token(&lower, prefix, min_payload_len)
        })
}

/// Returns true when `lower` contains `prefix` at a non-alphanumeric left
/// boundary followed by at least `min_payload_len` token characters.
pub fn contains_prefixed_credential_token(
    lower: &str,
    prefix: &str,
    min_payload_len: usize,
) -> bool {
    let bytes = lower.as_bytes();
    let mut offset = 0;
    while let Some(pos) = lower[offset..].find(prefix) {
        let start = offset + pos;
        let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let payload_start = start + prefix.len();
        let payload_len = bytes[payload_start..]
            .iter()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            .count();
        if left_ok && payload_len >= min_payload_len {
            return true;
        }
        offset = start + prefix.len();
    }
    false
}

/// Redacts diagnostic text so credential markers and attached values never leak.
pub fn redact_diagnostic_text(input: &str) -> String {
    if contains_sensitive_marker(input) {
        "[redacted]".to_owned()
    } else {
        input.to_owned()
    }
}

fn push_json_str_field(out: &mut String, key: &str, value: &str, leading_comma: bool) {
    if leading_comma {
        out.push(',');
    }
    out.push('"');
    out.push_str(key);
    out.push_str("\":\"");
    push_json_escaped(out, value);
    out.push('"');
}

fn push_json_opt_str_field(out: &mut String, key: &str, value: Option<&str>) {
    out.push(',');
    out.push('"');
    out.push_str(key);
    out.push_str("\":");
    match value {
        Some(value) => {
            out.push('"');
            push_json_escaped(out, value);
            out.push('"');
        }
        None => out.push_str("null"),
    }
}

fn push_json_escaped(out: &mut String, value: &str) {
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
}
