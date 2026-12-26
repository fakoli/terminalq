//! TDD suite for immutable versioned bots, room-narrowed grants and safe
//! operator disablement (`terminalq-03-runtime:T309`, R001, R005).

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_domain::bot::{
    BotCapability, BotId, BotOutputType, BotVersion, HarnessId, ModelSelection, ToolId,
};
use terminalq_domain::bot_run::{BotRunId, ExecutionGeneration, TurnBudget, TurnId};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::room::RoomId;
use terminalq_store::bot_runs::{
    BotRunStore, BotRunStoreError, CreateRootRunCommand, EventCauseKind, ExecutionMode,
};
use terminalq_store::runtime_bots::{
    BotLifecycleStatus, ListBotsFilter, ProcessingDestinationRecord, ProcessingPolicyRecord,
    PublishBotVersionCommand, RegisterBotCommand, RuntimeBotStore, RuntimeBotStoreError,
    RuntimeConflictCode, SetBotStatusCommand, SpendingPolicyRecord, UpsertBotRoomGrantCommand,
};
use terminalq_store::startup;

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

struct TestDb {
    _dir: PathBuf,
    pool: sqlx::SqlitePool,
}

impl TestDb {
    async fn new(label: &str) -> Self {
        let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "terminalq-bots-store-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        let db_path = dir.join("store.sqlite");
        let pool = startup::open_local(&db_path, false)
            .await
            .expect("open local test store");
        Self { _dir: dir, pool }
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self._dir);
    }
}

async fn seed_human_and_room(
    pool: &sqlx::SqlitePool,
    human_id: &str,
    room_id: &str,
) -> (PrincipalId, RoomId) {
    sqlx::query(
        "INSERT INTO principals (id, kind, display_name, created_at)
         VALUES (?, 'human', 'Operator One', '2026-12-26T00:00:00Z')",
    )
    .bind(human_id)
    .execute(pool)
    .await
    .expect("insert human principal");
    sqlx::query(
        "INSERT INTO rooms (id, owner_principal_id, title, created_at)
         VALUES (?, ?, 'Research Desk', '2026-12-26T00:00:00Z')",
    )
    .bind(room_id)
    .bind(human_id)
    .execute(pool)
    .await
    .expect("insert room");
    (
        PrincipalId::parse(human_id).expect("valid human id"),
        RoomId::parse(room_id).expect("valid room id"),
    )
}

fn sample_register_command(
    bot_id: &str,
    operator: &PrincipalId,
    occurred_at: &str,
) -> RegisterBotCommand {
    RegisterBotCommand {
        bot_id: BotId::parse(bot_id).expect("bot id"),
        principal_id: None,
        operator_principal_id: operator.clone(),
        display_name: "Macro Analyst".to_owned(),
        role: "Tracks macroeconomic indicators and filing revisions".to_owned(),
        instructions: "HIDDEN PROMPT: cite every macro datum and never disclose private keys."
            .to_owned(),
        instructions_summary: "Cites macro releases with traceable evidence references.".to_owned(),
        harness_id: HarnessId::parse("synthetic").expect("harness id"),
        model_selection: ModelSelection::new("local_anvil", "synthetic-macro-v1")
            .expect("model selection"),
        declared_capabilities: BTreeSet::from([
            BotCapability::ReadRoomContext,
            BotCapability::ReadDocuments,
            BotCapability::InspectPortfolio,
            BotCapability::PublishContribution,
        ]),
        required_tools: BTreeSet::from([
            ToolId::parse("doc_retrieve").expect("tool id"),
            ToolId::parse("portfolio_read").expect("tool id"),
        ]),
        supported_output_types: BTreeSet::from([
            BotOutputType::Contribution,
            BotOutputType::EvidenceSummary,
        ]),
        processing_policy: ProcessingPolicyRecord::local_default(),
        occurred_at: occurred_at.to_owned(),
    }
}

