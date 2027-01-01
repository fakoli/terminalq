//! Proactive bot heartbeat runner for `Mode::Live`.
//!
//! Enforces key operational heartbeat invariants:
//! 1. **Minimum interval floor (`60s`)** — prevents busy-loops.
//! 2. **Real user messages always win (idle-only)** — skips firing if a room
//!    currently has any active/queued turn or received a human message within
//!    the idle grace window (`30s`).
//! 3. **Claim-before-run & coalesced missed ticks** — updates `last_fired_at`
//!    to `now` before invoking the model so slow turns never double-fire and
//!    sleep/restart gaps coalesce to a single tick.
//! 4. **Quiet no-op suppression (`suppress_noop = true`)** — evaluates a
//!    strict JSON `{ actionable, summary, message }` decision first; when
//!    `actionable == false`, records a quiet `noop` tick without spamming the
//!    room with "nothing changed" noise.
//! 5. **Prompt-cache preservation & live-only guard** — never mutates the
//!    bot's canonical definition and never runs in `Mode::Synthetic`.

#![forbid(unsafe_code)]

use std::time::{Duration, SystemTime};

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use terminalq_domain::bot::BotId;
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::room::RoomId;
use terminalq_store::dispatch::EventDispatchHandle;
use terminalq_store::membership::MembershipStore;
use terminalq_store::messages::{BotContributionKind, MessageStore, PersistBotMessageCommand};
use terminalq_store::runtime_bots::RuntimeBotStore;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::bot_extensions_store::{
    BotExtensionsStore, BotLoadoutRecord, MIN_HEARTBEAT_INTERVAL_SECONDS,
};

/// How frequently the background heartbeat supervisor checks for due bots.
pub const HEARTBEAT_POLL_INTERVAL: Duration = Duration::from_secs(15);
/// Human idle grace window: don't fire a background heartbeat right after a human spoke.
const HUMAN_IDLE_GRACE_SECONDS: i64 = 30;

/// Result returned from a heartbeat evaluation or manual `Pulse now` trigger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeartbeatPulseResult {
    pub bot_id: String,
    pub room_id: Option<String>,
    pub actionable: bool,
    pub posted: bool,
    pub outcome: String,
    pub message_id: Option<String>,
    pub checked_at: String,
}

/// Checks whether a bot loadout's heartbeat is currently due.
pub fn is_heartbeat_due(loadout: &BotLoadoutRecord, now: DateTime<Utc>) -> bool {
    let hb = &loadout.heartbeat;
    if !hb.enabled || hb.status != "active" || hb.prompt.trim().is_empty() {
        return false;
    }
    let interval = hb.interval_seconds.max(MIN_HEARTBEAT_INTERVAL_SECONDS);
    let anchor_str = hb
        .last_fired_at
        .as_deref()
        .or(hb.last_checked_at.as_deref());
    let Some(anchor_raw) = anchor_str else {
        return true;
    };
    let Ok(anchor_dt) = DateTime::parse_from_rfc3339(anchor_raw) else {
        return true;
    };
    let elapsed = now
        .signed_duration_since(anchor_dt.with_timezone(&Utc))
        .num_seconds();
    elapsed >= i64::try_from(interval).unwrap_or(i64::MAX)
}

/// Spawns the live-only background heartbeat supervisor task.
pub fn spawn_bot_heartbeat_supervisor(
    pool: SqlitePool,
    extensions: BotExtensionsStore,
    dispatcher: EventDispatchHandle,
    local_anvil_endpoint_url: Option<String>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let Some(endpoint_url) = local_anvil_endpoint_url else {
            return;
        };
        let mut interval = tokio::time::interval(HEARTBEAT_POLL_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Skip immediate startup tick so the server finishes booting cleanly first.
        interval.tick().await;

        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = interval.tick() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                    run_due_heartbeats_tick(&pool, &extensions, &dispatcher, &endpoint_url).await;
                }
            }
        }
    })
}

