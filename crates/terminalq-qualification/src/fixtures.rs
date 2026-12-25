//! Reusable synthetic principals, deterministic clocks, scripted tool brokerage
//! and canonical JSON helpers for TerminalQ qualification suites.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use terminalq_api::auth::{LOCAL_OWNER_DISPLAY_NAME, LOCAL_OWNER_PRINCIPAL_ID, SessionPrincipal};
use terminalq_api::sse::UtcClock;
use terminalq_domain::authorization::{AccessAction, authorize_resource_in_room, authorize_room};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::room::{Resource, ResourceId, ResourceScope, Room, RoomId};
use terminalq_runtime::adapters::ScriptedAdapter;
use terminalq_runtime::clock::ScriptedClock;
use terminalq_runtime::fixture::night_wire_scenario;
use terminalq_runtime::ids::ScriptedIdentifiers;
use terminalq_runtime::submission::NIGHT_WIRE_STARTER_PROMPT;
use terminalq_runtime::synthetic::{ScriptedScheduler, SyntheticError, SyntheticPlan};
use terminalq_store::startup::{SEED_CREATED_AT, SEED_ROOM_ID};

/// Default loopback `Host` header used by in-process qualification requests.
pub const SYNTHETIC_HOST: &str = "127.0.0.1:7313";
/// Default loopback `Origin` header used by in-process qualification requests.
pub const SYNTHETIC_ORIGIN: &str = "http://127.0.0.1:7313";
/// Deterministic 64-hex synthetic bootstrap handoff value (never a real credential).
pub const SYNTHETIC_BOOTSTRAP_VALUE: &str =
    "1111111111111111111111111111111111111111111111111111111111111111";
/// Deterministic creation timestamp shared across synthetic qualification seeds.
pub const SYNTHETIC_CREATED_AT: &str = SEED_CREATED_AT;
/// Default deterministic UTC timestamp emitted by [`FixedUtcClock`].
pub const DEFAULT_HEARTBEAT_TIMESTAMP: &str = "2026-01-15T14:30:00Z";
/// Primary Night Wire room seeded by production synthetic startup.
pub const NIGHT_WIRE_ROOM_ID: &str = SEED_ROOM_ID;
/// Dedicated room seeded in the same isolated store for injected `SyntheticRuntime` runs.
pub const SCRIPTED_ROOM_ID: &str = "room_synthetic_scripted";
/// Secondary room seeded for cross-room authorization and preference-switch checks.
pub const SECONDARY_ROOM_ID: &str = "room_qualification_secondary";
/// Default deterministic idempotency key for Night Wire REST submission qualification.
pub const DEFAULT_SUBMISSION_IDEMPOTENCY_KEY: &str = "qual-night-wire:0001";

const FORBIDDEN_CREDENTIAL_KEYS: &[&str] = &[
    "apikey",
    "accesstoken",
    "authorization",
    "password",
    "secret",
    "clientsecret",
    "bearertoken",
];

/// Primary synthetic human owner matching production synthetic bootstrap.
pub const OWNER_PRINCIPAL: SyntheticPrincipal = SyntheticPrincipal {
    principal_id: LOCAL_OWNER_PRINCIPAL_ID,
    kind: "human",
    display_name: LOCAL_OWNER_DISPLAY_NAME,
    role: "owner",
    owner_principal_id: None,
};

/// Secondary synthetic human participant invited to synthetic qualification rooms.
pub const COLLABORATOR_PRINCIPAL: SyntheticPrincipal = SyntheticPrincipal {
    principal_id: "prn_collaborator_human",
    kind: "human",
    display_name: "Synthetic Analyst",
    role: "member",
    owner_principal_id: None,
};

/// Authenticated synthetic human principal who is NOT a member of owner rooms.
pub const OUTSIDER_PRINCIPAL: SyntheticPrincipal = SyntheticPrincipal {
    principal_id: "prn_outsider_human",
    kind: "human",
    display_name: "Synthetic Outsider",
    role: "member",
    owner_principal_id: None,
};