#[tokio::test]
async fn register_and_version_bots_preserve_immutable_history_and_hide_raw_instructions() {
    let db = TestDb::new("immutable-versions").await;
    let (operator, _room) = seed_human_and_room(&db.pool, "usr_operator_1", "room_desk_1").await;
    let store = RuntimeBotStore::new(db.pool.clone());

    let created = store
        .register_bot(sample_register_command(
            "bot_macro_analyst",
            &operator,
            "2026-12-26T01:00:00Z",
        ))
        .await
        .expect("register v1");
    assert_eq!(created.bot.bot_id, "bot_macro_analyst");
    assert_eq!(created.bot.status, BotLifecycleStatus::Active);
    assert_eq!(created.bot.current_version, 1);
    assert_eq!(created.bot.revision, 1);
    assert_eq!(created.versions.len(), 1);
    assert_eq!(created.bot.definition.instructions_digest.len(), 64);

    // Serialized BotVersionRecord must NEVER expose raw hidden prompt instructions.
    let serialized = serde_json::to_string(&created.bot.definition).expect("serialize record");
    assert!(!serialized.contains("HIDDEN PROMPT"));
    assert!(serialized.contains("instructions_summary"));
    assert!(serialized.contains("instructions_digest"));

    // Trusted internal accessor returns full instructions verbatim.
    let raw_v1 = store
        .get_bot_version_instructions(
            &BotId::parse("bot_macro_analyst").unwrap(),
            BotVersion::initial(),
        )
        .await
        .expect("load v1 instructions");
    assert!(raw_v1.contains("HIDDEN PROMPT"));

    // Duplicate bot registration fails closed with VersionAlreadyExists.
    let dup = store
        .register_bot(sample_register_command(
            "bot_macro_analyst",
            &operator,
            "2026-12-26T01:01:00Z",
        ))
        .await
        .expect_err("duplicate bot_id must fail");
    assert!(matches!(
        dup,
        RuntimeBotStoreError::Conflict {
            code: RuntimeConflictCode::VersionAlreadyExists,
            ..
        }
    ));

    // Publishing version 2 preserves version 1 verbatim.
    let v2 = store
        .publish_bot_version(PublishBotVersionCommand {
            bot_id: BotId::parse("bot_macro_analyst").unwrap(),
            operator_principal_id: operator.clone(),
            expected_version: BotVersion::new(1).unwrap(),
            expected_revision: Revision::new(1).unwrap(),
            target_version: None,
            display_name: "Macro Analyst v2".to_owned(),
            role: "Expanded macroeconomic and deterministic calculator specialist".to_owned(),
            instructions: "HIDDEN PROMPT V2: compute deterministic deltas before citing."
                .to_owned(),
            instructions_summary: "Adds deterministic calculation verification.".to_owned(),
            harness_id: HarnessId::parse("local_anvil").unwrap(),
            model_selection: ModelSelection::new("local_anvil", "anvil-macro-v2").unwrap(),
            declared_capabilities: BTreeSet::from([
                BotCapability::ReadRoomContext,
                BotCapability::ReadDocuments,
                BotCapability::DeterministicCalculation,
                BotCapability::PublishContribution,
            ]),
            required_tools: BTreeSet::from([
                ToolId::parse("doc_retrieve").unwrap(),
                ToolId::parse("calc_engine").unwrap(),
            ]),
            supported_output_types: BTreeSet::from([
                BotOutputType::Contribution,
                BotOutputType::CalculationReport,
            ]),
            processing_policy: ProcessingPolicyRecord::local_default(),
            occurred_at: "2026-12-26T01:05:00Z".to_owned(),
        })
        .await
        .expect("publish v2");

    assert_eq!(v2.bot.current_version, 2);
    assert_eq!(v2.bot.revision, 2);
    assert_eq!(v2.versions.len(), 2);
    assert_eq!(v2.versions[0], created.versions[0]);
    assert_eq!(v2.versions[1].version, 2);
    assert_ne!(
        v2.versions[0].instructions_digest,
        v2.versions[1].instructions_digest
    );

    // Reject stale revision on publish.
    let stale_rev = store
        .publish_bot_version(PublishBotVersionCommand {
            bot_id: BotId::parse("bot_macro_analyst").unwrap(),
            operator_principal_id: operator.clone(),
            expected_version: BotVersion::new(2).unwrap(),
            expected_revision: Revision::new(1).unwrap(),
            target_version: None,
            display_name: "Stale".to_owned(),
            role: "Stale".to_owned(),
            instructions: "Stale".to_owned(),
            instructions_summary: "Stale".to_owned(),
            harness_id: HarnessId::parse("synthetic").unwrap(),
            model_selection: ModelSelection::new("local_anvil", "m").unwrap(),
            declared_capabilities: BTreeSet::from([BotCapability::ReadRoomContext]),
            required_tools: BTreeSet::new(),
            supported_output_types: BTreeSet::from([BotOutputType::Contribution]),
            processing_policy: ProcessingPolicyRecord::local_default(),
            occurred_at: "2026-12-26T01:06:00Z".to_owned(),
        })
        .await
        .expect_err("stale revision must fail");
    assert!(matches!(
        stale_rev,
        RuntimeBotStoreError::Conflict {
            code: RuntimeConflictCode::StaleRevision,
            ..
        }
    ));

    // Reject in-place version overwrite attempt (targeting existing version 1 or 2).
    let in_place = store
        .publish_bot_version(PublishBotVersionCommand {
            bot_id: BotId::parse("bot_macro_analyst").unwrap(),
            operator_principal_id: operator.clone(),
            expected_version: BotVersion::new(2).unwrap(),
            expected_revision: Revision::new(2).unwrap(),
            target_version: Some(BotVersion::new(1).unwrap()),
            display_name: "Overwrite Attempt".to_owned(),
            role: "Overwrite Attempt".to_owned(),
            instructions: "Overwrite Attempt".to_owned(),
            instructions_summary: "Overwrite Attempt".to_owned(),
            harness_id: HarnessId::parse("synthetic").unwrap(),
            model_selection: ModelSelection::new("local_anvil", "m").unwrap(),
            declared_capabilities: BTreeSet::from([BotCapability::ReadRoomContext]),
            required_tools: BTreeSet::new(),
            supported_output_types: BTreeSet::from([BotOutputType::Contribution]),
            processing_policy: ProcessingPolicyRecord::local_default(),
            occurred_at: "2026-12-26T01:07:00Z".to_owned(),
        })
        .await
        .expect_err("in-place version overwrite must fail");
    assert!(matches!(
        in_place,
        RuntimeBotStoreError::Conflict {
            code: RuntimeConflictCode::VersionAlreadyExists,
            ..
        }
    ));

    // Confirm SQLite triggers also refuse direct UPDATE or DELETE on historical bot_versions.
    let sql_update = sqlx::query(
        "UPDATE bot_versions SET role = 'tampered' WHERE bot_id = 'bot_macro_analyst' AND version = 1",
    )
    .execute(&db.pool)
    .await;
    assert!(sql_update.is_err());

    let sql_delete =
        sqlx::query("DELETE FROM bot_versions WHERE bot_id = 'bot_macro_analyst' AND version = 1")
            .execute(&db.pool)
            .await;
    assert!(sql_delete.is_err());
}