async fn run_due_heartbeats_tick(
    pool: &SqlitePool,
    extensions: &BotExtensionsStore,
    dispatcher: &EventDispatchHandle,
    endpoint_url: &str,
) {
    let Ok(loadouts) = extensions.list_bot_loadouts().await else {
        return;
    };
    let now = DateTime::<Utc>::from(SystemTime::now());
    for loadout in loadouts {
        if !is_heartbeat_due(&loadout, now) {
            continue;
        }
        // Only run background heartbeats for active bots attached to at least one active room.
        let Ok(Some(room_id)) = find_primary_active_room_for_bot(pool, &loadout.bot_id).await
        else {
            continue;
        };
        if !is_room_idle_for_heartbeat(pool, &room_id, now).await {
            continue;
        }
        let _ = execute_bot_heartbeat_pulse(
            pool,
            extensions,
            dispatcher,
            endpoint_url,
            &loadout.bot_id,
            Some(&room_id),
            false,
        )
        .await;
    }
}

async fn find_primary_active_room_for_bot(
    pool: &SqlitePool,
    bot_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT rmd.room_id \
         FROM room_member_details rmd \
         JOIN bots b ON b.principal_id = rmd.principal_id \
         JOIN room_settings rs ON rs.room_id = rmd.room_id \
         WHERE b.bot_id = ? \
           AND b.status = 'active' \
           AND rmd.status = 'active' AND rmd.room_role = 'member' \
           AND rmd.availability_status IS NOT 'paused' \
           AND rs.room_status = 'active' \
         ORDER BY rs.updated_at DESC \
         LIMIT 1",
    )
    .bind(bot_id)
    .fetch_optional(pool)
    .await
}

async fn is_room_idle_for_heartbeat(pool: &SqlitePool, room_id: &str, now: DateTime<Utc>) -> bool {
    // 1. No queued, running, or awaiting_approval bot runs in this room.
    let active_runs: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM room_bot_runs \
         WHERE room_id = ? AND status IN ('queued', 'running', 'awaiting_approval')",
    )
    .bind(room_id)
    .fetch_one(pool)
    .await
    .unwrap_or(1);
    if active_runs > 0 {
        return false;
    }

    // 2. Yield if a human posted within the last HUMAN_IDLE_GRACE_SECONDS
    // (fail closed if the query errors so a schema/DB issue never spams chat).
    let last_human_at: Option<String> = match sqlx::query_scalar(
        "SELECT m.created_at FROM room_messages m \
         JOIN principals p ON p.id = m.author_principal_id \
         WHERE m.room_id = ? AND p.kind = 'human' \
         ORDER BY m.room_seq DESC LIMIT 1",
    )
    .bind(room_id)
    .fetch_optional(pool)
    .await
    {
        Ok(val) => val,
        Err(_) => return false,
    };
    if let Some(ts) = last_human_at {
        if let Ok(dt) = DateTime::parse_from_rfc3339(&ts) {
            if now
                .signed_duration_since(dt.with_timezone(&Utc))
                .num_seconds()
                < HUMAN_IDLE_GRACE_SECONDS
            {
                return false;
            }
        }
    }
    true
}

