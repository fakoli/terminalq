//! Independent Server-Sent Events (SSE) framing, payload schema, ordering,
//! heartbeat and reset verification suite anchored to `contracts/events.yaml`.

#![forbid(unsafe_code)]

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{Method, Request, StatusCode};
use chrono::{DateTime, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use terminalq_api::auth::{
    AuthState, LOCAL_OWNER_DISPLAY_NAME, LOCAL_OWNER_PRINCIPAL_ID, SessionPrincipal,
};
use terminalq_api::config::{AppConfig, Mode, env_home};
use terminalq_api::health::{APPLICATION_VERSION, HealthReport, HealthStatus, LiveDependencies};
use terminalq_api::server::{
    ServerServices, initialize_services_with_ownership_and_preferences,
    router_with_auth_and_services, router_with_auth_and_sse,
};
use terminalq_api::sse::{
    HEARTBEAT_INTERVAL, PublishDisposition, SUBSCRIBER_QUEUE_BOUND, SseService, UtcClock,
};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{EventId, IdempotencyKey};
use terminalq_domain::room::{ResourceId, RoomId};
use terminalq_runtime::submission::{NIGHT_WIRE_STARTER_PROMPT, ProgressSchedule};
use terminalq_store::STORE_SCHEMA_VERSION;
use terminalq_store::events::EventStore;
use terminalq_store::idempotency::RequestFingerprint;
use terminalq_store::migrations;
use terminalq_store::preferences::PreferenceStore;
use terminalq_store::startup::{
    SEED_CREATED_AT, SEED_ROOM_ID, acquire_local_ownership, open_local,
};
use terminalq_store::tx::{AtomicMutationStore, CreateResourceMutation, NewEvent};
use tower::ServiceExt;

const EVENTS_YAML: &str = include_str!("../../../contracts/events.yaml");
const SYNTHETIC_HOST: &str = "127.0.0.1:7313";
const SYNTHETIC_ORIGIN: &str = "http://127.0.0.1:7313";
const BOOTSTRAP_SECRET: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SECONDARY_ROOM_ID: &str = "room_sse_secondary";
const FIXED_HEARTBEAT_RFC3339: &str = "2026-01-15T14:30:00Z";
const MAX_SSE_BUFFER_BYTES: usize = 2 * 1024 * 1024;
const SSE_TIMEOUT: Duration = Duration::from_secs(5);

const OWNER_SESSION: SessionPrincipal = SessionPrincipal {
    principal_id: LOCAL_OWNER_PRINCIPAL_ID,
    kind: "human",
    display_name: LOCAL_OWNER_DISPLAY_NAME,
    role: "owner",
    owner_principal_id: None,
};

const COLLABORATOR_SESSION: SessionPrincipal = SessionPrincipal {
    principal_id: "prn_sse_collaborator",
    kind: "human",
    display_name: "SSE Collaborator",
    role: "member",
    owner_principal_id: None,
};

const OUTSIDER_SESSION: SessionPrincipal = SessionPrincipal {
    principal_id: "prn_sse_outsider",
    kind: "human",
    display_name: "SSE Outsider",
    role: "member",
    owner_principal_id: None,
};

#[derive(Debug)]
struct FixedUtcClock(DateTime<Utc>);

impl FixedUtcClock {
    fn fixed() -> Self {
        let parsed = DateTime::parse_from_rfc3339(FIXED_HEARTBEAT_RFC3339)
            .expect("valid fixed UTC timestamp")
            .with_timezone(&Utc);
        Self(parsed)
    }
}

impl UtcClock for FixedUtcClock {
    fn now(&self) -> DateTime<Utc> {
        self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedWireFrame {
    id: Option<i64>,
    event: String,
    data: Value,
    raw: String,
}

/// Independent raw SSE wire parser and validator anchored to `contracts/events.yaml`.
/// Validates framing, field order `[id, event, data]`, blank-line termination,
/// comment keep-alive skipping, envelope schema, per-event payload schemas,
/// `entity_bindings`, heartbeat framing and reset framing independently of REST JSON checks.
fn parse_and_validate_wire_frame(
    raw_block: &str,
    expected_room_id: Option<&str>,
) -> Result<Option<ParsedWireFrame>, String> {
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    enum FieldStage {
        Start,
        Id,
        Event,
        Data,
    }

    let mut stage = FieldStage::Start;
    let mut id: Option<i64> = None;
    let mut event: Option<String> = None;
    let mut data_line: Option<&str> = None;

    for raw_line in raw_block.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            return Err("SSE frame contains an unexpected embedded blank line".to_owned());
        }
        if line.starts_with(':') {
            // Comment keep-alive line; ignored and never advances cursor.
            continue;
        }
        let Some((field, raw_value)) = line.split_once(':') else {
            return Err(format!("malformed SSE line without colon: {line:?}"));
        };
        let value = raw_value.strip_prefix(' ').unwrap_or(raw_value);
        match field {
            "id" => {
                if stage != FieldStage::Start {
                    return Err("SSE `id` field must appear first and at most once".to_owned());
                }
                if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(format!("SSE `id` must match ^[0-9]+$, got {value:?}"));
                }
                let parsed = value
                    .parse::<i64>()
                    .map_err(|error| format!("SSE `id` parse error: {error}"))?;
                if parsed < 1 {
                    return Err(format!("SSE durable `id` must be >= 1, got {parsed}"));
                }
                id = Some(parsed);
                stage = FieldStage::Id;
            }
            "event" => {
                if stage >= FieldStage::Event {
                    return Err("SSE `event` field must appear once before `data`".to_owned());
                }
                if value.is_empty() || value.chars().any(char::is_whitespace) {
                    return Err(format!("invalid SSE `event` name {value:?}"));
                }
                event = Some(value.to_owned());
                stage = FieldStage::Event;
            }
            "data" => {
                if stage != FieldStage::Event {
                    return Err(
                        "SSE `data` field must appear exactly once immediately after `event`"
                            .to_owned(),
                    );
                }
                data_line = Some(value);
                stage = FieldStage::Data;
            }
            other => {
                return Err(format!(
                    "unexpected SSE field {other:?}; contract allows only [id, event, data]"
                ));
            }
        }
    }

    if stage == FieldStage::Start {
        // Comment-only keep-alive block.
        return Ok(None);
    }
    let event = event.ok_or_else(|| "SSE frame missing `event` field".to_owned())?;
    let data_text = data_line.ok_or_else(|| "SSE frame missing `data` field".to_owned())?;
    if data_text.contains('\r') {
        return Err("SSE `data` must be single-line JSON".to_owned());
    }
    let data: Value =
        serde_json::from_str(data_text).map_err(|error| format!("invalid JSON data: {error}"))?;
    if !data.is_object() {
        return Err("SSE `data` must be a JSON object".to_owned());
    }

    match event.as_str() {
        "heartbeat" => {
            if id.is_some() {
                return Err("heartbeat control frame must NOT carry an `id` field".to_owned());
            }
            check_exact_keys(&data, &["at", "room_id"], &[], "heartbeat")?;
            let at = data["at"]
                .as_str()
                .ok_or_else(|| "heartbeat.at must be string".to_owned())?;
            if !is_canonical_utc_timestamp(at) {
                return Err(format!(
                    "heartbeat.at is not canonical RFC 3339 UTC: {at:?}"
                ));
            }
            let room_id = data["room_id"]
                .as_str()
                .ok_or_else(|| "heartbeat.room_id must be string".to_owned())?;
            if !is_contract_identifier(room_id) {
                return Err(format!("heartbeat.room_id invalid: {room_id:?}"));
            }
            if let Some(expected) = expected_room_id {
                if room_id != expected {
                    return Err(format!(
                        "heartbeat.room_id {room_id:?} does not match subscribed room {expected:?}"
                    ));
                }
            }
        }
        "reset" => {
            if id.is_some() {
                return Err("reset control frame must NOT carry an `id` field".to_owned());
            }
            check_exact_keys(&data, &["required", "reason", "snapshot_url"], &[], "reset")?;
            if data["required"].as_bool() != Some(true) {
                return Err("reset.required must be const true".to_owned());
            }
            let reason = data["reason"]
                .as_str()
                .ok_or_else(|| "reset.reason must be string".to_owned())?;
            if !matches!(
                reason,
                "replay_expired" | "sequence_gap" | "authorization_changed" | "queue_overflow"
            ) {
                return Err(format!("invalid reset.reason: {reason:?}"));
            }
            let snapshot_url = data["snapshot_url"]
                .as_str()
                .ok_or_else(|| "reset.snapshot_url must be string".to_owned())?;
            let Some(url_room_id) = snapshot_url
                .strip_prefix("/api/v1/rooms/")
                .and_then(|rest| rest.strip_suffix("/snapshot"))
            else {
                return Err(format!("invalid reset.snapshot_url: {snapshot_url:?}"));
            };
            if !is_contract_identifier(url_room_id) {
                return Err(format!(
                    "reset.snapshot_url room_id invalid: {url_room_id:?}"
                ));
            }
            if let Some(expected) = expected_room_id {
                if url_room_id != expected {
                    return Err(format!(
                        "reset.snapshot_url targets {url_room_id:?} instead of {expected:?}"
                    ));
                }
            }
        }
        event_name => {
            let Some(frame_id) = id else {
                return Err(format!(
                    "durable event frame {event_name:?} must include an `id` field"
                ));
            };
            validate_durable_envelope_and_payload(event_name, frame_id, &data, expected_room_id)?;
        }
    }

    Ok(Some(ParsedWireFrame {
        id,
        event,
        data,
        raw: raw_block.to_owned(),
    }))
}