/// Synthetic Wire specialist bot principal owned by the demo owner.
pub const WIRE_BOT_PRINCIPAL: SyntheticPrincipal = SyntheticPrincipal {
    principal_id: "prn_wire_bot",
    kind: "bot",
    display_name: "Desk Wire",
    role: "bot",
    owner_principal_id: Some(LOCAL_OWNER_PRINCIPAL_ID),
};

/// Synthetic Risk specialist bot principal owned by the demo owner.
pub const RISK_BOT_PRINCIPAL: SyntheticPrincipal = SyntheticPrincipal {
    principal_id: "prn_risk_bot",
    kind: "bot",
    display_name: "Risk Desk",
    role: "bot",
    owner_principal_id: Some(LOCAL_OWNER_PRINCIPAL_ID),
};

/// Synthetic principal definition shared across domain, store and HTTP auth layers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyntheticPrincipal {
    pub principal_id: &'static str,
    pub kind: &'static str,
    pub display_name: &'static str,
    pub role: &'static str,
    pub owner_principal_id: Option<&'static str>,
}

impl SyntheticPrincipal {
    /// Converts this synthetic principal into the production API `SessionPrincipal`.
    pub const fn session_principal(self) -> SessionPrincipal {
        SessionPrincipal {
            principal_id: self.principal_id,
            kind: self.kind,
            display_name: self.display_name,
            role: self.role,
            owner_principal_id: self.owner_principal_id,
        }
    }

    /// Parses the stable domain [`PrincipalId`].
    pub fn principal_id(self) -> Result<PrincipalId, FixtureError> {
        PrincipalId::parse(self.principal_id)
            .map_err(|error| FixtureError::InvalidFixture(error.to_string()))
    }

    /// Constructs the validated domain [`Principal`] used by authorization checks.
    pub fn domain_principal(self) -> Result<Principal, FixtureError> {
        let id = self.principal_id()?;
        let kind = match self.kind {
            "human" => PrincipalKind::Human,
            "bot" => PrincipalKind::Bot,
            other => {
                return Err(FixtureError::InvalidFixture(format!(
                    "unsupported synthetic principal kind {other:?}"
                )));
            }
        };
        Principal::new(id, kind, self.display_name)
            .map_err(|error| FixtureError::InvalidFixture(error.to_string()))
    }

    pub const fn is_human(self) -> bool {
        matches!(self.kind.as_bytes(), b"human")
    }

    pub const fn is_bot(self) -> bool {
        matches!(self.kind.as_bytes(), b"bot")
    }
}

/// Seed declaration for a room materialized in isolated qualification storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntheticRoomSeed {
    pub room_id: String,
    pub title: String,
    pub owner_principal_id: String,
    pub member_principal_ids: Vec<String>,
    pub created_at: String,
}

impl SyntheticRoomSeed {
    pub fn new(
        room_id: impl Into<String>,
        title: impl Into<String>,
        owner_principal_id: impl Into<String>,
        member_principal_ids: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            room_id: room_id.into(),
            title: title.into(),
            owner_principal_id: owner_principal_id.into(),
            member_principal_ids: member_principal_ids.into_iter().map(Into::into).collect(),
            created_at: SYNTHETIC_CREATED_AT.to_owned(),
        }
    }
}

/// Deterministic UTC clock injected into production `SseService::with_timing`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FixedUtcClock {
    now: DateTime<Utc>,
}

impl FixedUtcClock {
    pub const fn new(now: DateTime<Utc>) -> Self {
        Self { now }
    }

    pub fn parse_rfc3339(value: &str) -> Result<Self, FixtureError> {
        let parsed = validate_canonical_utc_timestamp(value)?;
        Ok(Self { now: parsed })
    }

    pub const fn timestamp(self) -> DateTime<Utc> {
        self.now
    }
}