/// Executes one heartbeat pulse for `bot_id` (either scheduled or manual `Pulse now`).
pub async fn execute_bot_heartbeat_pulse(
    pool: &SqlitePool,
    extensions: &BotExtensionsStore,
    dispatcher: &EventDispatchHandle,
    endpoint_url: &str,
    bot_id: &str,
    requested_room_id: Option<&str>,
    is_manual: bool,
) -> Result<HeartbeatPulseResult, String> {
    let now = DateTime::<Utc>::from(SystemTime::now());
    let now_str = now.to_rfc3339_opts(SecondsFormat::Secs, true);

    let resolved = extensions.resolve_bot_loadout(bot_id).await?;
    let parsed_bot_id = BotId::parse(bot_id).map_err(|e| e.to_string())?;
    let bot_store = RuntimeBotStore::new(pool.clone());
    let detail = bot_store
        .get_bot_detail(&parsed_bot_id, None)
        .await
        .map_err(|e| format!("failed to load bot for heartbeat: {e}"))?;

    let room_id = match requested_room_id {
        Some(rid) => rid.to_owned(),
        None => find_primary_active_room_for_bot(pool, bot_id)
            .await
            .map_err(|e| format!("failed to resolve room for heartbeat: {e}"))?
            .ok_or_else(|| "Bot is not attached to any active room.".to_owned())?,
    };

    // Enforce room status, active membership, and persisted room_bot_grants
    // (`read_room_context` + `publish_contribution`) before reading room context
    // or publishing any heartbeat dispatch.
    verify_bot_heartbeat_room_authorization(pool, &room_id, bot_id, &detail.bot.principal_id)
        .await?;

    // Claim-before-run: anchor `last_fired_at = now` immediately so concurrent
    // ticks or slow inference never double-fire.
    extensions
        .record_heartbeat_tick(bot_id, &now_str, Some(&now_str), "checking", false, false)
        .await?;

    // Gather last 8 bot-visible messages through MembershipStore so `humans_only`
    // messages and pre-boundary history are strictly excluded from heartbeat prompts.
    let parsed_bot_principal = PrincipalId::parse(&detail.bot.principal_id)
        .map_err(|e| format!("invalid bot principal id for heartbeat: {e}"))?;
    let parsed_room_id =
        RoomId::parse(&room_id).map_err(|e| format!("invalid room id for heartbeat: {e}"))?;
    let cutoff_seq = sqlx::query_scalar::<_, i64>(
        "SELECT COALESCE(MAX(room_seq), 0) FROM room_messages WHERE room_id = ?",
    )
    .bind(&room_id)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("failed to determine room cutoff for heartbeat: {e}"))?;
    let bounded_ctx = MembershipStore::new(pool.clone())
        .assemble_bounded_bot_context(
            &parsed_bot_principal,
            &parsed_room_id,
            u64::try_from(cutoff_seq.max(0)).unwrap_or(0),
            &now_str,
        )
        .await
        .map_err(|e| format!("failed to read bounded room context for heartbeat: {e}"))?;

    let mut transcript_lines = Vec::new();
    let total = bounded_ctx.messages.len();
    for msg in bounded_ctx.messages.iter().skip(total.saturating_sub(8)) {
        let clipped: String = msg.body.chars().take(400).collect();
        transcript_lines.push(format!(
            "[{}] {}: {clipped}",
            msg.created_at, msg.author.display_name
        ));
    }
    let transcript = if transcript_lines.is_empty() {
        "(No messages in this room yet.)".to_owned()
    } else {
        transcript_lines.join("\n")
    };

    let base_instructions: String = sqlx::query_scalar(
        "SELECT instructions FROM bot_versions WHERE bot_id = ? AND version = ?",
    )
    .bind(bot_id)
    .bind(i64::from(detail.bot.current_version))
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("failed to read bot instructions: {e}"))?
    .unwrap_or_else(|| detail.bot.definition.instructions_summary.clone());

    let effective_system = resolved.compose_effective_instructions(&base_instructions);
    let hb_instruction = if resolved.loadout.heartbeat.prompt.trim().is_empty() {
        "Review recent room activity and surface any genuinely useful follow-up or stay quiet."
    } else {
        resolved.loadout.heartbeat.prompt.trim()
    };

    let user_prompt = format!(
        "[Heartbeat — recurring check every {}s{}]\n{}\n\n\
         Recent room messages:\n{}\n\n\
         Decide whether there is something genuinely valuable, actionable, or helpful to share right now. \
         If nothing meaningful needs attention, set actionable=false and do NOT invent work.",
        resolved.loadout.heartbeat.interval_seconds,
        if is_manual { ", manual pulse" } else { "" },
        hb_instruction,
        transcript
    );

    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["actionable", "summary", "message"],
        "properties": {
            "actionable": { "type": "boolean" },
            "summary": { "type": "string" },
            "message": { "type": "string" }
        }
    });

    let body = json!({
        "model": detail.bot.definition.model_selection.model_id,
        "temperature": 0.2,
        "max_tokens": 512,
        "tools": [],
        "tool_choice": "none",
        "messages": [
            { "role": "system", "content": effective_system },
            { "role": "user", "content": user_prompt }
        ],
        "response_format": {
            "type": "json_schema",
            "json_schema": {
                "name": "heartbeat_decision",
                "strict": true,
                "schema": schema
            }
        }
    });

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("heartbeat client error: {e}"))?;

    let resp = match crate::router_access::chat_request(&client, endpoint_url)?
        .json(&body)
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            let outcome = format!("model_http_{}", r.status().as_u16());
            let _ = extensions
                .record_heartbeat_tick(bot_id, &now_str, Some(&now_str), &outcome, false, false)
                .await;
            return Err(format!("Heartbeat model check failed ({outcome})."));
        }
        Err(_) => {
            let _ = extensions
                .record_heartbeat_tick(
                    bot_id,
                    &now_str,
                    Some(&now_str),
                    "model_unavailable",
                    false,
                    false,
                )
                .await;
            return Err("Heartbeat could not reach local model endpoint.".to_owned());
        }
    };

    let resp_json: Value = resp
        .json()
        .await
        .map_err(|e| format!("invalid heartbeat response JSON: {e}"))?;
    let content_raw = resp_json
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or("{}");
    let cleaned = content_raw
        .trim()
        .strip_prefix("```json")
        .or_else(|| content_raw.trim().strip_prefix("```"))
        .map(|s| s.trim().trim_end_matches("```").trim())
        .unwrap_or(content_raw.trim());
    let decision: Value = serde_json::from_str(cleaned).unwrap_or_else(
        |_| json!({ "actionable": false, "summary": "Unparseable heartbeat check", "message": "" }),
    );

    let actionable = decision
        .get("actionable")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let summary = decision
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("Nothing changed.")
        .trim()
        .to_owned();
    let message_text = terminalq_runtime::harness::response_hygiene::deslop_response_text(
        decision
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );

    let should_post =
        (actionable || !resolved.loadout.heartbeat.suppress_noop) && !message_text.is_empty();

    if !should_post {
        let outcome = format!("noop: {summary}");
        extensions
            .record_heartbeat_tick(bot_id, &now_str, Some(&now_str), &outcome, false, true)
            .await?;
        return Ok(HeartbeatPulseResult {
            bot_id: bot_id.to_owned(),
            room_id: Some(room_id),
            actionable: false,
            posted: false,
            outcome,
            message_id: None,
            checked_at: now_str,
        });
    }

    let parsed_room_id = RoomId::parse(&room_id).map_err(|e| e.to_string())?;
    let bot_principal_id =
        PrincipalId::parse(&detail.bot.principal_id).map_err(|e| e.to_string())?;
    let msg_store = MessageStore::new(pool.clone());
    let published = msg_store
        .persist_bot_message(PersistBotMessageCommand {
            room_id: parsed_room_id,
            bot_principal_id,
            kind: BotContributionKind::Dispatch,
            title: format!("♥ {} Heartbeat", detail.bot.definition.display_name),
            summary: summary.clone(),
            body: message_text,
            stance: None,
            dissent: false,
            evidence_ids: Vec::new(),
            linked_contribution_ids: Vec::new(),
            latency_ms: None,
            latency_display: None,
            query: None,
            parent_contribution_id: None,
            turn_id: None,
            bot_run_id: None,
            handoff_id: None,
            now: now_str.clone(),
        })
        .await
        .map_err(|e| format!("failed to publish heartbeat message: {e}"))?;

    dispatcher.wake();
    let outcome = format!("posted: {summary}");
    extensions
        .record_heartbeat_tick(bot_id, &now_str, Some(&now_str), &outcome, true, false)
        .await?;

    Ok(HeartbeatPulseResult {
        bot_id: bot_id.to_owned(),
        room_id: Some(room_id),
        actionable: true,
        posted: true,
        outcome,
        message_id: Some(published.contribution_id),
        checked_at: now_str,
    })
}