fn validate_durable_envelope_and_payload(
    event_name: &str,
    frame_id: i64,
    data: &Value,
    expected_room_id: Option<&str>,
) -> Result<(), String> {
    check_exact_keys(
        data,
        &[
            "event_id",
            "room_id",
            "room_seq",
            "event_type",
            "entity_id",
            "entity_revision",
            "cause",
            "occurred_at",
            "payload",
        ],
        &[],
        "event_envelope",
    )?;
    let event_id = data["event_id"]
        .as_str()
        .ok_or_else(|| "event_id must be string".to_owned())?;
    if !event_id.starts_with("evt_") || !is_contract_identifier(event_id) {
        return Err(format!("invalid event_id: {event_id:?}"));
    }
    let room_id = data["room_id"]
        .as_str()
        .ok_or_else(|| "room_id must be string".to_owned())?;
    if !is_contract_identifier(room_id) {
        return Err(format!("invalid room_id: {room_id:?}"));
    }
    if let Some(expected) = expected_room_id {
        if room_id != expected {
            return Err(format!(
                "cross-room leak: envelope room_id {room_id:?} != subscribed {expected:?}"
            ));
        }
    }
    if data["room_seq"].as_i64() != Some(frame_id) {
        return Err(format!(
            "frame id {frame_id} != envelope room_seq {:?}",
            data["room_seq"]
        ));
    }
    if data["event_type"].as_str() != Some(event_name) {
        return Err(format!(
            "frame event {event_name:?} != envelope event_type {:?}",
            data["event_type"]
        ));
    }
    let entity_id = data["entity_id"]
        .as_str()
        .ok_or_else(|| "entity_id must be string".to_owned())?;
    if !is_contract_identifier(entity_id) {
        return Err(format!("invalid entity_id: {entity_id:?}"));
    }
    let entity_revision = data["entity_revision"]
        .as_i64()
        .ok_or_else(|| "entity_revision must be integer".to_owned())?;
    if entity_revision < 1 {
        return Err(format!(
            "entity_revision must be >= 1, got {entity_revision}"
        ));
    }

    let cause = &data["cause"];
    check_exact_keys(
        cause,
        &["kind"],
        &["actor_principal_id", "request_id"],
        "envelope.cause",
    )?;
    let cause_kind = cause["kind"]
        .as_str()
        .ok_or_else(|| "cause.kind must be string".to_owned())?;
    if !matches!(cause_kind, "submission" | "mutation" | "system") {
        return Err(format!("invalid cause.kind: {cause_kind:?}"));
    }
    if let Some(actor) = cause.get("actor_principal_id") {
        if let Some(actor_str) = actor.as_str() {
            if !is_contract_identifier(actor_str) {
                return Err(format!("invalid cause.actor_principal_id: {actor_str:?}"));
            }
        } else if !actor.is_null() {
            return Err("cause.actor_principal_id must be string or null".to_owned());
        }
    }
    if let Some(req_id) = cause.get("request_id") {
        if let Some(req_str) = req_id.as_str() {
            if !req_str.starts_with("req_") || !is_contract_identifier(req_str) {
                return Err(format!("invalid cause.request_id: {req_str:?}"));
            }
        } else if !req_id.is_null() {
            return Err("cause.request_id must be string or null".to_owned());
        }
    }

    let occurred_at = data["occurred_at"]
        .as_str()
        .ok_or_else(|| "occurred_at must be string".to_owned())?;
    if !is_canonical_utc_timestamp(occurred_at) {
        return Err(format!("invalid occurred_at timestamp: {occurred_at:?}"));
    }

    let payload = &data["payload"];
    if !payload.is_object() {
        return Err("envelope.payload must be an object".to_owned());
    }

    match event_name {
        "submission.filing" => {
            check_exact_keys(
                payload,
                &["submission_id", "step_id", "label", "status"],
                &[],
                "submission.filing.payload",
            )?;
            let submission_id = payload["submission_id"]
                .as_str()
                .ok_or_else(|| "submission_id must be string".to_owned())?;
            let step_id = payload["step_id"]
                .as_str()
                .ok_or_else(|| "step_id must be string".to_owned())?;
            let label = payload["label"]
                .as_str()
                .ok_or_else(|| "label must be string".to_owned())?;
            let status = payload["status"]
                .as_str()
                .ok_or_else(|| "status must be string".to_owned())?;
            if !is_contract_identifier(submission_id) || !is_contract_identifier(step_id) {
                return Err("invalid submission_id or step_id".to_owned());
            }
            if label.is_empty() {
                return Err("submission.filing.label must not be empty".to_owned());
            }
            if !matches!(status, "pending" | "active" | "complete" | "skipped") {
                return Err(format!("invalid submission.filing.status: {status:?}"));
            }
            // Contract entity_bindings: entity_id equals payload.submission_id.
            if entity_id != submission_id {
                return Err(format!(
                    "entity_binding violation for submission.filing: entity_id={entity_id:?} != payload.submission_id={submission_id:?}"
                ));
            }
        }
        "contribution.created" => {
            check_exact_keys(
                payload,
                &[
                    "contribution_id",
                    "order",
                    "author",
                    "contribution_kind",
                    "title",
                    "summary",
                    "status",
                ],
                &["stance"],
                "contribution.created.payload",
            )?;
            let contribution_id = payload["contribution_id"]
                .as_str()
                .ok_or_else(|| "contribution_id must be string".to_owned())?;
            if !is_contract_identifier(contribution_id) {
                return Err(format!("invalid contribution_id: {contribution_id:?}"));
            }
            if payload["order"].as_i64().is_none_or(|order| order < 1) {
                return Err("contribution.created.order must be integer >= 1".to_owned());
            }
            let author = &payload["author"];
            check_exact_keys(
                author,
                &["principal_id", "kind", "display_name"],
                &["handle"],
                "contribution.created.author",
            )?;
            if !author["principal_id"]
                .as_str()
                .is_some_and(is_contract_identifier)
            {
                return Err("invalid author.principal_id".to_owned());
            }
            if !matches!(author["kind"].as_str(), Some("human" | "bot")) {
                return Err("invalid author.kind".to_owned());
            }
            if !author["display_name"]
                .as_str()
                .is_some_and(|name| !name.is_empty())
            {
                return Err("invalid author.display_name".to_owned());
            }
            if let Some(handle) = author.get("handle") {
                if !handle.is_string() {
                    return Err("author.handle must be string".to_owned());
                }
            }
            if !matches!(
                payload["contribution_kind"].as_str(),
                Some("message" | "dispatch" | "synthesis")
            ) {
                return Err("invalid contribution_kind".to_owned());
            }
            if !payload["title"].is_string() || !payload["summary"].is_string() {
                return Err("contribution.created title and summary must be strings".to_owned());
            }
            if !matches!(
                payload["status"].as_str(),
                Some("filing" | "filed" | "superseded")
            ) {
                return Err("invalid contribution.created.status".to_owned());
            }
            if let Some(stance) = payload.get("stance") {
                if !stance.is_null()
                    && !matches!(stance.as_str(), Some("supports" | "challenges" | "neutral"))
                {
                    return Err(format!("invalid contribution.created.stance: {stance}"));
                }
            }
            // Contract entity_bindings: entity_id equals payload.contribution_id.
            if entity_id != contribution_id {
                return Err(format!(
                    "entity_binding violation for contribution.created: entity_id={entity_id:?} != payload.contribution_id={contribution_id:?}"
                ));
            }
        }
        "artifact.published" => {
            check_exact_keys(
                payload,
                &["artifact_id", "artifact_kind", "revision", "status"],
                &["version"],
                "artifact.published.payload",
            )?;
            let artifact_id = payload["artifact_id"]
                .as_str()
                .ok_or_else(|| "artifact_id must be string".to_owned())?;
            if !is_contract_identifier(artifact_id) {
                return Err(format!("invalid artifact_id: {artifact_id:?}"));
            }
            if !matches!(
                payload["artifact_kind"].as_str(),
                Some("briefing" | "mandate" | "book" | "ledger" | "verdict" | "watchlist")
            ) {
                return Err("invalid artifact_kind".to_owned());
            }
            let payload_revision = payload["revision"]
                .as_i64()
                .ok_or_else(|| "artifact.published.revision must be integer".to_owned())?;
            if payload_revision < 1 {
                return Err("artifact.published.revision must be >= 1".to_owned());
            }
            if let Some(version) = payload.get("version") {
                if !version.is_null() && version.as_i64().is_none_or(|ver| ver < 1) {
                    return Err("artifact.published.version must be null or >= 1".to_owned());
                }
            }
            if !matches!(payload["status"].as_str(), Some("current" | "superseded")) {
                return Err("invalid artifact.published.status".to_owned());
            }
            // Contract entity_bindings: entity_id == payload.artifact_id AND entity_revision == payload.revision.
            if entity_id != artifact_id {
                return Err(format!(
                    "entity_binding violation for artifact.published: entity_id={entity_id:?} != payload.artifact_id={artifact_id:?}"
                ));
            }
            if entity_revision != payload_revision {
                return Err(format!(
                    "entity_binding violation for artifact.published: entity_revision={entity_revision} != payload.revision={payload_revision}"
                ));
            }
        }
        unknown => {
            return Err(format!(
                "event_type {unknown:?} is not declared in contracts/events.yaml"
            ));
        }
    }

    Ok(())
}

