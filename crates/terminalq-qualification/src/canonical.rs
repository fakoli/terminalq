//! Canonical durable outcome representation and fail-closed structural diffing
//! for TerminalQ qualification scenarios.
//!
//! Scenarios compare canonical API snapshots, durable events and recorded
//! adapter invocations — preserving identifiers, timestamps, ordering and
//! causation — rather than raw SQLite file bytes.

use crate::fixtures::{
    ToolInvocationRecord, canonical_json_bytes, canonical_sha256, canonicalize_json,
    validate_canonical_utc_timestamp,
};
use crate::harness::ParsedSseFrame;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fmt;

/// Canonical API snapshots observed through the production REST/runtime surface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanonicalApiSnapshots {
    pub health: Value,
    pub authenticated_principal: Value,
    pub preferences: Value,
    pub night_wire_submission: Value,
    pub night_wire_room_snapshot: Value,
    pub scripted_room_snapshot: Value,
}

impl CanonicalApiSnapshots {
    pub fn canonicalized(&self) -> Self {
        Self {
            health: canonicalize_json(&self.health),
            authenticated_principal: canonicalize_json(&self.authenticated_principal),
            preferences: canonicalize_json(&self.preferences),
            night_wire_submission: canonicalize_json(&self.night_wire_submission),
            night_wire_room_snapshot: canonicalize_json(&self.night_wire_room_snapshot),
            scripted_room_snapshot: canonicalize_json(&self.scripted_room_snapshot),
        }
    }
}

/// Canonical durable events and delivered SSE frames for a scenario run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanonicalDurableEvents {
    pub scripted_room: Vec<Value>,
    #[serde(deserialize_with = "deserialize_strict_sse_frames")]
    pub scripted_room_sse: Vec<ParsedSseFrame>,
    pub night_wire: Vec<Value>,
    #[serde(deserialize_with = "deserialize_strict_sse_frames")]
    pub night_wire_sse: Vec<ParsedSseFrame>,
    #[serde(deserialize_with = "deserialize_strict_sse_frame")]
    pub night_wire_heartbeat: ParsedSseFrame,
}

impl CanonicalDurableEvents {
    pub fn canonicalized(&self) -> Self {
        Self {
            scripted_room: self.scripted_room.iter().map(canonicalize_json).collect(),
            scripted_room_sse: self
                .scripted_room_sse
                .iter()
                .map(canonicalize_sse_frame)
                .collect(),
            night_wire: self.night_wire.iter().map(canonicalize_json).collect(),
            night_wire_sse: self
                .night_wire_sse
                .iter()
                .map(canonicalize_sse_frame)
                .collect(),
            night_wire_heartbeat: canonicalize_sse_frame(&self.night_wire_heartbeat),
        }
    }
}

/// Recorded invocation of one scripted runtime adapter job in execution order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeAdapterInvocationRecord {
    pub order: usize,
    pub job_key: String,
    pub event_type: String,
    pub resource_id: String,
    pub event_id: String,
    pub room_sequence: i64,
    pub entity_revision: u64,
    pub actor_principal_id: String,
    pub occurred_at: String,
    pub output: Value,
}

impl RuntimeAdapterInvocationRecord {
    pub fn canonicalized(&self) -> Self {
        Self {
            order: self.order,
            job_key: self.job_key.clone(),
            event_type: self.event_type.clone(),
            resource_id: self.resource_id.clone(),
            event_id: self.event_id.clone(),
            room_sequence: self.room_sequence,
            entity_revision: self.entity_revision,
            actor_principal_id: self.actor_principal_id.clone(),
            occurred_at: self.occurred_at.clone(),
            output: canonicalize_json(&self.output),
        }
    }
}

/// Recorded adapter invocations across both the scripted runtime adapter and
/// the authorized scripted tool broker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanonicalAdapterInvocations {
    pub runtime: Vec<RuntimeAdapterInvocationRecord>,
    #[serde(deserialize_with = "deserialize_strict_tool_invocations")]
    pub tools: Vec<ToolInvocationRecord>,
}