impl UtcClock for FixedUtcClock {
    fn now(&self) -> DateTime<Utc> {
        self.now
    }
}

/// Failure constructing or validating a synthetic fixture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FixtureError {
    InvalidFixture(String),
    ForbiddenContent(String),
}

impl fmt::Display for FixtureError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFixture(message) => {
                write!(formatter, "invalid synthetic fixture: {message}")
            }
            Self::ForbiddenContent(message) => {
                write!(
                    formatter,
                    "synthetic fixture rejected forbidden content: {message}"
                )
            }
        }
    }
}

impl std::error::Error for FixtureError {}

impl From<SyntheticError> for FixtureError {
    fn from(error: SyntheticError) -> Self {
        Self::InvalidFixture(error.to_string())
    }
}

/// Request routed through the authorized [`ScriptedToolBroker`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallRequest {
    pub tool_name: String,
    pub room_id: String,
    pub actor_principal_id: String,
    pub resource_id: String,
    pub arguments: Value,
}

/// Canonical record of one authorized, deterministically executed scripted tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolInvocationRecord {
    pub invocation_id: String,
    pub tool_name: String,
    pub room_id: String,
    pub actor_principal_id: String,
    pub resource_id: String,
    pub arguments: Value,
    pub authorized: bool,
    pub status: String,
    pub output: Value,
    pub occurred_at: String,
}

/// Explicit fail-closed errors from [`ScriptedToolBroker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolBrokerError {
    Unauthorized(String),
    MissingScriptedResponse { tool_name: String },
    ExhaustedInvocationIds,
    ExhaustedClock,
    InvalidRequest(String),
    InvalidTimestamp(String),
    ForbiddenContent(String),
}

impl fmt::Display for ToolBrokerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unauthorized(detail) => {
                write!(formatter, "tool invocation unauthorized: {detail}")
            }
            Self::MissingScriptedResponse { tool_name } => write!(
                formatter,
                "scripted tool broker has no response configured for tool {tool_name:?}"
            ),
            Self::ExhaustedInvocationIds => {
                formatter.write_str("scripted tool broker invocation identifiers are exhausted")
            }
            Self::ExhaustedClock => {
                formatter.write_str("scripted tool broker timestamps are exhausted")
            }
            Self::InvalidRequest(detail) => {
                write!(formatter, "invalid tool call request: {detail}")
            }
            Self::InvalidTimestamp(detail) => {
                write!(formatter, "invalid scripted tool timestamp: {detail}")
            }
            Self::ForbiddenContent(detail) => {
                write!(formatter, "scripted tool response rejected: {detail}")
            }
        }
    }
}

impl std::error::Error for ToolBrokerError {}

/// Deterministic, offline-only tool broker that enforces production domain
/// authorization before returning scripted responses and recording invocations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptedToolBroker {
    responses: BTreeMap<String, Value>,
    invocation_ids: VecDeque<String>,
    timestamps: VecDeque<String>,
    invocations: Vec<ToolInvocationRecord>,
}