fn check_exact_keys(
    value: &Value,
    required: &[&str],
    optional: &[&str],
    context: &str,
) -> Result<(), String> {
    let Some(object) = value.as_object() else {
        return Err(format!("{context}: expected JSON object"));
    };
    let actual: BTreeSet<&str> = object.keys().map(String::as_str).collect();
    let req: BTreeSet<&str> = required.iter().copied().collect();
    let allowed: BTreeSet<&str> = required.iter().chain(optional.iter()).copied().collect();
    for key in &req {
        if !actual.contains(key) {
            return Err(format!("{context}: missing required field {key:?}"));
        }
    }
    for key in &actual {
        if !allowed.contains(key) {
            return Err(format!(
                "{context}: unexpected extra field {key:?} (additionalProperties: false)"
            ));
        }
    }
    Ok(())
}

fn is_contract_identifier(value: &str) -> bool {
    let Some((prefix, suffix)) = value.split_once('_') else {
        return false;
    };
    let valid_prefix = prefix
        .bytes()
        .next()
        .is_some_and(|byte| byte.is_ascii_lowercase())
        && prefix
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit());
    let valid_suffix = suffix
        .bytes()
        .next()
        .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && suffix.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.' | b'-')
        });
    valid_prefix && valid_suffix
}

fn is_canonical_utc_timestamp(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() < 20 || !value.ends_with('Z') {
        return false;
    }
    let valid_fixed = bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
        && bytes[10] == b'T'
        && bytes[11..13].iter().all(u8::is_ascii_digit)
        && bytes[13] == b':'
        && bytes[14..16].iter().all(u8::is_ascii_digit)
        && bytes[16] == b':'
        && bytes[17..19].iter().all(u8::is_ascii_digit);
    if !valid_fixed {
        return false;
    }
    let fractional = &bytes[19..bytes.len() - 1];
    if !fractional.is_empty()
        && !(fractional.len() >= 2
            && fractional[0] == b'.'
            && fractional[1..].iter().all(u8::is_ascii_digit))
    {
        return false;
    }
    DateTime::parse_from_rfc3339(value).is_ok()
}

struct WireSseReader {
    room_id: String,
    body: Body,
    buffer: String,
    eof: bool,
}

impl WireSseReader {
    fn new(room_id: impl Into<String>, body: Body) -> Self {
        Self {
            room_id: room_id.into(),
            body,
            buffer: String::new(),
            eof: false,
        }
    }

    /// Reads the next non-heartbeat SSE frame within `timeout`, while still validating
    /// every interleaved `heartbeat` frame against the wire contract.
    async fn next_non_heartbeat_frame(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<ParsedWireFrame>, String> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err("timed out waiting for non-heartbeat SSE frame".to_owned());
            }
            match self.next_frame(remaining).await? {
                Some(frame) if frame.event == "heartbeat" => continue,
                other => return Ok(other),
            }
        }
    }

    async fn next_frame(&mut self, timeout: Duration) -> Result<Option<ParsedWireFrame>, String> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if let Some(raw_block) = take_next_sse_block(&mut self.buffer) {
                if let Some(frame) = parse_and_validate_wire_frame(&raw_block, Some(&self.room_id))?
                {
                    return Ok(Some(frame));
                }
                continue;
            }
            if self.eof {
                if !self.buffer.is_empty() {
                    return Err(format!(
                        "SSE stream closed with unterminated trailing data: {:?}",
                        self.buffer
                    ));
                }
                return Ok(None);
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err("timed out waiting for SSE frame".to_owned());
            }
            let next = tokio::time::timeout(remaining, self.body.frame())
                .await
                .map_err(|_| "timed out waiting for SSE frame".to_owned())?;
            match next {
                Some(Ok(frame)) => {
                    if let Ok(bytes) = frame.into_data() {
                        let text = std::str::from_utf8(&bytes)
                            .map_err(|error| format!("non-UTF-8 SSE chunk: {error}"))?;
                        if self.buffer.len() + text.len() > MAX_SSE_BUFFER_BYTES {
                            return Err("SSE buffer exceeded safe bound".to_owned());
                        }
                        self.buffer.push_str(text);
                    }
                }
                Some(Err(error)) => return Err(format!("SSE body read error: {error}")),
                None => self.eof = true,
            }
        }
    }
}

fn take_next_sse_block(buffer: &mut String) -> Option<String> {
    let lf = buffer.find("\n\n").map(|pos| (pos, 2));
    let crlf = buffer.find("\r\n\r\n").map(|pos| (pos, 4));
    let (pos, len) = match (lf, crlf) {
        (Some(left), Some(right)) => {
            if left.0 <= right.0 {
                left
            } else {
                right
            }
        }
        (Some(found), None) | (None, Some(found)) => found,
        (None, None) => return None,
    };
    let block = buffer[..pos].to_owned();
    buffer.drain(..pos + len);
    Some(block)
}

/// RAII guard removing the isolated temp directory only AFTER services and SQLite pool drop.
struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Isolated, private (`0700`/`0600`), file-backed SQLite synthetic qualification environment.
/// Declaration order is deliberate: `services`, `event_store`, and `pool` drop before `_temp_root`.
struct IsolatedSseApp {
    services: ServerServices,
    event_store: EventStore,
    pool: SqlitePool,
    config: AppConfig,
    _temp_root: TempDirGuard,
}

impl IsolatedSseApp {
    async fn boot() -> Self {
        let temp_root = create_unique_private_temp_dir();
        let home = temp_root.join("home");
        create_private_dir(&home);
        assert_disjoint_from_env_home(&home);

        let config = AppConfig::new(&home, Mode::Synthetic);
        for root in [&config.synthetic_root, &config.live_root] {
            create_private_dir(root);
            for leaf in ["data", "cache", "runtime"] {
                create_private_dir(&root.join(leaf));
            }
        }
        write_private_file(
            &config.synthetic_root.join("config.toml"),
            "mode = \"synthetic\"\n",
        );
        write_private_file(&config.live_root.join("config.toml"), "mode = \"live\"\n");
        let env_marker = format!(
            "{{\"application_version\":\"{APPLICATION_VERSION}\",\"schema_version\":{STORE_SCHEMA_VERSION},\"default_mode\":\"synthetic\"}}\n"
        );
        write_private_file(&config.home.join("environment.json"), &env_marker);

        let store_path = config.store_path();
        let ownership = acquire_local_ownership(&store_path).expect("acquire store ownership");
        let pool = open_local(&store_path, true)
            .await
            .expect("open migrated synthetic store");
        let inspection = migrations::inspect(&pool)
            .await
            .expect("inspect migrations");
        assert_eq!(inspection.version, STORE_SCHEMA_VERSION);

        let preferences = PreferenceStore::new(pool.clone());
        let prepared = initialize_services_with_ownership_and_preferences(
            &config,
            Arc::new(ownership),
            preferences,
        )
        .await
        .expect("initialize production services");

        for principal in [COLLABORATOR_SESSION, OUTSIDER_SESSION] {
            sqlx::query(
                "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) \
                 VALUES (?, 'human', ?, ?)",
            )
            .bind(principal.principal_id)
            .bind(principal.display_name)
            .bind(SEED_CREATED_AT)
            .execute(&pool)
            .await
            .expect("seed synthetic principal");
        }

        sqlx::query(
            "INSERT OR IGNORE INTO rooms (id, owner_principal_id, title, created_at) \
             VALUES (?, ?, 'SSE Secondary Room', ?)",
        )
        .bind(SECONDARY_ROOM_ID)
        .bind(LOCAL_OWNER_PRINCIPAL_ID)
        .bind(SEED_CREATED_AT)
        .execute(&pool)
        .await
        .expect("seed secondary room");

        sqlx::query(
            "INSERT OR IGNORE INTO room_members (room_id, principal_id, role) \
             VALUES (?, ?, 'owner')",
        )
        .bind(SECONDARY_ROOM_ID)
        .bind(LOCAL_OWNER_PRINCIPAL_ID)
        .execute(&pool)
        .await
        .expect("seed secondary room owner");

        sqlx::query(
            "INSERT OR IGNORE INTO room_members (room_id, principal_id, role) \
             VALUES (?, ?, 'member')",
        )
        .bind(SECONDARY_ROOM_ID)
        .bind(COLLABORATOR_SESSION.principal_id)
        .execute(&pool)
        .await
        .expect("seed secondary room collaborator");

        let services = prepared
            .start_dispatcher()
            .with_progress_schedule(ProgressSchedule::ObservationWindow(Duration::ZERO));
        let report = HealthReport::for_config(&config, &LiveDependencies::default());
        assert_eq!(report.status, HealthStatus::Ready);
        assert!(report.synthetic_isolated);
        assert!(!config.live_root.join("store.sqlite3").exists());

        let event_store = EventStore::new(pool.clone());
        Self {
            services,
            event_store,
            pool,
            config,
            _temp_root: TempDirGuard(temp_root),
        }
    }