impl CanonicalAdapterInvocations {
    pub fn canonicalized(&self) -> Self {
        Self {
            runtime: self
                .runtime
                .iter()
                .map(RuntimeAdapterInvocationRecord::canonicalized)
                .collect(),
            tools: self
                .tools
                .iter()
                .map(|record| ToolInvocationRecord {
                    invocation_id: record.invocation_id.clone(),
                    tool_name: record.tool_name.clone(),
                    room_id: record.room_id.clone(),
                    actor_principal_id: record.actor_principal_id.clone(),
                    resource_id: record.resource_id.clone(),
                    arguments: canonicalize_json(&record.arguments),
                    authorized: record.authorized,
                    status: record.status.clone(),
                    output: canonicalize_json(&record.output),
                    occurred_at: record.occurred_at.clone(),
                })
                .collect(),
        }
    }
}

/// Complete canonical durable outcome for a qualification scenario.
///
/// Preserves identifiers, timestamps, ordering and causation across API
/// snapshots, durable SQLite events, SSE streams and recorded adapter
/// invocations without ever hashing or comparing raw SQLite file bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanonicalOutcome {
    pub store_schema_version: u32,
    pub api_snapshots: CanonicalApiSnapshots,
    pub durable_events: CanonicalDurableEvents,
    pub adapter_invocations: CanonicalAdapterInvocations,
}

impl CanonicalOutcome {
    pub fn canonicalized(&self) -> Self {
        Self {
            store_schema_version: self.store_schema_version,
            api_snapshots: self.api_snapshots.canonicalized(),
            durable_events: self.durable_events.canonicalized(),
            adapter_invocations: self.adapter_invocations.canonicalized(),
        }
    }