impl ScriptedToolBroker {
    /// Builds a scripted tool broker after rejecting any credential fields or
    /// external network locators inside scripted payloads.
    pub fn new(
        responses: impl IntoIterator<Item = (impl Into<String>, Value)>,
        invocation_ids: impl IntoIterator<Item = impl Into<String>>,
        timestamps: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<Self, ToolBrokerError> {
        let mut validated_responses = BTreeMap::new();
        for (tool_name, value) in responses {
            let tool_name = tool_name.into();
            validate_offline_value(&value)
                .map_err(|error| ToolBrokerError::ForbiddenContent(error.to_string()))?;
            validated_responses.insert(tool_name, canonicalize_json(&value));
        }

        let mut validated_timestamps = VecDeque::new();
        for ts in timestamps {
            let ts = ts.into();
            validate_canonical_utc_timestamp(&ts)
                .map_err(|error| ToolBrokerError::InvalidTimestamp(error.to_string()))?;
            validated_timestamps.push_back(ts);
        }

        let mut validated_ids = VecDeque::new();
        let mut unique_ids = BTreeSet::new();
        for id in invocation_ids {
            let id = id.into();
            if id.trim().is_empty() || !unique_ids.insert(id.clone()) {
                return Err(ToolBrokerError::InvalidRequest(format!(
                    "scripted tool invocation id {id:?} must be non-empty and unique"
                )));
            }
            validated_ids.push_back(id);
        }

        Ok(Self {
            responses: validated_responses,
            invocation_ids: validated_ids,
            timestamps: validated_timestamps,
            invocations: Vec::new(),
        })
    }

    /// Replaces or inserts one offline-safe scripted tool response.
    pub fn replace_response(
        &mut self,
        tool_name: impl Into<String>,
        response: Value,
    ) -> Result<(), ToolBrokerError> {
        validate_offline_value(&response)
            .map_err(|error| ToolBrokerError::ForbiddenContent(error.to_string()))?;
        self.responses
            .insert(tool_name.into(), canonicalize_json(&response));
        Ok(())
    }

    /// Authorizes `actor` in `room` via production `terminalq-domain` rules,
    /// then resolves the scripted response without touching any external network.
    pub fn invoke(
        &mut self,
        actor: &Principal,
        room: &Room,
        request: ToolCallRequest,
    ) -> Result<ToolInvocationRecord, ToolBrokerError> {
        if request.tool_name.trim().is_empty() {
            return Err(ToolBrokerError::InvalidRequest(
                "tool name must not be empty".to_owned(),
            ));
        }
        if request.actor_principal_id != actor.id().as_str() {
            return Err(ToolBrokerError::InvalidRequest(
                "tool request actor does not match authenticated principal".to_owned(),
            ));
        }
        if request.room_id != room.id().as_str() {
            return Err(ToolBrokerError::Unauthorized(
                "tool request room does not match target room scope".to_owned(),
            ));
        }
        validate_offline_value(&request.arguments)
            .map_err(|error| ToolBrokerError::ForbiddenContent(error.to_string()))?;

        let resource_id = ResourceId::parse(&request.resource_id)
            .map_err(|error| ToolBrokerError::InvalidRequest(error.to_string()))?;
        let room_id = RoomId::parse(&request.room_id)
            .map_err(|error| ToolBrokerError::InvalidRequest(error.to_string()))?;
        let resource = Resource::new(resource_id, ResourceScope::Room { room_id });

        authorize_room(actor, room, AccessAction::Read)
            .map_err(|error| ToolBrokerError::Unauthorized(error.to_string()))?;
        authorize_resource_in_room(actor, &resource, Some(room), AccessAction::Read)
            .map_err(|error| ToolBrokerError::Unauthorized(error.to_string()))?;

        let output = self
            .responses
            .get(&request.tool_name)
            .cloned()
            .ok_or_else(|| ToolBrokerError::MissingScriptedResponse {
                tool_name: request.tool_name.clone(),
            })?;
        let invocation_id = self
            .invocation_ids
            .pop_front()
            .ok_or(ToolBrokerError::ExhaustedInvocationIds)?;
        let occurred_at = self
            .timestamps
            .pop_front()
            .ok_or(ToolBrokerError::ExhaustedClock)?;

        let record = ToolInvocationRecord {
            invocation_id,
            tool_name: request.tool_name,
            room_id: request.room_id,
            actor_principal_id: request.actor_principal_id,
            resource_id: request.resource_id,
            arguments: canonicalize_json(&request.arguments),
            authorized: true,
            status: "completed".to_owned(),
            output,
            occurred_at,
        };
        self.invocations.push(record.clone());
        Ok(record)
    }

    /// Returns all canonical tool invocations recorded so far in execution order.
    pub fn invocations(&self) -> &[ToolInvocationRecord] {
        &self.invocations
    }

    /// Verifies that every scripted invocation identifier and timestamp was consumed.
    pub fn ensure_consumed(&self) -> Result<(), ToolBrokerError> {
        if !self.invocation_ids.is_empty() {
            return Err(ToolBrokerError::InvalidRequest(format!(
                "scripted tool broker has {} unused invocation ids",
                self.invocation_ids.len()
            )));
        }
        if !self.timestamps.is_empty() {
            return Err(ToolBrokerError::InvalidRequest(format!(
                "scripted tool broker has {} unused timestamps",
                self.timestamps.len()
            )));
        }
        Ok(())
    }
}

/// Inputs for the production Night Wire REST submission path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NightWireSubmissionInput {
    pub room_id: String,
    pub prompt: String,
    pub idempotency_key: String,
    pub expected_revision: Option<u64>,
}