    async fn production_router(
        &self,
        principal: SessionPrincipal,
        secret: &str,
    ) -> (Router, String) {
        let auth =
            AuthState::from_bootstrap_secret_for_principal(secret, Mode::Synthetic, principal);
        let router = router_with_auth_and_services(
            self.config.clone(),
            LiveDependencies::default(),
            auth,
            self.services.clone(),
        );
        let cookie = bootstrap_cookie(&router, secret).await;
        (router, cookie)
    }

    async fn timed_sse_router(
        &self,
        principal: SessionPrincipal,
        secret: &str,
        heartbeat_interval: Duration,
    ) -> (Router, SseService, String) {
        let service = SseService::with_timing(
            self.event_store.clone(),
            heartbeat_interval,
            Arc::new(FixedUtcClock::fixed()),
        );
        let auth =
            AuthState::from_bootstrap_secret_for_principal(secret, Mode::Synthetic, principal);
        let router = router_with_auth_and_sse(
            self.config.clone(),
            LiveDependencies::default(),
            auth,
            service.clone(),
        );
        let cookie = bootstrap_cookie(&router, secret).await;
        (router, service, cookie)
    }

    async fn commit_contract_event(
        &self,
        room_id: &str,
        tag: &str,
        event_kind: usize,
        seq_hint: usize,
    ) {
        let mutations = AtomicMutationStore::new(self.pool.clone());
        let room = RoomId::parse(room_id).expect("room_id");
        let actor = PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).expect("owner principal");
        let (resource_id, event_type, payload) = match event_kind % 3 {
            0 => {
                let sub_id = format!("sub_{tag}_{seq_hint:04}");
                let payload = json!({
                    "submission_id": sub_id,
                    "step_id": format!("step_{tag}_{seq_hint:04}"),
                    "label": format!("Filing step {seq_hint}"),
                    "status": match seq_hint % 4 {
                        0 => "pending",
                        1 => "active",
                        2 => "complete",
                        _ => "skipped",
                    }
                });
                (sub_id, "submission.filing", payload)
            }
            1 => {
                let ctb_id = format!("ctb_{tag}_{seq_hint:04}");
                let payload = json!({
                    "contribution_id": ctb_id,
                    "order": seq_hint.max(1),
                    "author": {
                        "principal_id": "prn_wire_bot",
                        "kind": "bot",
                        "display_name": "Desk Wire",
                        "handle": "@wire"
                    },
                    "contribution_kind": "dispatch",
                    "title": format!("Dispatch {seq_hint}"),
                    "summary": format!("Synthetic dispatch summary {seq_hint}"),
                    "status": "filed",
                    "stance": match seq_hint % 3 {
                        0 => "supports",
                        1 => "challenges",
                        _ => "neutral",
                    }
                });
                (ctb_id, "contribution.created", payload)
            }
            _ => {
                let art_id = format!("brief_{tag}_{seq_hint:04}");
                let payload = json!({
                    "artifact_id": art_id,
                    "artifact_kind": "briefing",
                    "revision": 1,
                    "version": seq_hint.max(1),
                    "status": "current"
                });
                (art_id, "artifact.published", payload)
            }
        };
        let event = NewEvent::new(
            EventId::parse(format!("evt_{tag}_{seq_hint:04}")).expect("event_id"),
            event_type,
            payload.to_string(),
            "2026-01-15T14:30:00Z",
        )
        .expect("new event");
        mutations
            .create_resource(CreateResourceMutation {
                actor_principal_id: actor,
                operation: "sse_qualification_commit".to_owned(),
                idempotency_key: IdempotencyKey::parse(format!(
                    "sse-qual:{room_id}:{tag}:{seq_hint:04}"
                ))
                .expect("idempotency key"),
                request_fingerprint: RequestFingerprint::from_bytes(
                    format!("{room_id}:{tag}:{seq_hint}").as_bytes(),
                ),
                room_id: room,
                resource_id: ResourceId::parse(&resource_id).expect("resource_id"),
                expected_room_revision: None,
                unmatchable_expected_room_revision: None,
                final_room_revision_json_pointer: None,
                state_json: r#"{"kind":"qual_event"}"#.to_owned(),
                occurred_at: "2026-01-15T14:30:00Z".to_owned(),
                events: vec![event],
            })
            .await
            .expect("commit durable contract event");
    }
}