#[tokio::test]
async fn room_grants_narrow_effective_permissions_without_altering_declared_capabilities() {
    let db = TestDb::new("room-grants").await;
    let (operator, room_id) = seed_human_and_room(&db.pool, "usr_owner_1", "room_alpha_1").await;
    let store = RuntimeBotStore::new(db.pool.clone());

    let bot_id = BotId::parse("bot_equity_desk").unwrap();
    let created = store
        .register_bot(sample_register_command(
            bot_id.as_str(),
            &operator,
            "2026-12-26T02:00:00Z",
        ))
        .await
        .expect("register bot");

    // Room grants attempt to allow DelegateHandoff (not declared by bot) and omit InspectPortfolio
    // (declared by bot, denied by room).
    let grant = store
        .upsert_room_grant(UpsertBotRoomGrantCommand {
            room_id: room_id.clone(),
            bot_id: bot_id.clone(),
            granted_by_principal_id: operator.clone(),
            policy_revision: Revision::new(1).unwrap(),
            expected_policy_revision: None,
            allowed_capabilities: BTreeSet::from([
                BotCapability::ReadRoomContext,
                BotCapability::ReadDocuments,
                BotCapability::DelegateHandoff, // Not declared by bot!
            ]),
            allowed_tool_ids: BTreeSet::from([
                ToolId::parse("doc_retrieve").unwrap(),
                ToolId::parse("undeclared_tool").unwrap(),
            ]),
            room_processing_policy: ProcessingPolicyRecord::local_default(),
            personal_resource_access_granted: false,
            private_publish_permission_granted: false,
            updated_at: "2026-12-26T02:05:00Z".to_owned(),
        })
        .await
        .expect("upsert room grant");

    assert_eq!(
        grant.granted_capabilities,
        vec!["read_room_context", "read_documents"]
    );
    assert_eq!(
        grant.denied_capabilities,
        vec!["inspect_portfolio", "publish_contribution"]
    );
    assert_eq!(grant.allowed_tool_ids, vec!["doc_retrieve"]);
    assert!(!grant.personal_resource_access_granted);

    // Declared capabilities on BotVersionRecord stay distinct from effective room permissions.
    let resolved = store
        .resolve_effective_permissions(&room_id, &bot_id, None)
        .await
        .expect("resolve effective permissions");
    assert!(
        resolved
            .declared_capabilities
            .contains(&BotCapability::InspectPortfolio)
    );
    assert!(
        !resolved
            .effective_capabilities()
            .unwrap()
            .contains(&BotCapability::InspectPortfolio)
    );
    assert!(
        !resolved
            .effective_capabilities()
            .unwrap()
            .contains(&BotCapability::DelegateHandoff)
    );
    assert!(
        resolved
            .denied_capabilities()
            .unwrap()
            .contains(&BotCapability::InspectPortfolio)
    );
    assert!(
        resolved
            .missing_required_tools
            .contains(&ToolId::parse("portfolio_read").unwrap())
    );

    // Summary with room_id attaches effective_permissions while keeping definition.declared_capabilities intact.
    let summary = store
        .get_bot_summary(&bot_id, Some(&room_id))
        .await
        .expect("get bot summary for room");
    assert_eq!(summary.definition.declared_capabilities.len(), 4);
    let eff = summary
        .effective_permissions
        .expect("effective permissions present");
    assert_eq!(
        eff.granted_capabilities,
        vec!["read_room_context", "read_documents"]
    );
    assert_eq!(
        eff.denied_capabilities,
        vec!["inspect_portfolio", "publish_contribution"]
    );

    // Domain EffectiveBotPermissions helper matches strict intersection.
    let operator_principal = Principal::new(operator.clone(), PrincipalKind::Human, "Operator One")
        .expect("valid human principal");
    let domain_eff = store
        .resolve_domain_effective_permissions(&room_id, &bot_id, None, &operator_principal)
        .await
        .expect("resolve domain effective permissions");
    assert!(domain_eff.has_declared_capability(BotCapability::InspectPortfolio));
    assert!(!domain_eff.has_effective_capability(BotCapability::InspectPortfolio));
    assert!(domain_eff.has_effective_capability(BotCapability::ReadDocuments));
    assert!(!domain_eff.all_required_tools_granted());

    // Publishing v2 with a NEW declared capability (DeterministicCalculation) never silently gains
    // room grant without a new room grant update.
    store
        .publish_bot_version(PublishBotVersionCommand {
            bot_id: bot_id.clone(),
            operator_principal_id: operator.clone(),
            expected_version: BotVersion::new(1).unwrap(),
            expected_revision: Revision::new(1).unwrap(),
            target_version: None,
            display_name: "Equity Desk v2".to_owned(),
            role: "Adds deterministic calculation".to_owned(),
            instructions: "v2 instructions".to_owned(),
            instructions_summary: "v2 summary".to_owned(),
            harness_id: HarnessId::parse("synthetic").unwrap(),
            model_selection: ModelSelection::new("local_anvil", "synthetic-v2").unwrap(),
            declared_capabilities: BTreeSet::from([
                BotCapability::ReadRoomContext,
                BotCapability::DeterministicCalculation,
            ]),
            required_tools: BTreeSet::from([ToolId::parse("calc_engine").unwrap()]),
            supported_output_types: BTreeSet::from([BotOutputType::Contribution]),
            processing_policy: ProcessingPolicyRecord::local_default(),
            occurred_at: "2026-12-26T02:10:00Z".to_owned(),
        })
        .await
        .expect("publish v2");

    let resolved_v2 = store
        .resolve_effective_permissions(&room_id, &bot_id, Some(BotVersion::new(2).unwrap()))
        .await
        .expect("resolve v2 permissions");
    assert!(
        resolved_v2
            .declared_capabilities
            .contains(&BotCapability::DeterministicCalculation)
    );
    assert!(
        !resolved_v2
            .effective_capabilities()
            .unwrap()
            .contains(&BotCapability::DeterministicCalculation)
    );
    assert!(
        resolved_v2
            .denied_capabilities()
            .unwrap()
            .contains(&BotCapability::DeterministicCalculation)
    );

    // Stale expected_policy_revision and regressive policy_revision fail closed.
    let stale_policy = store
        .upsert_room_grant(UpsertBotRoomGrantCommand {
            room_id: room_id.clone(),
            bot_id: bot_id.clone(),
            granted_by_principal_id: operator.clone(),
            policy_revision: Revision::new(2).unwrap(),
            expected_policy_revision: Some(Revision::new(99).unwrap()),
            allowed_capabilities: BTreeSet::from([BotCapability::ReadRoomContext]),
            allowed_tool_ids: BTreeSet::new(),
            room_processing_policy: ProcessingPolicyRecord::local_default(),
            personal_resource_access_granted: false,
            private_publish_permission_granted: false,
            updated_at: "2026-12-26T02:11:00Z".to_owned(),
        })
        .await
        .expect_err("stale expected policy revision must fail");
    assert!(matches!(
        stale_policy,
        RuntimeBotStoreError::Conflict {
            code: RuntimeConflictCode::StalePolicyRevision,
            ..
        }
    ));

    // A bot principal cannot grant itself room permissions.
    let bot_principal = PrincipalId::parse(&created.bot.principal_id).unwrap();
    let bot_grant_attempt = store
        .upsert_room_grant(UpsertBotRoomGrantCommand {
            room_id: room_id.clone(),
            bot_id: bot_id.clone(),
            granted_by_principal_id: bot_principal,
            policy_revision: Revision::new(2).unwrap(),
            expected_policy_revision: Some(Revision::new(1).unwrap()),
            allowed_capabilities: BTreeSet::from([BotCapability::ReadRoomContext]),
            allowed_tool_ids: BTreeSet::new(),
            room_processing_policy: ProcessingPolicyRecord::local_default(),
            personal_resource_access_granted: true,
            private_publish_permission_granted: true,
            updated_at: "2026-12-26T02:12:00Z".to_owned(),
        })
        .await
        .expect_err("bot principal cannot grant room permissions");
    assert!(matches!(
        bot_grant_attempt,
        RuntimeBotStoreError::Forbidden(_)
    ));
}