/// Complete deterministic qualification fixture covering principals, rooms,
/// injected runtime seams, scripted tool brokerage and REST submission inputs.
#[derive(Debug, Clone)]
pub struct QualificationFixture {
    pub principals: Vec<SyntheticPrincipal>,
    pub rooms: Vec<SyntheticRoomSeed>,
    pub synthetic_plan: SyntheticPlan,
    pub clock: ScriptedClock,
    pub identifiers: ScriptedIdentifiers,
    pub scheduler: ScriptedScheduler,
    pub adapter: ScriptedAdapter,
    pub tool_broker: ScriptedToolBroker,
    pub tool_requests: Vec<ToolCallRequest>,
    pub submission: NightWireSubmissionInput,
    /// Deterministic UTC timestamp used by
    /// `SyntheticQualificationHarness::configured_deterministic_sse_service`
    /// (standalone replay/heartbeat `SseService` with a detached `EventHub`).
    /// HTTP router SSE endpoints continue to use production `ServerServices`'s
    /// 15s wall-clock `SseService` wired to `EventDispatcher`.
    pub heartbeat_timestamp: DateTime<Utc>,
}

impl QualificationFixture {
    /// Builds the default deterministic Night Wire qualification fixture.
    ///
    /// Every call returns fresh, unconsumed clocks, identifier streams,
    /// schedulers and scripted adapters so repeated clean runs are independent.
    pub fn night_wire_default() -> Result<Self, FixtureError> {
        let mut scenario = night_wire_scenario()?;
        // Route the injected `SyntheticRuntime` plan to the dedicated scripted
        // room so `room_night_wire` remains clean for `NightWireSubmissionService`.
        scenario.plan.room_id = SCRIPTED_ROOM_ID.to_owned();

        let principals = vec![
            OWNER_PRINCIPAL,
            COLLABORATOR_PRINCIPAL,
            OUTSIDER_PRINCIPAL,
            WIRE_BOT_PRINCIPAL,
            RISK_BOT_PRINCIPAL,
        ];
        let rooms = vec![
            SyntheticRoomSeed::new(
                NIGHT_WIRE_ROOM_ID,
                "Night Wire",
                OWNER_PRINCIPAL.principal_id,
                [
                    COLLABORATOR_PRINCIPAL.principal_id,
                    WIRE_BOT_PRINCIPAL.principal_id,
                    RISK_BOT_PRINCIPAL.principal_id,
                ],
            ),
            SyntheticRoomSeed::new(
                SCRIPTED_ROOM_ID,
                "Synthetic Scripted Qualification",
                OWNER_PRINCIPAL.principal_id,
                [
                    COLLABORATOR_PRINCIPAL.principal_id,
                    WIRE_BOT_PRINCIPAL.principal_id,
                ],
            ),
            SyntheticRoomSeed::new(
                SECONDARY_ROOM_ID,
                "Qualification Secondary Room",
                OWNER_PRINCIPAL.principal_id,
                [COLLABORATOR_PRINCIPAL.principal_id],
            ),
        ];

        let tool_broker = ScriptedToolBroker::new(
            [
                (
                    "synthetic_book.read_positions",
                    json!({
                        "book_id": "book_synthetic_demo",
                        "positions": [
                            {"symbol": "ARCA", "weight_bps": 1850, "cap_bps": 2000}
                        ],
                        "synthetic": true
                    }),
                ),
                (
                    "mandate_policy.check_caps",
                    json!({
                        "mandate_id": "mandate_demo_v1",
                        "within_cap": true,
                        "headroom_bps": 150,
                        "synthetic": true
                    }),
                ),
            ],
            ["tool_inv_0001", "tool_inv_0002"],
            ["2026-01-15T14:29:15Z", "2026-01-15T14:29:25Z"],
        )
        .map_err(|error| FixtureError::InvalidFixture(error.to_string()))?;

        let tool_requests = vec![
            ToolCallRequest {
                tool_name: "synthetic_book.read_positions".to_owned(),
                room_id: NIGHT_WIRE_ROOM_ID.to_owned(),
                actor_principal_id: OWNER_PRINCIPAL.principal_id.to_owned(),
                resource_id: "res_book_snapshot_001".to_owned(),
                arguments: json!({"book_id": "book_synthetic_demo", "as_of": "2026-01-15"}),
            },
            ToolCallRequest {
                tool_name: "mandate_policy.check_caps".to_owned(),
                room_id: NIGHT_WIRE_ROOM_ID.to_owned(),
                actor_principal_id: WIRE_BOT_PRINCIPAL.principal_id.to_owned(),
                resource_id: "res_mandate_check_001".to_owned(),
                arguments: json!({"mandate_id": "mandate_demo_v1", "symbol": "ARCA"}),
            },
        ];

        let submission = NightWireSubmissionInput {
            room_id: NIGHT_WIRE_ROOM_ID.to_owned(),
            prompt: NIGHT_WIRE_STARTER_PROMPT.to_owned(),
            idempotency_key: DEFAULT_SUBMISSION_IDEMPOTENCY_KEY.to_owned(),
            expected_revision: Some(0),
        };
        let heartbeat_timestamp = FixedUtcClock::parse_rfc3339(DEFAULT_HEARTBEAT_TIMESTAMP)?.now;

        Ok(Self {
            principals,
            rooms,
            synthetic_plan: scenario.plan,
            clock: scenario.clock,
            identifiers: scenario.ids,
            scheduler: scenario.scheduler,
            adapter: scenario.adapter,
            tool_broker,
            tool_requests,
            submission,
            heartbeat_timestamp,
        })
    }