async fn bootstrap_cookie(router: &Router, secret: &str) -> String {
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/session/bootstrap")
                .header(HOST, SYNTHETIC_HOST)
                .header(ORIGIN, SYNTHETIC_ORIGIN)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(format!(r#"{{"secret":"{secret}"}}"#)))
                .expect("bootstrap request"),
        )
        .await
        .expect("bootstrap response");
    assert_eq!(response.status(), StatusCode::OK);
    response
        .headers()
        .get(SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("Set-Cookie header")
        .split(';')
        .next()
        .expect("cookie pair")
        .to_owned()
}

async fn open_sse(
    router: &Router,
    room_id: &str,
    cookie: Option<&str>,
    last_event_id: Option<&str>,
) -> axum::response::Response {
    let mut builder = Request::builder()
        .method(Method::GET)
        .uri(format!("/api/v1/rooms/{room_id}/events"))
        .header(HOST, SYNTHETIC_HOST);
    if let Some(cookie) = cookie {
        builder = builder.header(COOKIE, cookie);
    }
    if let Some(cursor) = last_event_id {
        builder = builder.header("Last-Event-ID", cursor);
    }
    router
        .clone()
        .oneshot(builder.body(Body::empty()).expect("sse request"))
        .await
        .expect("sse response")
}

#[test]
fn events_contract_anchors_and_parser_reject_malformed_wire_frames() {
    // 1. Verify contracts/events.yaml anchors and frozen Rust constants stay aligned.
    for anchor in [
        "interface: terminalq-sse-v1",
        "media_type: text/event-stream",
        "endpoint: /api/v1/rooms/{room_id}/events",
        "field_order: [id, event, data]",
        "blank_line_terminated: true",
        "interval_seconds: 15",
        "subscriber_queue_bound: 64",
        "reasons: [replay_expired, sequence_gap, authorization_changed, queue_overflow]",
        "- name: submission.filing",
        "- name: contribution.created",
        "- name: artifact.published",
    ] {
        assert!(
            EVENTS_YAML.contains(anchor),
            "contracts/events.yaml drifted: missing anchor {anchor:?}"
        );
    }
    assert_eq!(HEARTBEAT_INTERVAL, Duration::from_secs(15));
    assert_eq!(SUBSCRIBER_QUEUE_BOUND, 64);

    // 2. Comment keep-alive block returns None (ignored, never advances cursor).
    assert_eq!(
        parse_and_validate_wire_frame(": keep-alive comment", Some(SEED_ROOM_ID)),
        Ok(None)
    );
    // Comment line preceding a valid heartbeat is ignored cleanly.
    let commented_hb = format!(
        ": ping\nevent: heartbeat\ndata: {{\"at\":\"{FIXED_HEARTBEAT_RFC3339}\",\"room_id\":\"{SEED_ROOM_ID}\"}}"
    );
    let parsed_hb = parse_and_validate_wire_frame(&commented_hb, Some(SEED_ROOM_ID))
        .expect("comment + heartbeat must parse")
        .expect("heartbeat frame");
    assert_eq!(parsed_hb.id, None);
    assert_eq!(parsed_hb.event, "heartbeat");

    // 3. Malformed frames MUST be rejected by the independent validator.
    let valid_envelope = json!({
        "event_id": "evt_0001",
        "room_id": SEED_ROOM_ID,
        "room_seq": 1,
        "event_type": "artifact.published",
        "entity_id": "brief_0001",
        "entity_revision": 1,
        "cause": { "kind": "submission", "actor_principal_id": "prn_owner_human", "request_id": null },
        "occurred_at": "2026-01-15T14:30:00Z",
        "payload": {
            "artifact_id": "brief_0001",
            "artifact_kind": "briefing",
            "revision": 1,
            "version": 1,
            "status": "current"
        }
    });
    let valid_frame = format!("id: 1\nevent: artifact.published\ndata: {valid_envelope}");
    assert!(
        parse_and_validate_wire_frame(&valid_frame, Some(SEED_ROOM_ID))
            .expect("valid durable frame")
            .is_some()
    );

    let malformed_frames: Vec<(&str, String)> = vec![
        (
            "swapped field order (event before id)",
            format!("event: artifact.published\nid: 1\ndata: {valid_envelope}"),
        ),
        (
            "heartbeat carrying id field",
            format!("id: 1\nevent: heartbeat\ndata: {{\"at\":\"{FIXED_HEARTBEAT_RFC3339}\",\"room_id\":\"{SEED_ROOM_ID}\"}}"),
        ),
        (
            "reset carrying id field",
            format!("id: 1\nevent: reset\ndata: {{\"required\":true,\"reason\":\"sequence_gap\",\"snapshot_url\":\"/api/v1/rooms/{SEED_ROOM_ID}/snapshot\"}}"),
        ),
        (
            "durable event missing id field",
            format!("event: artifact.published\ndata: {valid_envelope}"),
        ),
        (
            "id != envelope room_seq",
            format!("id: 2\nevent: artifact.published\ndata: {valid_envelope}"),
        ),
        (
            "event != envelope event_type",
            format!("id: 1\nevent: submission.filing\ndata: {valid_envelope}"),
        ),
        (
            "reset required=false",
            format!("event: reset\ndata: {{\"required\":false,\"reason\":\"sequence_gap\",\"snapshot_url\":\"/api/v1/rooms/{SEED_ROOM_ID}/snapshot\"}}"),
        ),
        (
            "reset invalid reason",
            format!("event: reset\ndata: {{\"required\":true,\"reason\":\"unknown_reason\",\"snapshot_url\":\"/api/v1/rooms/{SEED_ROOM_ID}/snapshot\"}}"),
        ),
        (
            "reset invalid snapshot_url",
            "event: reset\ndata: {\"required\":true,\"reason\":\"sequence_gap\",\"snapshot_url\":\"/api/v1/other\"}".to_owned(),
        ),
        (
            "heartbeat extra field",
            format!("event: heartbeat\ndata: {{\"at\":\"{FIXED_HEARTBEAT_RFC3339}\",\"room_id\":\"{SEED_ROOM_ID}\",\"extra\":1}}"),
        ),
        (
            "heartbeat non-UTC timestamp",
            format!("event: heartbeat\ndata: {{\"at\":\"2026-01-15T14:30:00+02:00\",\"room_id\":\"{SEED_ROOM_ID}\"}}"),
        ),
        (
            "artifact entity_binding revision mismatch",
            {
                let mut mismatched = valid_envelope.clone();
                mismatched["entity_revision"] = json!(2);
                format!("id: 1\nevent: artifact.published\ndata: {mismatched}")
            },
        ),
        (
            "artifact entity_binding entity_id mismatch",
            {
                let mut mismatched = valid_envelope.clone();
                mismatched["entity_id"] = json!("brief_9999");
                format!("id: 1\nevent: artifact.published\ndata: {mismatched}")
            },
        ),
        (
            "unexpected SSE retry field",
            format!("retry: 1000\nevent: heartbeat\ndata: {{\"at\":\"{FIXED_HEARTBEAT_RFC3339}\",\"room_id\":\"{SEED_ROOM_ID}\"}}"),
        ),
    ];

    for (label, frame) in malformed_frames {
        assert!(
            parse_and_validate_wire_frame(&frame, Some(SEED_ROOM_ID)).is_err(),
            "independent SSE validator must reject {label}: {frame:?}"
        );
    }
}

struct ExpectedSseProblem<'a> {
    status: StatusCode,
    problem_type: &'a str,
    title: &'a str,
    detail: &'a str,
    code: &'a str,
    field: Option<&'a str>,
    no_echo: Option<&'a str>,
}

async fn assert_sse_problem_response(
    response: axum::response::Response,
    expected: ExpectedSseProblem<'_>,
) {
    assert_eq!(response.status(), expected.status);
    assert_eq!(
        response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/problem+json"),
        "SSE error response must use application/problem+json"
    );
    assert_eq!(
        response
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store"),
        "SSE error response must set Cache-Control: no-store"
    );
    let bytes = to_bytes(response.into_body(), 65536)
        .await
        .expect("read problem body");
    let body: Value = serde_json::from_slice(&bytes).expect("parse problem JSON");
    if expected.field.is_some() {
        check_exact_keys(
            &body,
            &[
                "type", "title", "status", "detail", "code", "instance", "errors",
            ],
            &[],
            "SSE ValidationProblem",
        )
        .expect("SSE validation problem keys");
    } else {
        check_exact_keys(
            &body,
            &["type", "title", "status", "detail", "code", "instance"],
            &[],
            "SSE Problem",
        )
        .expect("SSE problem keys");
    }
    assert_eq!(
        body["status"].as_u64(),
        Some(u64::from(expected.status.as_u16()))
    );
    assert_eq!(body["type"].as_str(), Some(expected.problem_type));
    assert_eq!(body["title"].as_str(), Some(expected.title));
    assert_eq!(body["detail"].as_str(), Some(expected.detail));
    assert_eq!(body["code"].as_str(), Some(expected.code));
    let instance = body["instance"].as_str().expect("problem.instance");
    assert!(
        instance.starts_with('/') && instance.len() <= 240,
        "invalid problem.instance: {instance:?}"
    );
    if let Some(expected_field) = expected.field {
        let errors = body["errors"].as_array().expect("validation errors array");
        assert!(!errors.is_empty());
        assert_eq!(errors[0]["field"].as_str(), Some(expected_field));
        let message = errors[0]["message"].as_str().expect("field error message");
        assert!(!message.is_empty());
        if let Some(sensitive) = expected.no_echo.filter(|s| !s.is_empty()) {
            assert!(
                !message.contains(sensitive) && !instance.contains(sensitive),
                "SSE problem response must not echo raw input {sensitive:?}"
            );
        }
    }
}

#[tokio::test]
async fn http_sse_headers_auth_validation_and_problem_contracts() {
    let app = IsolatedSseApp::boot().await;
    let (owner_router, owner_cookie) = app.production_router(OWNER_SESSION, BOOTSTRAP_SECRET).await;
    let (outsider_router, outsider_cookie) = app
        .production_router(
            OUTSIDER_SESSION,
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        )
        .await;

    // 1. Unauthenticated SSE -> 401 RFC 9457 UnauthorizedProblem + Cache-Control: no-store.
    let resp = open_sse(&owner_router, SEED_ROOM_ID, None, None).await;
    assert_sse_problem_response(
        resp,
        ExpectedSseProblem {
            status: StatusCode::UNAUTHORIZED,
            problem_type: "https://terminalq.local/problems/unauthorized",
            title: "Unauthorized",
            detail: "A valid application session is required.",
            code: "unauthorized",
            field: None,
            no_echo: None,
        },
    )
    .await;

    // 2. Unauthorized outsider -> 403 RFC 9457 ForbiddenProblem.
    let resp = open_sse(&outsider_router, SEED_ROOM_ID, Some(&outsider_cookie), None).await;
    assert_sse_problem_response(
        resp,
        ExpectedSseProblem {
            status: StatusCode::FORBIDDEN,
            problem_type: "https://terminalq.local/problems/forbidden",
            title: "Forbidden",
            detail: "Request host, origin or authorization is not permitted.",
            code: "forbidden",
            field: None,
            no_echo: None,
        },
    )
    .await;

    // 3. Unknown room -> 404 RFC 9457 NotFoundProblem (`room_not_found`).
    let resp = open_sse(&owner_router, "room_missing_404", Some(&owner_cookie), None).await;
    assert_sse_problem_response(
        resp,
        ExpectedSseProblem {
            status: StatusCode::NOT_FOUND,
            problem_type: "https://terminalq.local/problems/not-found",
            title: "Not found",
            detail: "The requested resource is not available.",
            code: "room_not_found",
            field: None,
            no_echo: None,
        },
    )
    .await;

    // 4. Invalid room_id grammar -> 400 RFC 9457 ValidationProblem (`room_id`).
    for bad_room in ["Bad_Room", "1room_x", "nounderscore", "room_"] {
        let resp = open_sse(&owner_router, bad_room, Some(&owner_cookie), None).await;
        assert_sse_problem_response(
            resp,
            ExpectedSseProblem {
                status: StatusCode::BAD_REQUEST,
                problem_type: "https://terminalq.local/problems/validation-error",
                title: "Validation failed",
                detail: "Request validation failed; field identifiers and safe messages are listed in errors.",
                code: "validation_error",
                field: Some("room_id"),
                no_echo: Some(bad_room),
            },
        )
        .await;
    }

    // 5. Query parameters on SSE endpoint -> 400 RFC 9457 ValidationProblem (`$query`).
    let req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/rooms/room_night_wire/events?since=1")
        .header(HOST, SYNTHETIC_HOST)
        .header(COOKIE, &owner_cookie)
        .body(Body::empty())
        .unwrap();
    let resp = owner_router.clone().oneshot(req).await.unwrap();
    assert_sse_problem_response(
        resp,
        ExpectedSseProblem {
            status: StatusCode::BAD_REQUEST,
            problem_type: "https://terminalq.local/problems/validation-error",
            title: "Validation failed",
            detail: "Request validation failed; field identifiers and safe messages are listed in errors.",
            code: "validation_error",
            field: Some("$query"),
            no_echo: Some("since=1"),
        },
    )
    .await;

    // 6. Invalid Last-Event-ID headers -> 400 RFC 9457 ValidationProblem (`Last-Event-ID`).
    for bad_cursor in ["", "-1", "+1", "abc", "1.0", "1 2", " 1", "1e2", "0x10"] {
        let resp = open_sse(
            &owner_router,
            SEED_ROOM_ID,
            Some(&owner_cookie),
            Some(bad_cursor),
        )
        .await;
        assert_sse_problem_response(
            resp,
            ExpectedSseProblem {
                status: StatusCode::BAD_REQUEST,
                problem_type: "https://terminalq.local/problems/validation-error",
                title: "Validation failed",
                detail: "Request validation failed; field identifiers and safe messages are listed in errors.",
                code: "validation_error",
                field: Some("Last-Event-ID"),
                no_echo: Some(bad_cursor),
            },
        )
        .await;
    }

    // Duplicate Last-Event-ID headers -> 400 RFC 9457 ValidationProblem (`Last-Event-ID`).
    let dup_req = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/rooms/room_night_wire/events")
        .header(HOST, SYNTHETIC_HOST)
        .header(COOKIE, &owner_cookie)
        .header("Last-Event-ID", "0")
        .header("Last-Event-ID", "1")
        .body(Body::empty())
        .unwrap();
    let resp = owner_router.clone().oneshot(dup_req).await.unwrap();
    assert_sse_problem_response(
        resp,
        ExpectedSseProblem {
            status: StatusCode::BAD_REQUEST,
            problem_type: "https://terminalq.local/problems/validation-error",
            title: "Validation failed",
            detail: "Request validation failed; field identifiers and safe messages are listed in errors.",
            code: "validation_error",
            field: Some("Last-Event-ID"),
            no_echo: None,
        },
    )
    .await;

    // 7. Valid authorized SSE subscription returns 200 text/event-stream + Cache-Control: no-store.
    let resp = open_sse(&owner_router, SEED_ROOM_ID, Some(&owner_cookie), Some("0")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/event-stream")
    );
    assert_eq!(
        resp.headers()
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
}

#[tokio::test]
async fn end_to_end_night_wire_sse_delivers_all_contract_event_types_strictly_ordered() {
    let app = IsolatedSseApp::boot().await;
    let (router, cookie) = app.production_router(OWNER_SESSION, BOOTSTRAP_SECRET).await;

    // Subscribe BEFORE submitting so live EventDispatcher delivery flows over HTTP SSE.
    let sse_response = open_sse(&router, SEED_ROOM_ID, Some(&cookie), Some("0")).await;
    assert_eq!(sse_response.status(), StatusCode::OK);
    assert_eq!(
        sse_response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/event-stream")
    );
    assert_eq!(
        sse_response
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let mut reader = WireSseReader::new(SEED_ROOM_ID, sse_response.into_body());

    // Trigger real Night Wire submission through production REST route.
    let submit_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/rooms/room_night_wire/submissions")
                .header(HOST, SYNTHETIC_HOST)
                .header(ORIGIN, SYNTHETIC_ORIGIN)
                .header(COOKIE, &cookie)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "prompt": NIGHT_WIRE_STARTER_PROMPT,
                        "idempotency_key": "sse-e2e-night-wire:0001"
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(submit_resp.status(), StatusCode::OK);

    // Fetch authoritative snapshot to learn the exact committed watermark.event_seq.
    let snap_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/rooms/room_night_wire/snapshot")
                .header(HOST, SYNTHETIC_HOST)
                .header(COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(snap_resp.status(), StatusCode::OK);
    let snap_bytes = to_bytes(snap_resp.into_body(), MAX_SSE_BUFFER_BYTES)
        .await
        .unwrap();
    let snap: Value = serde_json::from_slice(&snap_bytes).unwrap();
    let target_seq = snap["watermark"]["event_seq"]
        .as_i64()
        .expect("snapshot watermark.event_seq");
    assert!(
        target_seq >= 5,
        "Night Wire submission must commit multi-event sequence, got {target_seq}"
    );

    // Collect every durable frame up to watermark and validate strictly via independent SSE parser.
    let mut observed_events = Vec::new();
    let mut observed_types = BTreeSet::new();
    for expected_seq in 1..=target_seq {
        let frame = reader
            .next_non_heartbeat_frame(SSE_TIMEOUT)
            .await
            .expect("valid SSE frame")
            .expect("stream stays open until watermark");
        assert_eq!(
            frame.id,
            Some(expected_seq),
            "SSE frame ids must be strictly contiguous starting at 1"
        );
        observed_types.insert(frame.event.clone());
        observed_events.push(frame);
    }

    // All three canonical contract durable event types must be exercised and validated.
    for required_type in [
        "submission.filing",
        "contribution.created",
        "artifact.published",
    ] {
        assert!(
            observed_types.contains(required_type),
            "Night Wire SSE stream missing contract event type {required_type:?}; saw {observed_types:?}"
        );
    }

    // Verify mid-stream cursor resumption replays exact suffix (mid+1..=target_seq).
    let mid = target_seq / 2;
    let resume_resp = open_sse(&router, SEED_ROOM_ID, Some(&cookie), Some(&mid.to_string())).await;
    assert_eq!(resume_resp.status(), StatusCode::OK);
    let mut resume_reader = WireSseReader::new(SEED_ROOM_ID, resume_resp.into_body());
    for expected in (mid + 1)..=target_seq {
        let frame = resume_reader
            .next_non_heartbeat_frame(SSE_TIMEOUT)
            .await
            .expect("valid replayed SSE frame")
            .expect("replayed frame present");
        assert_eq!(frame.id, Some(expected));
        assert_eq!(
            frame.data,
            observed_events[(expected - 1) as usize].data,
            "replayed frame at seq {expected} must match live frame verbatim"
        );
    }
}

#[tokio::test]
async fn heartbeat_framing_cadence_and_cursor_invariance() {
    let app = IsolatedSseApp::boot().await;
    app.commit_contract_event(SEED_ROOM_ID, "hb", 0, 1).await;

    let (router, service, cookie) = app
        .timed_sse_router(OWNER_SESSION, BOOTSTRAP_SECRET, Duration::from_millis(30))
        .await;
    let resp = open_sse(&router, SEED_ROOM_ID, Some(&cookie), Some("0")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let mut reader = WireSseReader::new(SEED_ROOM_ID, resp.into_body());

    // Frame 1: replayed durable event at seq 1 (skipping any leading heartbeat under scheduling jitter).
    let first = reader
        .next_non_heartbeat_frame(SSE_TIMEOUT)
        .await
        .expect("frame 1 valid")
        .expect("frame 1 present");
    assert_eq!(first.id, Some(1));
    assert_eq!(first.event, "submission.filing");

    // Frame 2: heartbeat emitted while idle; exact raw framing, no `id` field, fixed UTC clock.
    let heartbeat = reader
        .next_frame(SSE_TIMEOUT)
        .await
        .expect("heartbeat valid")
        .expect("heartbeat present");
    assert_eq!(heartbeat.id, None);
    assert_eq!(heartbeat.event, "heartbeat");
    assert_eq!(
        heartbeat.data,
        json!({
            "at": FIXED_HEARTBEAT_RFC3339,
            "room_id": SEED_ROOM_ID,
        })
    );
    assert!(
        heartbeat.raw.starts_with("event: heartbeat\ndata: "),
        "heartbeat wire framing must start with event: heartbeat\\ndata: ; got {:?}",
        heartbeat.raw
    );
    assert!(
        !heartbeat.raw.contains("\nid:") && !heartbeat.raw.starts_with("id:"),
        "heartbeat wire framing must omit id line"
    );

    // Commit and publish event 2 after heartbeat; cursor must stay contiguous at 2 (heartbeat never advanced cursor).
    app.commit_contract_event(SEED_ROOM_ID, "hb", 1, 2).await;
    let events = app
        .event_store
        .committed_after(&RoomId::parse(SEED_ROOM_ID).unwrap(), 1)
        .await
        .expect("load seq 2");
    assert_eq!(events.len(), 1);
    assert_eq!(
        service.publish_committed(events.into_iter().next().unwrap()),
        PublishDisposition::Delivered
    );

    let next = reader
        .next_non_heartbeat_frame(SSE_TIMEOUT)
        .await
        .expect("post-heartbeat frame valid")
        .expect("post-heartbeat frame present");
    assert_eq!(
        next.id,
        Some(2),
        "durable event after heartbeat must continue at seq 2 without cursor drift"
    );
    assert_eq!(next.event, "contribution.created");
}

#[tokio::test]
async fn all_four_reset_reasons_emit_contract_frames_and_terminate_stream() {
    let room = RoomId::parse(SEED_ROOM_ID).unwrap();

    // --- 1. sequence_gap (cursor ahead of store, including > i64::MAX decimal) ---
    {
        let app = IsolatedSseApp::boot().await;
        app.commit_contract_event(SEED_ROOM_ID, "gap", 0, 1).await;
        let (router, _service, cookie) = app
            .timed_sse_router(OWNER_SESSION, BOOTSTRAP_SECRET, Duration::from_secs(15))
            .await;

        for ahead_cursor in ["2", "999999", "99999999999999999999999999999"] {
            let resp = open_sse(&router, SEED_ROOM_ID, Some(&cookie), Some(ahead_cursor)).await;
            assert_eq!(resp.status(), StatusCode::OK);
            let mut reader = WireSseReader::new(SEED_ROOM_ID, resp.into_body());
            let reset = reader
                .next_frame(SSE_TIMEOUT)
                .await
                .expect("valid reset frame")
                .expect("reset frame present");
            assert_eq!(reset.id, None);
            assert_eq!(reset.event, "reset");
            assert_eq!(reset.data["required"], json!(true));
            assert_eq!(reset.data["reason"], json!("sequence_gap"));
            assert_eq!(
                reset.data["snapshot_url"],
                json!(format!("/api/v1/rooms/{SEED_ROOM_ID}/snapshot"))
            );
            assert_eq!(
                reader.next_frame(SSE_TIMEOUT).await.expect("clean EOF"),
                None,
                "stream must close immediately after reset ({ahead_cursor})"
            );
        }
    }

    // --- 2. sequence_gap (non-contiguous live delivery seq 1 -> seq 3) ---
    {
        let app = IsolatedSseApp::boot().await;
        app.commit_contract_event(SEED_ROOM_ID, "livegap", 0, 1)
            .await;
        let (router, service, cookie) = app
            .timed_sse_router(OWNER_SESSION, BOOTSTRAP_SECRET, Duration::from_secs(15))
            .await;
        let resp = open_sse(&router, SEED_ROOM_ID, Some(&cookie), Some("0")).await;
        let mut reader = WireSseReader::new(SEED_ROOM_ID, resp.into_body());
        let first = reader.next_frame(SSE_TIMEOUT).await.unwrap().unwrap();
        assert_eq!(first.id, Some(1));

        // Commit seq 2 and seq 3, then publish ONLY seq 3 to simulate a missed live sequence.
        app.commit_contract_event(SEED_ROOM_ID, "livegap", 1, 2)
            .await;
        app.commit_contract_event(SEED_ROOM_ID, "livegap", 2, 3)
            .await;
        let seq3 = app
            .event_store
            .committed_after(&room, 2)
            .await
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(seq3.room_sequence(), 3);
        assert_eq!(
            service.publish_committed(seq3),
            PublishDisposition::Delivered
        );

        let reset = reader.next_frame(SSE_TIMEOUT).await.unwrap().unwrap();
        assert_eq!(reset.id, None);
        assert_eq!(reset.event, "reset");
        assert_eq!(reset.data["reason"], json!("sequence_gap"));
        assert_eq!(reader.next_frame(SSE_TIMEOUT).await.unwrap(), None);
    }

    // --- 3. replay_expired (retention pruned earliest events) ---
    {
        let app = IsolatedSseApp::boot().await;
        app.commit_contract_event(SEED_ROOM_ID, "exp", 0, 1).await;
        app.commit_contract_event(SEED_ROOM_ID, "exp", 1, 2).await;
        sqlx::query("DELETE FROM durable_events WHERE room_id = ? AND room_sequence = 1")
            .bind(SEED_ROOM_ID)
            .execute(&app.pool)
            .await
            .expect("prune seq 1 to simulate retention expiry");

        let (router, _service, cookie) = app
            .timed_sse_router(OWNER_SESSION, BOOTSTRAP_SECRET, Duration::from_secs(15))
            .await;

        for cursor in [None, Some("0")] {
            let resp = open_sse(&router, SEED_ROOM_ID, Some(&cookie), cursor).await;
            assert_eq!(resp.status(), StatusCode::OK);
            let mut reader = WireSseReader::new(SEED_ROOM_ID, resp.into_body());
            let reset = reader.next_frame(SSE_TIMEOUT).await.unwrap().unwrap();
            assert_eq!(reset.id, None);
            assert_eq!(reset.event, "reset");
            assert_eq!(reset.data["reason"], json!("replay_expired"));
            assert_eq!(
                reset.data["snapshot_url"],
                json!(format!("/api/v1/rooms/{SEED_ROOM_ID}/snapshot"))
            );
            assert_eq!(reader.next_frame(SSE_TIMEOUT).await.unwrap(), None);
        }
    }

    // --- 4. authorization_changed (active subscriber reset + subsequent 403 refusal) ---
    {
        let app = IsolatedSseApp::boot().await;
        app.commit_contract_event(SECONDARY_ROOM_ID, "auth", 0, 1)
            .await;
        let collaborator = PrincipalId::parse(COLLABORATOR_SESSION.principal_id).unwrap();
        let (router, service, cookie) = app
            .timed_sse_router(
                COLLABORATOR_SESSION,
                BOOTSTRAP_SECRET,
                Duration::from_secs(15),
            )
            .await;
        let resp = open_sse(&router, SECONDARY_ROOM_ID, Some(&cookie), Some("0")).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let mut reader = WireSseReader::new(SECONDARY_ROOM_ID, resp.into_body());
        let first = reader.next_frame(SSE_TIMEOUT).await.unwrap().unwrap();
        assert_eq!(first.id, Some(1));

        // Revoke non-owner collaborator membership and notify SSE service.
        sqlx::query("DELETE FROM room_members WHERE room_id = ? AND principal_id = ?")
            .bind(SECONDARY_ROOM_ID)
            .bind(COLLABORATOR_SESSION.principal_id)
            .execute(&app.pool)
            .await
            .expect("revoke collaborator membership");
        let secondary_room = RoomId::parse(SECONDARY_ROOM_ID).unwrap();
        assert_eq!(
            service.authorization_changed(&secondary_room, &collaborator),
            1
        );

        let reset = reader.next_frame(SSE_TIMEOUT).await.unwrap().unwrap();
        assert_eq!(reset.id, None);
        assert_eq!(reset.event, "reset");
        assert_eq!(reset.data["reason"], json!("authorization_changed"));
        assert_eq!(
            reset.data["snapshot_url"],
            json!(format!("/api/v1/rooms/{SECONDARY_ROOM_ID}/snapshot"))
        );
        assert_eq!(reader.next_frame(SSE_TIMEOUT).await.unwrap(), None);

        // Reconnect must fail closed with 403 RFC 9457 ForbiddenProblem.
        let reconnect = open_sse(&router, SECONDARY_ROOM_ID, Some(&cookie), Some("1")).await;
        assert_sse_problem_response(
            reconnect,
            ExpectedSseProblem {
                status: StatusCode::FORBIDDEN,
                problem_type: "https://terminalq.local/problems/forbidden",
                title: "Forbidden",
                detail: "Request host, origin or authorization is not permitted.",
                code: "forbidden",
                field: None,
                no_echo: None,
            },
        )
        .await;
    }

    // --- 5. queue_overflow (non-blocking bounded queue of 64 -> reset + pending recovery gate) ---
    {
        let app = IsolatedSseApp::boot().await;
        let (router, service, cookie) = app
            .timed_sse_router(OWNER_SESSION, BOOTSTRAP_SECRET, Duration::from_secs(15))
            .await;
        let resp = open_sse(&router, SEED_ROOM_ID, Some(&cookie), Some("0")).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let mut lagging_reader = WireSseReader::new(SEED_ROOM_ID, resp.into_body());

        // Independent subscriber on SECONDARY_ROOM_ID must remain unaffected by SEED_ROOM_ID overflow.
        let sec_resp = open_sse(&router, SECONDARY_ROOM_ID, Some(&cookie), Some("0")).await;
        assert_eq!(sec_resp.status(), StatusCode::OK);
        let mut secondary_reader = WireSseReader::new(SECONDARY_ROOM_ID, sec_resp.into_body());

        // Commit and publish SUBSCRIBER_QUEUE_BOUND + 1 (65) events without draining the slow reader.
        let total = SUBSCRIBER_QUEUE_BOUND + 1;
        for seq in 1..=total {
            app.commit_contract_event(SEED_ROOM_ID, "ovf", seq, seq)
                .await;
        }
        let committed = app
            .event_store
            .committed_after(&room, 0)
            .await
            .expect("load 65 events");
        assert_eq!(committed.len(), total);

        let mut saw_overflow = false;
        for (idx, event) in committed.into_iter().enumerate() {
            let disposition = service.publish_committed(event);
            if idx < SUBSCRIBER_QUEUE_BOUND {
                assert_eq!(disposition, PublishDisposition::Delivered);
            } else {
                assert_eq!(disposition, PublishDisposition::QueueOverflow);
                saw_overflow = true;
            }
        }
        assert!(
            saw_overflow,
            "65th event must trigger QueueOverflow without blocking"
        );

        // Publish one event to SECONDARY_ROOM_ID and confirm its subscriber delivers cleanly without reset.
        app.commit_contract_event(SECONDARY_ROOM_ID, "sec_ok", 0, 1)
            .await;
        let sec_room = RoomId::parse(SECONDARY_ROOM_ID).unwrap();
        let sec_event = app
            .event_store
            .committed_after(&sec_room, 0)
            .await
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(
            service.publish_committed(sec_event),
            PublishDisposition::Delivered
        );
        let sec_frame = secondary_reader
            .next_frame(SSE_TIMEOUT)
            .await
            .expect("secondary room frame valid")
            .expect("secondary room unaffected by primary overflow");
        assert_eq!(sec_frame.id, Some(1));
        assert_eq!(sec_frame.event, "submission.filing");

        // Lagging reader receives reset(queue_overflow) and closes cleanly.
        let reset = lagging_reader
            .next_frame(SSE_TIMEOUT)
            .await
            .expect("overflow reset valid")
            .expect("overflow reset present");
        assert_eq!(reset.id, None);
        assert_eq!(reset.event, "reset");
        assert_eq!(reset.data["reason"], json!("queue_overflow"));
        assert_eq!(lagging_reader.next_frame(SSE_TIMEOUT).await.unwrap(), None);

        // Reconnecting with a stale cursor below the overflow floor STILL receives reset(queue_overflow).
        let stale_reconnect = open_sse(&router, SEED_ROOM_ID, Some(&cookie), Some("10")).await;
        assert_eq!(stale_reconnect.status(), StatusCode::OK);
        let mut stale_reader = WireSseReader::new(SEED_ROOM_ID, stale_reconnect.into_body());
        let pending_reset = stale_reader.next_frame(SSE_TIMEOUT).await.unwrap().unwrap();
        assert_eq!(pending_reset.event, "reset");
        assert_eq!(pending_reset.data["reason"], json!("queue_overflow"));
        assert_eq!(stale_reader.next_frame(SSE_TIMEOUT).await.unwrap(), None);

        // Reconnecting at the snapshot watermark (>= 65) clears pending overflow and resumes cleanly.
        app.commit_contract_event(SEED_ROOM_ID, "ovf", 2, total + 1)
            .await;
        let recovered = open_sse(
            &router,
            SEED_ROOM_ID,
            Some(&cookie),
            Some(&total.to_string()),
        )
        .await;
        assert_eq!(recovered.status(), StatusCode::OK);
        let mut recovered_reader = WireSseReader::new(SEED_ROOM_ID, recovered.into_body());
        let resumed = recovered_reader
            .next_frame(SSE_TIMEOUT)
            .await
            .expect("recovered frame valid")
            .expect("event 66 replayed");
        assert_eq!(resumed.id, Some((total + 1) as i64));
        assert_eq!(resumed.event, "artifact.published");
    }
}

#[tokio::test]
async fn property_driven_sse_ordering_room_isolation_and_cursor_resumption() {
    let app = IsolatedSseApp::boot().await;
    let count_primary = 12usize;
    let count_secondary = 6usize;

    // Interleave commits across two rooms covering all 3 durable event schemas.
    for idx in 1..=count_primary {
        app.commit_contract_event(SEED_ROOM_ID, "prop_a", idx, idx)
            .await;
        if idx <= count_secondary {
            app.commit_contract_event(SECONDARY_ROOM_ID, "prop_b", idx + 1, idx)
                .await;
        }
    }

    let (router, _service, cookie) = app
        .timed_sse_router(OWNER_SESSION, BOOTSTRAP_SECRET, Duration::from_millis(25))
        .await;

    // Property 1: Every cursor in 0..=count_primary (including leading zeros) replays exact suffix.
    for cursor in 0..=count_primary {
        let header_value = if cursor % 3 == 0 {
            format!("000{cursor}")
        } else {
            cursor.to_string()
        };
        let resp = open_sse(&router, SEED_ROOM_ID, Some(&cookie), Some(&header_value)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let mut reader = WireSseReader::new(SEED_ROOM_ID, resp.into_body());

        for expected_seq in (cursor + 1)..=count_primary {
            let frame = reader
                .next_non_heartbeat_frame(SSE_TIMEOUT)
                .await
                .expect("valid durable SSE frame")
                .expect("expected durable frame");
            assert_eq!(frame.id, Some(expected_seq as i64));
            assert_eq!(frame.data["room_id"].as_str(), Some(SEED_ROOM_ID));
            assert_eq!(frame.data["room_seq"].as_i64(), Some(expected_seq as i64));
        }

        // After the suffix completes, the next frame must be a heartbeat (zero extra/duplicate durable events).
        let idle_hb = reader
            .next_frame(SSE_TIMEOUT)
            .await
            .expect("heartbeat valid")
            .expect("heartbeat arrives when caught up");
        assert_eq!(idle_hb.event, "heartbeat");
        assert_eq!(idle_hb.id, None);
    }

    // Property 2: Secondary room stream contains ONLY secondary room's 1..=count_secondary events.
    let resp = open_sse(&router, SECONDARY_ROOM_ID, Some(&cookie), None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let mut secondary_reader = WireSseReader::new(SECONDARY_ROOM_ID, resp.into_body());
    for expected_seq in 1..=count_secondary {
        let frame = secondary_reader
            .next_non_heartbeat_frame(SSE_TIMEOUT)
            .await
            .expect("valid secondary frame")
            .expect("secondary frame present");
        assert_eq!(frame.id, Some(expected_seq as i64));
        assert_eq!(frame.data["room_id"].as_str(), Some(SECONDARY_ROOM_ID));
    }
    let secondary_hb = secondary_reader
        .next_frame(SSE_TIMEOUT)
        .await
        .expect("secondary heartbeat")
        .expect("secondary heartbeat present");
    assert_eq!(secondary_hb.event, "heartbeat");
    assert_eq!(
        secondary_hb.data["room_id"].as_str(),
        Some(SECONDARY_ROOM_ID)
    );
}

fn assert_disjoint_from_env_home(temp_home: &Path) {
    let canonical_temp = fs::canonicalize(temp_home).expect("canonical temp home");
    let default_home = env_home();
    let comparable_default = fs::canonicalize(&default_home).unwrap_or_else(|_| {
        if let (Some(parent), Some(name)) = (default_home.parent(), default_home.file_name()) {
            if let Ok(canon_parent) = fs::canonicalize(parent) {
                return canon_parent.join(name);
            }
        }
        default_home.clone()
    });
    assert!(
        canonical_temp != comparable_default
            && !canonical_temp.starts_with(&comparable_default)
            && !comparable_default.starts_with(&canonical_temp),
        "isolated test home must be disjoint from TERMINALQ_HOME / ~/.terminalq-standalone"
    );
}

fn create_unique_private_temp_dir() -> PathBuf {
    let base = std::env::temp_dir();
    let pid = std::process::id();
    for _ in 0..64 {
        let mut bytes = [0_u8; 16];
        getrandom::getrandom(&mut bytes).expect("random temp dir nonce");
        const DIGITS: &[u8; 16] = b"0123456789abcdef";
        let mut hex = String::with_capacity(32);
        for byte in bytes {
            hex.push(char::from(DIGITS[usize::from(byte >> 4)]));
            hex.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
        }
        let candidate = base.join(format!("terminalq-sse-framing-{pid}-{hex}"));
        let created = {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = fs::DirBuilder::new();
                builder.mode(0o700);
                builder.create(&candidate)
            }
            #[cfg(not(unix))]
            {
                fs::create_dir(&candidate)
            }
        };
        match created {
            Ok(()) => return candidate,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => panic!("failed to create unique private temp dir: {error}"),
        }
    }
    panic!("could not allocate unique temp dir after 64 attempts");
}

fn create_private_dir(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(path).expect("create private dir");
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path).expect("create dir");
    }
}

fn write_private_file(path: &Path, contents: &str) {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).expect("create private file");
    file.write_all(contents.as_bytes())
        .expect("write private file");
    file.flush().expect("flush private file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
    }
}