    pub fn canonical_json_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        canonical_json_bytes(self)
    }

    pub fn canonical_sha256(&self) -> Result<String, serde_json::Error> {
        canonical_sha256(self)
    }

    /// Validates internal structural invariants on identifiers, timestamps,
    /// monotonic ordering, causation and SSE/durable-log 1:1 parity.
    pub fn validate_invariants(&self) -> Result<(), CanonicalInvariantError> {
        validate_room_event_stream(
            "$.durable_events.scripted_room",
            &self.durable_events.scripted_room,
            &self.durable_events.scripted_room_sse,
        )?;
        validate_room_event_stream(
            "$.durable_events.night_wire",
            &self.durable_events.night_wire,
            &self.durable_events.night_wire_sse,
        )?;

        if self.durable_events.night_wire_heartbeat.event != "heartbeat"
            || self.durable_events.night_wire_heartbeat.id.is_some()
        {
            return Err(CanonicalInvariantError::new(
                "$.durable_events.night_wire_heartbeat",
                "heartbeat frame must have event=\"heartbeat\" and id=null",
            ));
        }
        let heartbeat_at = self.durable_events.night_wire_heartbeat.data["at"]
            .as_str()
            .ok_or_else(|| {
                CanonicalInvariantError::new(
                    "$.durable_events.night_wire_heartbeat.data.at",
                    "heartbeat frame missing UTC timestamp",
                )
            })?;
        validate_canonical_utc_timestamp(heartbeat_at).map_err(|error| {
            CanonicalInvariantError::new(
                "$.durable_events.night_wire_heartbeat.data.at",
                error.to_string(),
            )
        })?;

        let mut runtime_event_ids = BTreeSet::new();
        for (index, invocation) in self.adapter_invocations.runtime.iter().enumerate() {
            let path = format!("$.adapter_invocations.runtime[{index}]");
            let expected_order = index + 1;
            if invocation.order != expected_order {
                return Err(CanonicalInvariantError::new(
                    format!("{path}.order"),
                    format!(
                        "expected 1-based execution order {expected_order}, got {}",
                        invocation.order
                    ),
                ));
            }
            if invocation.job_key.trim().is_empty()
                || invocation.resource_id.trim().is_empty()
                || invocation.event_id.trim().is_empty()
                || invocation.actor_principal_id.trim().is_empty()
            {
                return Err(CanonicalInvariantError::new(
                    &path,
                    "runtime adapter invocation must preserve non-empty identifiers",
                ));
            }
            if !runtime_event_ids.insert(invocation.event_id.as_str()) {
                return Err(CanonicalInvariantError::new(
                    format!("{path}.event_id"),
                    format!(
                        "duplicate runtime adapter event_id {:?}",
                        invocation.event_id
                    ),
                ));
            }
            validate_canonical_utc_timestamp(&invocation.occurred_at).map_err(|error| {
                CanonicalInvariantError::new(format!("{path}.occurred_at"), error.to_string())
            })?;
        }

        let mut tool_invocation_ids = BTreeSet::new();
        for (index, invocation) in self.adapter_invocations.tools.iter().enumerate() {
            let path = format!("$.adapter_invocations.tools[{index}]");
            if invocation.invocation_id.trim().is_empty()
                || invocation.tool_name.trim().is_empty()
                || invocation.room_id.trim().is_empty()
                || invocation.actor_principal_id.trim().is_empty()
                || invocation.resource_id.trim().is_empty()
            {
                return Err(CanonicalInvariantError::new(
                    &path,
                    "tool invocation must preserve non-empty identifiers",
                ));
            }
            if !tool_invocation_ids.insert(invocation.invocation_id.as_str()) {
                return Err(CanonicalInvariantError::new(
                    format!("{path}.invocation_id"),
                    format!(
                        "duplicate tool invocation_id {:?}",
                        invocation.invocation_id
                    ),
                ));
            }
            validate_canonical_utc_timestamp(&invocation.occurred_at).map_err(|error| {
                CanonicalInvariantError::new(format!("{path}.occurred_at"), error.to_string())
            })?;
        }

        Ok(())
    }
}

/// Violation of a structural canonical-outcome invariant (monotonic ordering,
/// identifier integrity, timestamp format, causation presence or SSE parity).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalInvariantError {
    pub path: String,
    pub detail: String,
}

impl CanonicalInvariantError {
    pub fn new(path: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            detail: detail.into(),
        }
    }
}

impl fmt::Display for CanonicalInvariantError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "canonical invariant failure at {}: {}",
            self.path, self.detail
        )
    }
}

impl std::error::Error for CanonicalInvariantError {}

/// Classification of one mismatch discovered while comparing canonical outcomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MismatchKind {
    ValueChanged,
    TypeMismatch,
    MissingField,
    UnexpectedField,
    LengthMismatch,
}

/// One exact field-level mismatch between expected and actual canonical state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalMismatch {
    pub path: String,
    pub kind: MismatchKind,
    pub expected: Value,
    pub actual: Value,
}

impl fmt::Display for CanonicalMismatch {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} ({:?}): expected {}, actual {}",
            self.path, self.kind, self.expected, self.actual
        )
    }
}

/// Complete fail-closed comparison report between expected and actual outcomes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalDiffReport {
    pub expected_sha256: String,
    pub actual_sha256: String,
    pub mismatches: Vec<CanonicalMismatch>,
}

impl CanonicalDiffReport {
    pub fn is_match(&self) -> bool {
        self.mismatches.is_empty() && self.expected_sha256 == self.actual_sha256
    }

    pub fn has_mismatch_at_prefix(&self, path_prefix: &str) -> bool {
        self.mismatches.iter().any(|mismatch| {
            mismatch.path == path_prefix
                || mismatch
                    .path
                    .strip_prefix(path_prefix)
                    .is_some_and(|rest| rest.starts_with('.') || rest.starts_with('['))
        })
    }
}

