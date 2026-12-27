//! Idempotent starter-bot and default private room seeding for `Mode::Live`.
//!
//! Ensures a fresh live workspace starts with:
//! 1. Six pre-setup local-only starter bots in the bot library (`General Assistant`,
//!    `Atlas`, `Mara`, `Vigil`, `Quill`, `Ledger`) targeting the configured local
//!    model (`live.model_id`) with zero paid API opt-in.
//! 2. A default private room (`Private Desk`) when the live workspace has zero
//!    rooms, with `General Assistant` already attached as an active member and
//!    default room coordinator plus an explicit bounded local-only room grant so
//!    the user can chat immediately on turn 1.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;

use sqlx::SqlitePool;
use terminalq_domain::bot::{
    BotCapability, BotId, BotOutputType, BotVersion, DEFAULT_LOCAL_ENDPOINT_ID, HarnessId,
    ModelSelection, ToolId,
};
use terminalq_domain::identity::PrincipalId;
use terminalq_domain::ids::{IdempotencyKey, Revision};
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::{RoomKind, RoomReplyPolicy, RoomReplyPolicyMode};
use terminalq_runtime::harness::DEFAULT_LOCAL_ANVIL_HARNESS_ID;
use terminalq_runtime::tools::readonly::{
    TOOL_ID_DETERMINISTIC_CALCULATE, TOOL_ID_DOCUMENT_RETRIEVE, TOOL_ID_PORTFOLIO_INSPECT,
};
use terminalq_store::room_lifecycle::{CreateRoomCommand, RoomLifecycleStore, RoomProfile};
use terminalq_store::runtime_bots::{
    ProcessingDestinationRecord, ProcessingPolicyRecord, PublishBotVersionCommand,
    RegisterBotCommand, RuntimeBotStore, RuntimeBotStoreError, UpsertBotRoomGrantCommand,
};
use crate::auth::{LOCAL_OWNER_DISPLAY_NAME, LOCAL_OWNER_PRINCIPAL_ID};

pub const GENERAL_ASSISTANT_BOT_ID: &str = "bot_general_assistant";
pub const GENERAL_ASSISTANT_PRINCIPAL_ID: &str = "prn_general_assistant_bot";
pub const DEFAULT_LIVE_PRIVATE_ROOM_TITLE: &str = "Private Desk";

struct StarterBotSpec {
    bot_id: &'static str,
    principal_id: &'static str,
    display_name: &'static str,
    role: &'static str,
    instructions: &'static str,
    instructions_summary: &'static str,
}

const STARTER_BOTS: &[StarterBotSpec] = &[
    StarterBotSpec {
        bot_id: GENERAL_ASSISTANT_BOT_ID,
        principal_id: GENERAL_ASSISTANT_PRINCIPAL_ID,
        display_name: "General Assistant",
        role: "General research & desk assistant",
        instructions: "Answer clearly, concisely, and directly using the visible room conversation and any grounded observations. Distinguish facts from interpretation, avoid fabricating prices or filings, and flag missing evidence explicitly.",
        instructions_summary: "General-purpose local assistant for private room Q&A, research framing, and synthesis.",
    },
    StarterBotSpec {
        bot_id: "bot_atlas",
        principal_id: "prn_atlas_bot",
        display_name: "Atlas",
        role: "Desk chief & synthesis lead",
        instructions: "Synthesize room threads and specialist viewpoints into an actionable, balanced summary. Highlight areas of agreement, unresolved dissent, and concrete next checks without fabricating market data.",
        instructions_summary: "Synthesizes specialist dispatches and dissent into a concise desk brief.",
    },
    StarterBotSpec {
        bot_id: "bot_mara",
        principal_id: "prn_mara_bot",
        display_name: "Mara",
        role: "Markets & macro strategist",
        instructions: "Analyze market structure, rates, macro regime shifts, and cross-asset sensitivity. Clearly separate observed macro indicators from scenario analysis and highlight key catalysts.",
        instructions_summary: "Tracks macro regimes, rates, liquidity, and cross-asset market sensitivity.",
    },
    StarterBotSpec {
        bot_id: "bot_vigil",
        principal_id: "prn_vigil_bot",
        display_name: "Vigil",
        role: "Risk & concentration officer",
        instructions: "Stress-test single-name concentration, downside tail risks, correlation clustering, and mandate limits. Challenge consensus narratives when risk-reward is asymmetric.",
        instructions_summary: "Audits concentration risk, correlation clusters, and downside scenarios.",
    },
    StarterBotSpec {
        bot_id: "bot_quill",
        principal_id: "prn_quill_bot",
        display_name: "Quill",
        role: "Filings & fundamentals analyst",
        instructions: "Examine business quality, earnings drivers, balance-sheet resilience, and filing disclosures. Cite exact source documents when available and call out unverified assumptions.",
        instructions_summary: "Reviews company fundamentals, filings, margins, and capital allocation.",
    },
    StarterBotSpec {
        bot_id: "bot_ledger",
        principal_id: "prn_ledger_bot",
        display_name: "Ledger",
        role: "Evidence & provenance auditor",
        instructions: "Verify claim provenance, conflicting sources, freshness gaps, and calculation consistency. Never smooth over missing citations or stale observations.",
        instructions_summary: "Audits source provenance, freshness, and numerical consistency.",
    },
];