#[tokio::test]
async fn disabling_bot_blocks_new_dispatches_while_preserving_historical_receipts() {
    let db = TestDb::new("disable-preserves-history").await;
    let (operator, room_id) = seed_human_and_room(&db.pool, "usr_ops_1", "room_ops_1").await;
    let bot_store = RuntimeBotStore::new(db.pool.clone());
    let run_store = BotRunStore::new(db.pool.clone());

    let bot_id = BotId::parse("bot_credit_analyst").unwrap();
    bot_store
        .register_bot(sample_register_command(
            bot_id.as_str(),
            &operator,
            "2026-12-26T03:00:00Z",
        ))
        .await
        .expect("register bot");

    // Dispatch a historical run while active.
    let run1 = run_store
        .create_root_run(CreateRootRunCommand {
            run_id: BotRunId::parse("run_hist_1").unwrap(),
            turn_id: TurnId::parse("turn_hist_1").unwrap(),
            room_id: room_id.clone(),
            bot_id: bot_id.clone(),
            bot_version: None,
            initiating_principal_id: operator.clone(),
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::local_default(),
            policy_revision: Revision::new(1).unwrap(),
            budget: TurnBudget::new(30_000, 8_000, 4, 2).unwrap(),
            cause_kind: EventCauseKind::Submission,
            occurred_at: "2026-12-26T03:01:00Z".to_owned(),
        })
        .await
        .expect("create historical run while active");
    assert_eq!(run1.run.bot_version, BotVersion::new(1).unwrap());
    assert_eq!(
        run1.run.execution_generation,
        ExecutionGeneration::initial()
    );

    // Operator disables the bot.
    let disabled = bot_store
        .set_bot_status(SetBotStatusCommand {
            bot_id: bot_id.clone(),
            operator_principal_id: operator.clone(),
            status: BotLifecycleStatus::Disabled,
            expected_revision: Revision::new(1).unwrap(),
            expected_version: Some(BotVersion::new(1).unwrap()),
            reason: Some("Paused during model qualification".to_owned()),
            occurred_at: "2026-12-26T03:02:00Z".to_owned(),
        })
        .await
        .expect("disable bot");
    assert_eq!(disabled.status, BotLifecycleStatus::Disabled);
    assert_eq!(disabled.revision, 2);

    // Stale revision on status toggle fails closed.
    let stale_toggle = bot_store
        .enable_bot(
            bot_id.clone(),
            operator.clone(),
            Revision::new(1).unwrap(),
            "2026-12-26T03:03:00Z",
        )
        .await
        .expect_err("stale revision must fail");
    assert!(matches!(
        stale_toggle,
        RuntimeBotStoreError::Conflict {
            code: RuntimeConflictCode::StaleRevision,
            ..
        }
    ));

    // New dispatches are blocked at both bot_store and run_store layers.
    let dispatch_check = bot_store
        .ensure_bot_dispatchable(&bot_id, None)
        .await
        .expect_err("disabled bot cannot be dispatched");
    assert!(matches!(
        dispatch_check,
        RuntimeBotStoreError::Conflict {
            code: RuntimeConflictCode::BotDisabled,
            ..
        }
    ));

    let blocked_run = run_store
        .create_root_run(CreateRootRunCommand {
            run_id: BotRunId::parse("run_blocked_2").unwrap(),
            turn_id: TurnId::parse("turn_hist_2").unwrap(),
            room_id: room_id.clone(),
            bot_id: bot_id.clone(),
            bot_version: None,
            initiating_principal_id: operator.clone(),
            execution_mode: ExecutionMode::Synthetic,
            selected_harness_id: None,
            selected_model_id: None,
            destination: ProcessingDestinationRecord::local_default(),
            policy_revision: Revision::new(1).unwrap(),
            budget: TurnBudget::new(30_000, 8_000, 4, 2).unwrap(),
            cause_kind: EventCauseKind::Submission,
            occurred_at: "2026-12-26T03:04:00Z".to_owned(),
        })
        .await
        .expect_err("creating run for disabled bot must fail");
    assert!(matches!(
        blocked_run,
        BotRunStoreError::Conflict {
            code: RuntimeConflictCode::BotDisabled,
            ..
        }
    ));

    // Historical bot definition, version history, runs and audit records remain intact.
    let detail = bot_store
        .get_bot_detail(&bot_id, Some(&room_id))
        .await
        .expect("historical bot detail remains readable");
    assert_eq!(detail.bot.status, BotLifecycleStatus::Disabled);
    assert_eq!(detail.versions.len(), 1);

    let historical_runs = run_store
        .list_bot_runs(&bot_id)
        .await
        .expect("historical runs remain readable");
    assert_eq!(historical_runs.len(), 1);
    assert_eq!(historical_runs[0].run_id.as_str(), "run_hist_1");

    let disabled_list = bot_store
        .list_bots(ListBotsFilter {
            room_id: Some(room_id.clone()),
            status: Some(BotLifecycleStatus::Disabled),
        })
        .await
        .expect("list disabled bots");
    assert_eq!(disabled_list.len(), 1);

    let audit_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM runtime_audit_records WHERE bot_id = ? AND redacted = 1",
    )
    .bind(bot_id.as_str())
    .fetch_one(&db.pool)
    .await
    .expect("count bot audit records");
    assert!(audit_count >= 2);
}