    pub fn with_plan(mut self, plan: SyntheticPlan) -> Self {
        self.synthetic_plan = plan;
        self
    }

    pub fn with_clock(mut self, clock: ScriptedClock) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_identifiers(mut self, identifiers: ScriptedIdentifiers) -> Self {
        self.identifiers = identifiers;
        self
    }

    pub fn with_scheduler(mut self, scheduler: ScriptedScheduler) -> Self {
        self.scheduler = scheduler;
        self
    }

    pub fn with_adapter(mut self, adapter: ScriptedAdapter) -> Self {
        self.adapter = adapter;
        self
    }

    pub fn with_tool_broker(mut self, tool_broker: ScriptedToolBroker) -> Self {
        self.tool_broker = tool_broker;
        self
    }

    pub fn with_tool_requests(mut self, tool_requests: Vec<ToolCallRequest>) -> Self {
        self.tool_requests = tool_requests;
        self
    }

    pub fn with_submission(mut self, submission: NightWireSubmissionInput) -> Self {
        self.submission = submission;
        self
    }

    /// Sets the deterministic UTC timestamp emitted by
    /// `SyntheticQualificationHarness::configured_deterministic_sse_service`
    /// (standalone replay/heartbeat service with a detached `EventHub`; HTTP
    /// router SSE routes remain on the production 15s wall-clock `SseService`).
    pub fn with_heartbeat_timestamp(mut self, heartbeat_timestamp: DateTime<Utc>) -> Self {
        self.heartbeat_timestamp = heartbeat_timestamp;
        self
    }