impl fmt::Display for CanonicalDiffReport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            formatter,
            "canonical outcome mismatch ({} differences; expected sha256={}, actual sha256={}):",
            self.mismatches.len(),
            self.expected_sha256,
            self.actual_sha256
        )?;
        for mismatch in &self.mismatches {
            writeln!(formatter, "  - {mismatch}")?;
        }
        Ok(())
    }
}

/// Error returned when canonical comparison fails.
#[derive(Debug)]
pub enum CanonicalComparisonError {
    Invariant(CanonicalInvariantError),
    Serialization(serde_json::Error),
    Mismatch(Box<CanonicalDiffReport>),
}

impl fmt::Display for CanonicalComparisonError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invariant(error) => error.fmt(formatter),
            Self::Serialization(error) => {
                write!(formatter, "canonical serialization error: {error}")
            }
            Self::Mismatch(report) => report.fmt(formatter),
        }
    }
}

impl std::error::Error for CanonicalComparisonError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Invariant(error) => Some(error),
            Self::Serialization(error) => Some(error),
            Self::Mismatch(_) => None,
        }
    }
}

impl From<CanonicalInvariantError> for CanonicalComparisonError {
    fn from(error: CanonicalInvariantError) -> Self {
        Self::Invariant(error)
    }
}

impl From<serde_json::Error> for CanonicalComparisonError {
    fn from(error: serde_json::Error) -> Self {
        Self::Serialization(error)
    }
}

/// Compares `actual` against independently reviewed `expected` canonical state,
/// preserving identifiers, timestamps, ordering and causation.
///
/// Fails closed with every structural mismatch; never accepts generated output.
pub fn compare_canonical_outcomes(
    expected: &CanonicalOutcome,
    actual: &CanonicalOutcome,
) -> Result<String, CanonicalComparisonError> {
    expected.validate_invariants()?;
    actual.validate_invariants()?;

    let expected_value = canonicalize_json(&serde_json::to_value(expected)?);
    let actual_value = canonicalize_json(&serde_json::to_value(actual)?);

    let expected_sha256 = sha256_canonical_value(&expected_value)?;
    let actual_sha256 = sha256_canonical_value(&actual_value)?;

    let mut mismatches = Vec::new();
    diff_json("$", &expected_value, &actual_value, &mut mismatches);

    if mismatches.is_empty() && expected_sha256 == actual_sha256 {
        Ok(actual_sha256)
    } else {
        if mismatches.is_empty() {
            mismatches.push(CanonicalMismatch {
                path: "$".to_owned(),
                kind: MismatchKind::ValueChanged,
                expected: Value::String(expected_sha256.clone()),
                actual: Value::String(actual_sha256.clone()),
            });
        }
        Err(CanonicalComparisonError::Mismatch(Box::new(
            CanonicalDiffReport {
                expected_sha256,
                actual_sha256,
                mismatches,
            },
        )))
    }
}

fn sha256_canonical_value(value: &Value) -> Result<String, serde_json::Error> {
    let bytes = serde_json::to_vec(value)?;
    let digest = Sha256::digest(&bytes);
    Ok(format!("{digest:x}"))
}