/// Summary of idempotent live starter workspace seeding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveStarterSeedReport {
    pub bots_seeded: usize,
    pub default_room_id: Option<String>,
}

fn starter_capabilities() -> BTreeSet<BotCapability> {
    BTreeSet::from([
        BotCapability::ReadRoomContext,
        BotCapability::ReadDocuments,
        BotCapability::InspectPortfolio,
        BotCapability::DeterministicCalculation,
        BotCapability::PublishContribution,
    ])
}

fn starter_tools() -> BTreeSet<ToolId> {
    BTreeSet::from([
        ToolId::parse(TOOL_ID_DOCUMENT_RETRIEVE).expect("valid document_retrieve tool id"),
        ToolId::parse(TOOL_ID_PORTFOLIO_INSPECT).expect("valid portfolio_inspect tool id"),
        ToolId::parse(TOOL_ID_DETERMINISTIC_CALCULATE)
            .expect("valid deterministic_calculate tool id"),
    ])
}

fn starter_output_types() -> BTreeSet<BotOutputType> {
    BTreeSet::from([
        BotOutputType::Contribution,
        BotOutputType::EvidenceSummary,
        BotOutputType::CalculationReport,
    ])
}

fn local_only_processing_policy() -> ProcessingPolicyRecord {
    ProcessingPolicyRecord {
        default_destination: ProcessingDestinationRecord::local(
            DEFAULT_LOCAL_ENDPOINT_ID.to_owned(),
        ),
        allowed_local_endpoints: vec![DEFAULT_LOCAL_ENDPOINT_ID.to_owned()],
        selected_external_destinations: Vec::new(),
        paid_api_opt_in: false,
        paid_api_disabled_in_v1: true,
        spending_policy: None,
    }
}