/// Verifies fail-closed that `room_id` is active, that the bot is an active
/// room member, and that its persisted `bot_room_grants` row allows both
/// `read_room_context` and `publish_contribution`.
async fn verify_bot_heartbeat_room_authorization(
    pool: &SqlitePool,
    room_id: &str,
    bot_id: &str,
    bot_principal_id: &str,
) -> Result<(), String> {
    let room_status: Option<String> =
        sqlx::query_scalar("SELECT room_status FROM room_settings WHERE room_id = ?")
            .bind(room_id)
            .fetch_optional(pool)
            .await
            .map_err(|_| "Failed to verify target room status.".to_owned())?;
    if room_status.as_deref() != Some("active") {
        return Err("Target room is not active.".to_owned());
    }

    let member_status: Option<String> = sqlx::query_scalar(
        "SELECT m.status FROM room_member_details m JOIN bots b USING (principal_id) \
         WHERE m.room_id = ? AND m.principal_id = ? AND m.room_role = 'member' \
         AND m.availability_status IS NOT 'paused' AND b.status = 'active'",
    )
    .bind(room_id)
    .bind(bot_principal_id)
    .fetch_optional(pool)
    .await
    .map_err(|_| "Failed to verify bot room membership.".to_owned())?;
    if member_status.as_deref() != Some("active") {
        return Err("Bot is not an active member of the target room.".to_owned());
    }

    let grant_caps_json: Option<String> = sqlx::query_scalar(
        "SELECT granted_capabilities_json FROM bot_room_grants \
         WHERE room_id = ? AND bot_id = ?",
    )
    .bind(room_id)
    .bind(bot_id)
    .fetch_optional(pool)
    .await
    .map_err(|_| "Failed to verify bot room grants.".to_owned())?;
    let Some(raw_caps) = grant_caps_json else {
        return Err("Bot lacks persisted room grants for the target room.".to_owned());
    };
    let caps: Vec<String> = serde_json::from_str(&raw_caps)
        .map_err(|_| "Corrupt room grant capabilities for target room.".to_owned())?;
    let has_read = caps.iter().any(|c| c == "read_room_context");
    let has_publish = caps.iter().any(|c| c == "publish_contribution");
    if !has_read || !has_publish {
        return Err(
            "Bot room grant must allow both read_room_context and publish_contribution for heartbeat."
                .to_owned(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot_extensions_store::BotLoadoutRecord;
    use crate::live_starter_seed::{
        GENERAL_ASSISTANT_BOT_ID, GENERAL_ASSISTANT_PRINCIPAL_ID, ensure_live_starter_workspace,
    };
    use axum::routing::post;
    use axum::{Json, Router};
    use std::sync::Arc;
    use tokio::net::TcpListener;

    #[test]
    fn heartbeat_due_respects_floor_status_and_coalescing() {
        let now = DateTime::parse_from_rfc3339("2026-12-27T10:00:00Z")
            .expect("ts")
            .with_timezone(&Utc);
        let mut loadout = BotLoadoutRecord::default_for_bot("bot_test", "2026-12-27T09:00:00Z");
        assert!(!is_heartbeat_due(&loadout, now));

        loadout.heartbeat.enabled = true;
        loadout.heartbeat.status = "active".to_owned();
        loadout.heartbeat.interval_seconds = 30; // below 60s floor -> clamped to 60s
        loadout.heartbeat.last_fired_at = Some("2026-12-27T09:59:20Z".to_owned());
        assert!(!is_heartbeat_due(&loadout, now), "40s elapsed < 60s floor");

        loadout.heartbeat.last_fired_at = Some("2026-12-27T09:58:55Z".to_owned());
        assert!(is_heartbeat_due(&loadout, now), "65s elapsed >= 60s floor");

        loadout.heartbeat.status = "paused".to_owned();
        assert!(!is_heartbeat_due(&loadout, now), "paused must not fire");
    }

    #[tokio::test]
    async fn heartbeat_queries_authorization_idle_guard_and_live_pulse_against_real_sqlite_schema()
    {
        let root = std::env::temp_dir().join(format!(
            "terminalq-heartbeat-schema-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create root");
        let db_path = root.join("store.sqlite3");
        let pool = terminalq_store::startup::open_local(&db_path, false)
            .await
            .expect("open migrated store");
        let extensions = BotExtensionsStore::open_in_memory()
            .await
            .expect("open extensions");
        ensure_live_starter_workspace(&pool, Some("test-local-model"), "2026-12-27T10:00:00Z")
            .await
            .expect("seed live starter workspace");

        // 1. Primary active room lookup works against `room_settings`.
        let room_id = find_primary_active_room_for_bot(&pool, GENERAL_ASSISTANT_BOT_ID)
            .await
            .expect("query succeeds")
            .expect("general assistant attached to Private Desk");

        // 2. Authorization succeeds for General Assistant, fails for non-member Mara.
        verify_bot_heartbeat_room_authorization(
            &pool,
            &room_id,
            GENERAL_ASSISTANT_BOT_ID,
            GENERAL_ASSISTANT_PRINCIPAL_ID,
        )
        .await
        .expect("authorized bot must pass");

        let non_member_err =
            verify_bot_heartbeat_room_authorization(&pool, &room_id, "bot_mara", "prn_mara_bot")
                .await
                .expect_err("non-member bot must fail closed");
        assert!(non_member_err.contains("not an active member"));

        // 3. Idle check queries `room_messages` cleanly and respects 30s human grace window.
        let now = DateTime::parse_from_rfc3339("2026-12-27T11:00:00Z")
            .expect("ts")
            .with_timezone(&Utc);
        assert!(is_room_idle_for_heartbeat(&pool, &room_id, now).await);

        sqlx::query(
            "INSERT INTO room_messages (
                contribution_id, room_id, room_seq, message_order, revision,
                author_principal_id, contribution_kind, title, body, summary,
                status, created_at
             ) VALUES ('ctb_human_hb_1', ?, 1, 1, 1, 'prn_owner_human', 'message', '', ?, '', 'filed', ?)",
        )
        .bind(&room_id)
        .bind("Can you track the open NVDA follow-up?")
        .bind("2026-12-27T10:59:45Z")
        .execute(&pool)
        .await
        .expect("insert human message");
        assert!(
            !is_room_idle_for_heartbeat(&pool, &room_id, now).await,
            "15s after human message must NOT be idle"
        );
        let later = DateTime::parse_from_rfc3339("2026-12-27T11:01:00Z")
            .expect("ts")
            .with_timezone(&Utc);
        assert!(
            is_room_idle_for_heartbeat(&pool, &room_id, later).await,
            "75s after human message must be idle"
        );

        // 4. End-to-end manual pulse against loopback mock OpenAI server posts to `room_messages`.
        let mock_app = Router::new().route(
            "/v1/chat/completions",
            post(|| async {
                Json(json!({
                    "choices": [{
                        "message": {
                            "content": "{\"actionable\":true,\"summary\":\"NVDA follow-up reminder\",\"message\":\"Reminder: NVDA follow-up is still open in this room.\"}"
                        }
                    }]
                }))
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let mock_srv = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        let dispatcher_service = terminalq_store::dispatch::EventDispatcher::start(
            pool.clone(),
            Arc::new(crate::sse::SseService::new(
                terminalq_store::events::EventStore::new(pool.clone()),
            )),
            Duration::from_secs(60),
        );
        let dispatcher = dispatcher_service.handle();
        let pulse = execute_bot_heartbeat_pulse(
            &pool,
            &extensions,
            &dispatcher,
            &format!("http://{addr}"),
            GENERAL_ASSISTANT_BOT_ID,
            Some(&room_id),
            true,
        )
        .await
        .expect("authorized live heartbeat pulse must succeed");
        assert!(pulse.actionable);
        assert!(pulse.posted);
        assert!(pulse.message_id.is_some());

        let updated_loadout = extensions
            .get_bot_loadout(GENERAL_ASSISTANT_BOT_ID)
            .await
            .expect("reload loadout");
        assert_eq!(updated_loadout.heartbeat.fire_count, 1);

        // 5. Missing `publish_contribution` grant or archived room fails closed.
        sqlx::query(
            "UPDATE bot_room_grants SET granted_capabilities_json = '[\"read_room_context\"]' \
             WHERE room_id = ? AND bot_id = ?",
        )
        .bind(&room_id)
        .bind(GENERAL_ASSISTANT_BOT_ID)
        .execute(&pool)
        .await
        .expect("narrow grant");
        let grant_err = verify_bot_heartbeat_room_authorization(
            &pool,
            &room_id,
            GENERAL_ASSISTANT_BOT_ID,
            GENERAL_ASSISTANT_PRINCIPAL_ID,
        )
        .await
        .expect_err("missing publish_contribution grant must fail closed");
        assert!(grant_err.contains("publish_contribution"));

        sqlx::query(
            "UPDATE room_settings SET room_status = 'archived', archived_at = '2026-12-27T11:05:00Z' \
             WHERE room_id = ?",
        )
        .bind(&room_id)
        .execute(&pool)
        .await
        .expect("archive room");
        let archived_err = verify_bot_heartbeat_room_authorization(
            &pool,
            &room_id,
            GENERAL_ASSISTANT_BOT_ID,
            GENERAL_ASSISTANT_PRINCIPAL_ID,
        )
        .await
        .expect_err("archived room must fail closed");
        assert!(archived_err.contains("not active"));

        mock_srv.abort();
        let _ = std::fs::remove_dir_all(&root);
    }
}