pub(crate) fn canonicalize_sse_frame(frame: &ParsedSseFrame) -> ParsedSseFrame {
    ParsedSseFrame {
        id: frame.id,
        event: frame.event.clone(),
        data: canonicalize_json(&frame.data),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictSseFrameDto {
    id: Option<i64>,
    event: String,
    data: Value,
}

impl From<StrictSseFrameDto> for ParsedSseFrame {
    fn from(dto: StrictSseFrameDto) -> Self {
        Self {
            id: dto.id,
            event: dto.event,
            data: dto.data,
        }
    }
}

fn deserialize_strict_sse_frame<'de, D>(deserializer: D) -> Result<ParsedSseFrame, D::Error>
where
    D: Deserializer<'de>,
{
    StrictSseFrameDto::deserialize(deserializer).map(Into::into)
}

fn deserialize_strict_sse_frames<'de, D>(deserializer: D) -> Result<Vec<ParsedSseFrame>, D::Error>
where
    D: Deserializer<'de>,
{
    Vec::<StrictSseFrameDto>::deserialize(deserializer)
        .map(|items| items.into_iter().map(Into::into).collect())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictToolInvocationDto {
    invocation_id: String,
    tool_name: String,
    room_id: String,
    actor_principal_id: String,
    resource_id: String,
    arguments: Value,
    authorized: bool,
    status: String,
    output: Value,
    occurred_at: String,
}

impl From<StrictToolInvocationDto> for ToolInvocationRecord {
    fn from(dto: StrictToolInvocationDto) -> Self {
        Self {
            invocation_id: dto.invocation_id,
            tool_name: dto.tool_name,
            room_id: dto.room_id,
            actor_principal_id: dto.actor_principal_id,
            resource_id: dto.resource_id,
            arguments: dto.arguments,
            authorized: dto.authorized,
            status: dto.status,
            output: dto.output,
            occurred_at: dto.occurred_at,
        }
    }
}

fn deserialize_strict_tool_invocations<'de, D>(
    deserializer: D,
) -> Result<Vec<ToolInvocationRecord>, D::Error>
where
    D: Deserializer<'de>,
{
    Vec::<StrictToolInvocationDto>::deserialize(deserializer)
        .map(|items| items.into_iter().map(Into::into).collect())
}

fn validate_room_event_stream(
    base_path: &str,
    durable: &[Value],
    sse: &[ParsedSseFrame],
) -> Result<(), CanonicalInvariantError> {
    if durable.len() != sse.len() {
        return Err(CanonicalInvariantError::new(
            base_path,
            format!(
                "durable event count ({}) does not match SSE frame count ({})",
                durable.len(),
                sse.len()
            ),
        ));
    }

    let mut seen_event_ids = BTreeSet::new();
    for (index, (event, frame)) in durable.iter().zip(sse.iter()).enumerate() {
        let path = format!("{base_path}[{index}]");
        let expected_seq = i64::try_from(index + 1).map_err(|_| {
            CanonicalInvariantError::new(&path, "durable event sequence exceeded i64 range")
        })?;
        let room_seq = event["room_seq"].as_i64().ok_or_else(|| {
            CanonicalInvariantError::new(
                format!("{path}.room_seq"),
                "durable event missing integer room_seq",
            )
        })?;
        if room_seq != expected_seq {
            return Err(CanonicalInvariantError::new(
                format!("{path}.room_seq"),
                format!("expected monotonic room_seq {expected_seq}, got {room_seq}"),
            ));
        }

        let event_id = event["event_id"].as_str().ok_or_else(|| {
            CanonicalInvariantError::new(
                format!("{path}.event_id"),
                "durable event missing string event_id",
            )
        })?;
        if event_id.trim().is_empty() || !seen_event_ids.insert(event_id) {
            return Err(CanonicalInvariantError::new(
                format!("{path}.event_id"),
                format!("event_id {event_id:?} must be non-empty and unique"),
            ));
        }

        let event_type = event["event_type"].as_str().ok_or_else(|| {
            CanonicalInvariantError::new(
                format!("{path}.event_type"),
                "durable event missing string event_type",
            )
        })?;
        if event_type.trim().is_empty() {
            return Err(CanonicalInvariantError::new(
                format!("{path}.event_type"),
                "event_type must not be empty",
            ));
        }

        let occurred_at = event["occurred_at"].as_str().ok_or_else(|| {
            CanonicalInvariantError::new(
                format!("{path}.occurred_at"),
                "durable event missing occurred_at timestamp",
            )
        })?;
        validate_canonical_utc_timestamp(occurred_at).map_err(|error| {
            CanonicalInvariantError::new(format!("{path}.occurred_at"), error.to_string())
        })?;

        let cause_kind = event["cause"]["kind"].as_str().ok_or_else(|| {
            CanonicalInvariantError::new(
                format!("{path}.cause.kind"),
                "durable event missing causation kind",
            )
        })?;
        if cause_kind.trim().is_empty() {
            return Err(CanonicalInvariantError::new(
                format!("{path}.cause.kind"),
                "durable event cause.kind must not be empty",
            ));
        }

        if frame.id != Some(room_seq)
            || frame.event != event_type
            || canonicalize_json(&frame.data) != canonicalize_json(event)
        {
            return Err(CanonicalInvariantError::new(
                &path,
                "delivered SSE frame diverged from committed durable event envelope",
            ));
        }
    }
    Ok(())
}

fn diff_json(
    path: &str,
    expected: &Value,
    actual: &Value,
    mismatches: &mut Vec<CanonicalMismatch>,
) {
    if expected == actual {
        return;
    }
    match (expected, actual) {
        (Value::Object(exp_map), Value::Object(act_map)) => {
            diff_objects(path, exp_map, act_map, mismatches);
        }
        (Value::Array(exp_arr), Value::Array(act_arr)) => {
            if exp_arr.len() != act_arr.len() {
                mismatches.push(CanonicalMismatch {
                    path: format!("{path}.length"),
                    kind: MismatchKind::LengthMismatch,
                    expected: Value::from(exp_arr.len()),
                    actual: Value::from(act_arr.len()),
                });
            }
            let shared = exp_arr.len().min(act_arr.len());
            for index in 0..shared {
                let child_path = format!("{path}[{index}]");
                diff_json(&child_path, &exp_arr[index], &act_arr[index], mismatches);
            }
            for (index, item) in exp_arr.iter().enumerate().skip(shared) {
                mismatches.push(CanonicalMismatch {
                    path: format!("{path}[{index}]"),
                    kind: MismatchKind::MissingField,
                    expected: item.clone(),
                    actual: Value::Null,
                });
            }
            for (index, item) in act_arr.iter().enumerate().skip(shared) {
                mismatches.push(CanonicalMismatch {
                    path: format!("{path}[{index}]"),
                    kind: MismatchKind::UnexpectedField,
                    expected: Value::Null,
                    actual: item.clone(),
                });
            }
        }
        (left, right) if json_type_name(left) != json_type_name(right) => {
            mismatches.push(CanonicalMismatch {
                path: path.to_owned(),
                kind: MismatchKind::TypeMismatch,
                expected: left.clone(),
                actual: right.clone(),
            });
        }
        (left, right) => {
            mismatches.push(CanonicalMismatch {
                path: path.to_owned(),
                kind: MismatchKind::ValueChanged,
                expected: left.clone(),
                actual: right.clone(),
            });
        }
    }
}

fn diff_objects(
    path: &str,
    expected: &Map<String, Value>,
    actual: &Map<String, Value>,
    mismatches: &mut Vec<CanonicalMismatch>,
) {
    let mut keys: BTreeSet<&str> = expected.keys().map(String::as_str).collect();
    keys.extend(actual.keys().map(String::as_str));

    for key in keys {
        let child_path = format!("{path}.{key}");
        match (expected.get(key), actual.get(key)) {
            (Some(exp_val), Some(act_val)) => diff_json(&child_path, exp_val, act_val, mismatches),
            (Some(exp_val), None) => mismatches.push(CanonicalMismatch {
                path: child_path,
                kind: MismatchKind::MissingField,
                expected: exp_val.clone(),
                actual: Value::Null,
            }),
            (None, Some(act_val)) => mismatches.push(CanonicalMismatch {
                path: child_path,
                kind: MismatchKind::UnexpectedField,
                expected: Value::Null,
                actual: act_val.clone(),
            }),
            (None, None) => {}
        }
    }
}

const fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}