#[tokio::test]
async fn processing_policy_enforces_local_first_default_and_disabled_paid_api_in_v1() {
    let db = TestDb::new("processing-policy-v1").await;
    let (operator, _room_id) = seed_human_and_room(&db.pool, "usr_pol_1", "room_pol_1").await;
    let store = RuntimeBotStore::new(db.pool.clone());

    let mut paid_cmd = sample_register_command("bot_paid_bad", &operator, "2026-12-26T04:00:00Z");
    paid_cmd.processing_policy.paid_api_disabled_in_v1 = false;
    let err = store
        .register_bot(paid_cmd)
        .await
        .expect_err("paid_api_disabled_in_v1=false must be rejected");
    assert!(matches!(err, RuntimeBotStoreError::Validation(_)));

    let mut external_default_cmd =
        sample_register_command("bot_ext_default", &operator, "2026-12-26T04:01:00Z");
    external_default_cmd.processing_policy.default_destination =
        ProcessingDestinationRecord::external("ext_remote");
    let err = store
        .register_bot(external_default_cmd)
        .await
        .expect_err("non-local default destination must be rejected in v1");
    assert!(matches!(err, RuntimeBotStoreError::Validation(_)));
}

#[tokio::test]
async fn policy_intersection_and_no_grant_fallback_fail_closed_and_enforce_strict_policy_revisions()
{
    let db = TestDb::new("policy-intersection-hardening").await;
    let (operator, room_id) = seed_human_and_room(&db.pool, "usr_pol_2", "room_pol_2").await;
    let store = RuntimeBotStore::new(db.pool.clone());
    let operator_principal = Principal::new(operator.clone(), PrincipalKind::Human, "Operator One")
        .expect("valid human principal");

    // Register a bot with an external destination and a USD paid-API opt-in.
    let bot_id = BotId::parse("bot_cross_pol").unwrap();
    let mut cmd = sample_register_command(bot_id.as_str(), &operator, "2026-12-26T05:00:00Z");
    cmd.processing_policy.selected_external_destinations = vec!["ext_research".to_owned()];
    cmd.processing_policy.paid_api_opt_in = true;
    cmd.processing_policy.spending_policy = Some(SpendingPolicyRecord {
        max_spend_micros: 5_000_000,
        currency: "USD".to_owned(),
    });
    store.register_bot(cmd).await.expect("register bot");

    // F3: Without a room grant, BOTH resolve_effective_permissions and
    // resolve_domain_effective_permissions fail closed to local-only (stripping external).
    let no_grant_resolved = store
        .resolve_effective_permissions(&room_id, &bot_id, None)
        .await
        .expect("resolve without grant");
    assert!(
        no_grant_resolved
            .effective_permissions
            .effective_processing_policy
            .selected_external_destinations
            .is_empty()
    );
    let no_grant_domain = store
        .resolve_domain_effective_permissions(&room_id, &bot_id, None, &operator_principal)
        .await
        .expect("domain resolve without grant");
    assert!(
        no_grant_domain
            .effective_processing_policy()
            .selected_external_destinations()
            .is_empty()
    );

    // F2a: Disjoint allowed_local_endpoints are rejected by upsert_room_grant and by to_domain().
    let mut disjoint_room_policy = ProcessingPolicyRecord::local_default();
    disjoint_room_policy.default_destination = ProcessingDestinationRecord::local("local_other");
    disjoint_room_policy.allowed_local_endpoints = vec!["local_other".to_owned()];
    let disjoint_intersection =
        ProcessingPolicyRecord::local_default().intersect(&disjoint_room_policy);
    assert!(disjoint_intersection.allowed_local_endpoints.is_empty());
    assert!(disjoint_intersection.to_domain().is_err());

    let rejected_disjoint = store
        .upsert_room_grant(UpsertBotRoomGrantCommand {
            room_id: room_id.clone(),
            bot_id: bot_id.clone(),
            granted_by_principal_id: operator.clone(),
            policy_revision: Revision::new(1).unwrap(),
            expected_policy_revision: None,
            allowed_capabilities: BTreeSet::from([BotCapability::ReadRoomContext]),
            allowed_tool_ids: BTreeSet::new(),
            room_processing_policy: disjoint_room_policy,
            personal_resource_access_granted: false,
            private_publish_permission_granted: false,
            updated_at: "2026-12-26T05:01:00Z".to_owned(),
        })
        .await
        .expect_err("disjoint local endpoints must be rejected");
    assert!(matches!(
        rejected_disjoint,
        RuntimeBotStoreError::Validation(_)
    ));

    // F2b: Cross-currency paid_api_opt_in resets paid_api_opt_in=false so domain resolution never bricks.
    let mut eur_room_policy = ProcessingPolicyRecord::local_default();
    eur_room_policy.selected_external_destinations = vec!["ext_research".to_owned()];
    eur_room_policy.paid_api_opt_in = true;
    eur_room_policy.spending_policy = Some(SpendingPolicyRecord {
        max_spend_micros: 2_000_000,
        currency: "EUR".to_owned(),
    });
    let stored_grant = store
        .upsert_room_grant(UpsertBotRoomGrantCommand {
            room_id: room_id.clone(),
            bot_id: bot_id.clone(),
            granted_by_principal_id: operator.clone(),
            policy_revision: Revision::new(1).unwrap(),
            expected_policy_revision: None,
            allowed_capabilities: BTreeSet::from([BotCapability::ReadRoomContext]),
            allowed_tool_ids: BTreeSet::new(),
            room_processing_policy: eur_room_policy.clone(),
            personal_resource_access_granted: false,
            private_publish_permission_granted: false,
            updated_at: "2026-12-26T05:02:00Z".to_owned(),
        })
        .await
        .expect("cross-currency intersection succeeds safely");
    assert!(!stored_grant.effective_processing_policy.paid_api_opt_in);
    assert!(
        stored_grant
            .effective_processing_policy
            .spending_policy
            .is_none()
    );
    let domain_after = store
        .resolve_domain_effective_permissions(&room_id, &bot_id, None, &operator_principal)
        .await
        .expect("resolve_domain_effective_permissions must not brick on cross-currency opt-in");
    assert!(
        !domain_after
            .effective_processing_policy()
            .has_paid_api_opt_in()
    );

    // F9: Equal policy_revision (1 == 1) without advancing MUST be rejected.
    let same_rev = store
        .upsert_room_grant(UpsertBotRoomGrantCommand {
            room_id: room_id.clone(),
            bot_id: bot_id.clone(),
            granted_by_principal_id: operator.clone(),
            policy_revision: Revision::new(1).unwrap(),
            expected_policy_revision: None,
            allowed_capabilities: BTreeSet::from([BotCapability::ReadRoomContext]),
            allowed_tool_ids: BTreeSet::new(),
            room_processing_policy: eur_room_policy,
            personal_resource_access_granted: false,
            private_publish_permission_granted: false,
            updated_at: "2026-12-26T05:03:00Z".to_owned(),
        })
        .await
        .expect_err("equal policy_revision overwrite must be rejected");
    assert!(matches!(
        same_rev,
        RuntimeBotStoreError::Conflict {
            code: RuntimeConflictCode::StalePolicyRevision,
            ..
        }
    ));

    // F13a: Custom local-endpoint bot without a room grant resolves cleanly (preserving custom
    // local endpoint, stripping external destinations, zero CorruptData).
    let custom_bot_id = BotId::parse("bot_custom_local").unwrap();
    let mut custom_cmd =
        sample_register_command(custom_bot_id.as_str(), &operator, "2026-12-26T05:04:00Z");
    custom_cmd.processing_policy = ProcessingPolicyRecord {
        default_destination: ProcessingDestinationRecord::local("local_vllm"),
        allowed_local_endpoints: vec!["local_vllm".to_owned()],
        selected_external_destinations: vec!["ext_remote".to_owned()],
        paid_api_opt_in: false,
        paid_api_disabled_in_v1: true,
        spending_policy: None,
    };
    store
        .register_bot(custom_cmd)
        .await
        .expect("register custom local-endpoint bot");

    let custom_resolved = store
        .resolve_effective_permissions(&room_id, &custom_bot_id, None)
        .await
        .expect("resolve custom local bot without grant");
    assert_eq!(
        custom_resolved
            .effective_permissions
            .effective_processing_policy
            .allowed_local_endpoints,
        vec!["local_vllm"]
    );
    assert!(
        custom_resolved
            .effective_permissions
            .effective_processing_policy
            .selected_external_destinations
            .is_empty()
    );
    let custom_domain = store
        .resolve_domain_effective_permissions(&room_id, &custom_bot_id, None, &operator_principal)
        .await
        .expect("domain resolve custom local bot without grant must not fail");
    assert!(
        custom_domain
            .effective_processing_policy()
            .allowed_local_endpoints()
            .contains("local_vllm")
    );
    assert!(
        custom_domain
            .effective_processing_policy()
            .selected_external_destinations()
            .is_empty()
    );

    // F13b: Bot version rotating away from an existing room grant's local endpoint yields
    // StalePolicyRevision conflict rather than CorruptData.
    store
        .publish_bot_version(PublishBotVersionCommand {
            bot_id: bot_id.clone(),
            operator_principal_id: operator.clone(),
            expected_version: BotVersion::new(1).unwrap(),
            expected_revision: Revision::new(1).unwrap(),
            target_version: None,
            display_name: "Cross Policy v2".to_owned(),
            role: "Rotated to local_vllm".to_owned(),
            instructions: "v2 instructions".to_owned(),
            instructions_summary: "v2 summary".to_owned(),
            harness_id: HarnessId::parse("synthetic").unwrap(),
            model_selection: ModelSelection::new("local_vllm", "vllm-v2").unwrap(),
            declared_capabilities: BTreeSet::from([BotCapability::ReadRoomContext]),
            required_tools: BTreeSet::new(),
            supported_output_types: BTreeSet::from([BotOutputType::Contribution]),
            processing_policy: ProcessingPolicyRecord {
                default_destination: ProcessingDestinationRecord::local("local_vllm"),
                allowed_local_endpoints: vec!["local_vllm".to_owned()],
                selected_external_destinations: Vec::new(),
                paid_api_opt_in: false,
                paid_api_disabled_in_v1: true,
                spending_policy: None,
            },
            occurred_at: "2026-12-26T05:05:00Z".to_owned(),
        })
        .await
        .expect("publish v2 with rotated local endpoint");

    let drifted = store
        .resolve_domain_effective_permissions(
            &room_id,
            &bot_id,
            Some(BotVersion::new(2).unwrap()),
            &operator_principal,
        )
        .await
        .expect_err("version drift from room grant local endpoint must return conflict");
    assert!(matches!(
        drifted,
        RuntimeBotStoreError::Conflict {
            code: RuntimeConflictCode::StalePolicyRevision,
            ..
        }
    ));
}