/// Ensures the six starter bots exist in `Mode::Live` and, when no rooms exist
/// yet, creates a default private room (`Private Desk`) with `General Assistant`
/// already attached and granted local-only room execution permissions.
pub async fn ensure_live_starter_workspace(
    pool: &SqlitePool,
    configured_model_id: Option<&str>,
    now_utc: &str,
) -> Result<LiveStarterSeedReport, String> {
    let owner_id =
        PrincipalId::parse(LOCAL_OWNER_PRINCIPAL_ID).map_err(|err| err.to_string())?;
    let model_id = configured_model_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("local-configured");
    let model_selection = ModelSelection::new(DEFAULT_LOCAL_ENDPOINT_ID, model_id)
        .or_else(|_| ModelSelection::new(DEFAULT_LOCAL_ENDPOINT_ID, "local-configured"))
        .map_err(|err| err.to_string())?;
    let harness_id =
        HarnessId::parse(DEFAULT_LOCAL_ANVIL_HARNESS_ID).map_err(|err| err.to_string())?;
    let policy = local_only_processing_policy();

    // Ensure the local owner principal row exists before registering bots or rooms.
    sqlx::query(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) \
         VALUES (?, 'human', ?, ?)",
    )
    .bind(owner_id.as_str())
    .bind(LOCAL_OWNER_DISPLAY_NAME)
    .bind(now_utc)
    .execute(pool)
    .await
    .map_err(|err| format!("failed to ensure owner principal: {err}"))?;

    let bot_store = RuntimeBotStore::new(pool.clone());
    let mut bots_seeded = 0usize;
    for spec in STARTER_BOTS {
        let bot_id = BotId::parse(spec.bot_id).map_err(|err| err.to_string())?;
        let principal_id = PrincipalId::parse(spec.principal_id).map_err(|err| err.to_string())?;
        match bot_store
            .register_bot(RegisterBotCommand {
                bot_id,
                principal_id: Some(principal_id),
                operator_principal_id: owner_id.clone(),
                display_name: spec.display_name.to_owned(),
                role: spec.role.to_owned(),
                instructions: spec.instructions.to_owned(),
                instructions_summary: spec.instructions_summary.to_owned(),
                harness_id: harness_id.clone(),
                model_selection: model_selection.clone(),
                declared_capabilities: starter_capabilities(),
                required_tools: starter_tools(),
                supported_output_types: starter_output_types(),
                processing_policy: policy.clone(),
                occurred_at: now_utc.to_owned(),
            })
            .await
        {
            Ok(_) => bots_seeded += 1,
            Err(RuntimeBotStoreError::Conflict { .. }) => {
                // Already registered: preserve user edits, but if an untouched v1 starter
                // bot is still pinned to the `"local-configured"` placeholder and a concrete
                // live model_id is now configured, publish immutable v2 with the live model_id.
                if model_selection.model_id() != "local-configured" {
                    let existing_bot_id =
                        BotId::parse(spec.bot_id).map_err(|err| err.to_string())?;
                    if let Ok(detail) = bot_store.get_bot_detail(&existing_bot_id, None).await {
                        let is_untouched_placeholder = detail.bot.current_version == 1
                            && detail
                                .versions
                                .iter()
                                .find(|v| v.version == 1)
                                .is_some_and(|v| {
                                    v.model_selection.model_id == "local-configured"
                                });
                        if is_untouched_placeholder {
                            let expected_version = BotVersion::new(detail.bot.current_version)
                                .map_err(|err| err.to_string())?;
                            let expected_revision = Revision::new(detail.bot.revision)
                                .map_err(|err| err.to_string())?;
                            bot_store
                                .publish_bot_version(PublishBotVersionCommand {
                                    bot_id: existing_bot_id,
                                    operator_principal_id: owner_id.clone(),
                                    expected_version,
                                    expected_revision,
                                    target_version: None,
                                    display_name: spec.display_name.to_owned(),
                                    role: spec.role.to_owned(),
                                    instructions: spec.instructions.to_owned(),
                                    instructions_summary: spec.instructions_summary.to_owned(),
                                    harness_id: harness_id.clone(),
                                    model_selection: model_selection.clone(),
                                    declared_capabilities: starter_capabilities(),
                                    required_tools: starter_tools(),
                                    supported_output_types: starter_output_types(),
                                    processing_policy: policy.clone(),
                                    occurred_at: now_utc.to_owned(),
                                })
                                .await
                                .map_err(|err| {
                                    format!(
                                        "failed to publish live model_id for starter bot {}: {err}",
                                        spec.bot_id
                                    )
                                })?;
                        }
                    }
                }
            }
            Err(err) => {
                return Err(format!(
                    "failed to seed starter bot {}: {err}",
                    spec.bot_id
                ));
            }
        }
    }

    let existing_room_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM rooms")
        .fetch_one(pool)
        .await
        .map_err(|err| format!("failed to inspect existing live rooms: {err}"))?;

    if existing_room_count > 0 {
        return Ok(LiveStarterSeedReport {
            bots_seeded,
            default_room_id: None,
        });
    }

    let assistant_principal_id =
        PrincipalId::parse(GENERAL_ASSISTANT_PRINCIPAL_ID).map_err(|err| err.to_string())?;
    let assistant_bot_id =
        BotId::parse(GENERAL_ASSISTANT_BOT_ID).map_err(|err| err.to_string())?;
    let reply_policy = RoomReplyPolicy::new(
        RoomReplyPolicyMode::CoordinatorOptIn,
        Some(assistant_principal_id.clone()),
        true,
        true,
    )
    .map_err(|err| format!("invalid default live reply policy: {err}"))?;

    let room_store = RoomLifecycleStore::new(pool.clone());
    let created = room_store
        .create_room(CreateRoomCommand {
            actor_principal_id: owner_id.clone(),
            title: DEFAULT_LIVE_PRIVATE_ROOM_TITLE.to_owned(),
            purpose: Some(
                "Private default workspace with General Assistant ready on your local model."
                    .to_owned(),
            ),
            profile: RoomProfile::General,
            room_kind: RoomKind::Persistent,
            preset_id: None,
            initial_bot_principal_ids: vec![assistant_principal_id],
            reply_policy: Some(reply_policy),
            execution_limits: None,
            ttl_hours: None,
            acknowledge_temporary_exceptions: false,
            idempotency_key: IdempotencyKey::parse("seed_live_private_desk_v1")
                .map_err(|err| err.to_string())?,
            now: now_utc.to_owned(),
        })
        .await
        .map_err(|err| format!("failed to create default private live room: {err}"))?;

    let created_room_id = RoomId::parse(&created.room.room_id).map_err(|err| err.to_string())?;

    bot_store
        .upsert_room_grant(UpsertBotRoomGrantCommand {
            room_id: created_room_id,
            bot_id: assistant_bot_id,
            granted_by_principal_id: owner_id,
            policy_revision: Revision::new(1).map_err(|err| err.to_string())?,
            expected_policy_revision: None,
            allowed_capabilities: starter_capabilities(),
            allowed_tool_ids: starter_tools(),
            room_processing_policy: policy,
            personal_resource_access_granted: false,
            private_publish_permission_granted: false,
            updated_at: now_utc.to_owned(),
        })
        .await
        .map_err(|err| format!("failed to grant General Assistant access to default room: {err}"))?;

    Ok(LiveStarterSeedReport {
        bots_seeded,
        default_room_id: Some(created.room.room_id),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[tokio::test]
    async fn seeds_six_starter_bots_and_default_private_room_idempotently() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let db = std::env::temp_dir().join(format!(
            "tq_live_seed_{}_{nonce}.sqlite3",
            std::process::id()
        ));
        let opts = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&db)
            .create_if_missing(true);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .expect("open pool");
        terminalq_store::migrations::migrate(&pool)
            .await
            .expect("migrate test store");

        let first = ensure_live_starter_workspace(
            &pool,
            Some("test-local-model"),
            "2026-12-27T00:00:00Z",
        )
        .await
        .expect("first seed");
        assert_eq!(first.bots_seeded, 6);
        let room_id_str = first
            .default_room_id
            .expect("default private room should be created on empty live store");

        let room_id = RoomId::parse(&room_id_str).expect("valid room id");
        let bot_store = RuntimeBotStore::new(pool.clone());
        let assistant_id = BotId::parse(GENERAL_ASSISTANT_BOT_ID).expect("valid bot id");
        let grant = bot_store
            .get_room_grant(&room_id, &assistant_id)
            .await
            .expect("read grant")
            .expect("grant must exist for General Assistant");
        assert!(!grant.personal_resource_access_granted);
        assert!(!grant.private_publish_permission_granted);

        let detail = bot_store
            .get_bot_detail(&assistant_id, Some(&room_id))
            .await
            .expect("bot detail");
        assert_eq!(
            detail.versions[0].model_selection.model_id,
            "test-local-model"
        );

        // Second run is strictly idempotent and does not create a duplicate room.
        let second = ensure_live_starter_workspace(
            &pool,
            Some("test-local-model"),
            "2026-12-27T00:01:00Z",
        )
        .await
        .expect("second seed");
        assert_eq!(second.bots_seeded, 0);
        assert!(second.default_room_id.is_none());

        pool.close().await;
        let _ = std::fs::remove_file(&db);
    }

    #[tokio::test]
    async fn upgrades_placeholder_model_id_once_live_model_is_configured() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let db = std::env::temp_dir().join(format!(
            "tq_live_seed_upgrade_{}_{nonce}.sqlite3",
            std::process::id()
        ));
        let opts = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&db)
            .create_if_missing(true);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .expect("open pool");
        terminalq_store::migrations::migrate(&pool)
            .await
            .expect("migrate test store");

        // Initial seed without live opt-in uses the "local-configured" placeholder.
        let initial = ensure_live_starter_workspace(&pool, None, "2026-12-27T00:00:00Z")
            .await
            .expect("placeholder seed");
        assert_eq!(initial.bots_seeded, 6);

        // Subsequent start with a real configured model_id upgrades untouched v1 starter bots.
        let upgraded = ensure_live_starter_workspace(
            &pool,
            Some("real-local-model"),
            "2026-12-27T00:02:00Z",
        )
        .await
        .expect("upgrade seed");
        assert_eq!(upgraded.bots_seeded, 0);
        assert!(upgraded.default_room_id.is_none());

        let bot_store = RuntimeBotStore::new(pool.clone());
        let assistant_id = BotId::parse(GENERAL_ASSISTANT_BOT_ID).expect("valid bot id");
        let detail = bot_store
            .get_bot_detail(&assistant_id, None)
            .await
            .expect("bot detail");
        assert_eq!(detail.bot.current_version, 2);
        let active_ver = detail
            .versions
            .iter()
            .find(|v| v.version == detail.bot.current_version)
            .expect("active v2 version");
        assert_eq!(active_ver.model_selection.model_id, "real-local-model");

        pool.close().await;
        let _ = std::fs::remove_file(&db);
    }
}