    pub fn with_extra_room(mut self, room: SyntheticRoomSeed) -> Self {
        self.rooms.push(room);
        self
    }
}

const FORBIDDEN_URL_SCHEMES: &[&str] = &["http://", "https://", "ws://", "wss://", "ftp://"];

/// Validates that a JSON value carries no credential keys or external URLs.
pub fn validate_offline_value(value: &Value) -> Result<(), FixtureError> {
    match value {
        Value::Object(object) => {
            for (key, child) in object {
                let normalized: String = key
                    .chars()
                    .filter(char::is_ascii_alphanumeric)
                    .map(|character| character.to_ascii_lowercase())
                    .collect();
                if FORBIDDEN_CREDENTIAL_KEYS.contains(&normalized.as_str()) {
                    return Err(FixtureError::ForbiddenContent(format!(
                        "fixture contains forbidden credential field {key:?}"
                    )));
                }
                validate_offline_value(child)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                validate_offline_value(item)?;
            }
        }
        Value::String(text) => {
            let lowered = text.to_ascii_lowercase();
            if FORBIDDEN_URL_SCHEMES
                .iter()
                .any(|scheme| lowered.contains(scheme))
            {
                return Err(FixtureError::ForbiddenContent(
                    "fixture contains an external network locator".to_owned(),
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

/// Validates canonical RFC 3339 UTC timestamp format (`YYYY-MM-DDTHH:MM:SS(.fff)?Z`)
/// and returns its parsed UTC [`DateTime`].
pub fn validate_canonical_utc_timestamp(value: &str) -> Result<DateTime<Utc>, FixtureError> {
    let bytes = value.as_bytes();
    let valid_shape = bytes.len() >= 20
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[13] == b':'
        && bytes[16] == b':'
        && bytes[bytes.len() - 1] == b'Z'
        && [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18]
            .iter()
            .all(|&index| bytes[index].is_ascii_digit())
        && (bytes.len() == 20
            || (bytes.len() >= 22
                && bytes[19] == b'.'
                && bytes[20..bytes.len() - 1].iter().all(u8::is_ascii_digit)));
    if !valid_shape {
        return Err(FixtureError::InvalidFixture(
            "timestamps must be canonical RFC 3339 UTC values ending in Z".to_owned(),
        ));
    }
    let parsed = DateTime::parse_from_rfc3339(value).map_err(|_| {
        FixtureError::InvalidFixture(
            "timestamps must be canonical RFC 3339 UTC values ending in Z".to_owned(),
        )
    })?;
    Ok(parsed.with_timezone(&Utc))
}

/// Rebuilds a JSON value with recursively lexicographically sorted object keys
/// so serialized canonical outcomes are invariant to map insertion order.
pub fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut entries: Vec<(&String, &Value)> = object.iter().collect();
            entries.sort_by_key(|(left, _)| *left);
            let mut sorted = Map::with_capacity(entries.len());
            for (key, child) in entries {
                sorted.insert(key.clone(), canonicalize_json(child));
            }
            Value::Object(sorted)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

/// Encodes any serializable value into canonical key-sorted JSON bytes.
pub fn canonical_json_bytes(value: &impl Serialize) -> Result<Vec<u8>, serde_json::Error> {
    let raw = serde_json::to_value(value)?;
    serde_json::to_vec(&canonicalize_json(&raw))
}

/// Computes the lowercase hex SHA-256 digest of a value's canonical JSON bytes.
pub fn canonical_sha256(value: &impl Serialize) -> Result<String, serde_json::Error> {
    let bytes = canonical_json_bytes(value)?;
    let digest = Sha256::digest(&bytes);
    Ok(format!("{digest:x}"))
}
