//! Durable store TDD tests for read-versus-disclosure authorization,
//! room privacy policies, temporary-room promotion confirmations and
//! PRD-4 SSE event contract registration (`terminalq-04-memory-services:T405`).

#![forbid(unsafe_code)]

use sqlx::SqlitePool;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_domain::bot::BotId;
use terminalq_domain::bot_run::BotRunId;
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::{EventId, IdempotencyKey, Revision};
use terminalq_domain::policy::{
    BotActionAttribution, CallerIdentity, CallerResolutionInput, OperationKind, PolicyDenialReason,
    PolicyMode, PolicyService, PrincipalRole, ProtectedSurface, ResolvedCaller,
};
use terminalq_domain::room::RoomId;
use terminalq_domain::room_policy::RoomKind;
use terminalq_store::disclosures::{
    AtomicPromotionRequest, CreateDisclosureProposalRequest, DecideDisclosureRequest,
    DisclosureAudienceScope, DisclosureDecisionKind, DisclosureStatus, DisclosureStore,
    DisclosureStoreError, ListDisclosuresFilter, MemoryCaptureMode, PRIVACY_DURABLE_EVENT_TYPES,
    PromotionRetentionPolicy, RecordPromotionConfirmationRequest, ReviseDisclosureProposalRequest,
    UpdateRoomPrivacyPolicyRequest, compute_content_sha256, default_temporary_room_privacy_rules,
};
use terminalq_store::room_lifecycle::{CreateRoomCommand, RoomLifecycleStore, RoomProfile};
use terminalq_store::service_bindings::{
    ConnectServiceBindingRequest, PrivacyConflictCode, ProcessingDestinationWire,
    RevokeServiceBindingRequest, ServiceBindingStore, ServiceProviderKind, VaultStatus,
};
use terminalq_store::startup;
use terminalq_store::tx::NewEvent;

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TestEnv {
    pool: SqlitePool,
    service_store: ServiceBindingStore,
    disclosure_store: DisclosureStore,
    room_store: RoomLifecycleStore,
    root: PathBuf,
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn setup(label: &str) -> TestEnv {
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-disclosures-tdd-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create test root");
    let db_path = root.join("store.sqlite3");
    let pool = startup::open_local(&db_path, false)
        .await
        .expect("open v6 store");

    sqlx::raw_sql(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) VALUES
             ('prn_owner_human', 'human', 'Demo Owner', '2026-01-10T09:00:00Z'),
             ('prn_other_human', 'human', 'Other Member', '2026-01-10T09:00:00Z'),
             ('bot_vigil', 'bot', 'VIGIL', '2026-01-10T09:00:00Z'),
             ('bot_quill', 'bot', 'QUILL', '2026-01-10T09:00:00Z');",
    )
    .execute(&pool)
    .await
    .expect("seed principals");

    let service_store = ServiceBindingStore::new(pool.clone(), PolicyMode::Synthetic);
    let disclosure_store = DisclosureStore::new(pool.clone(), PolicyMode::Synthetic);
    let room_store = RoomLifecycleStore::new(pool.clone());

    TestEnv {
        pool,
        service_store,
        disclosure_store,
        room_store,
        root,
    }
}

fn human_caller(id: &str, role: PrincipalRole) -> ResolvedCaller {
    let policy = PolicyService::new(PolicyMode::Synthetic);
    let principal =
        Principal::new(PrincipalId::parse(id).unwrap(), PrincipalKind::Human, id).unwrap();
    let identity = CallerIdentity::authenticated_human(principal, "ses_test_01", role).unwrap();
    policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(identity),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Rest,
            operation: OperationKind::Write,
            policy_revision: Revision::new(1).unwrap(),
            timestamp_epoch_ms: 1_768_487_400_000,
        })
        .expect("resolve human caller")
        .0
}

fn bot_caller(bot_id: &str, owner_id: &str, room_id: &str, run_id: &str) -> ResolvedCaller {
    let policy = PolicyService::new(PolicyMode::Synthetic);
    let bot_principal = Principal::new(
        PrincipalId::parse(bot_id).unwrap(),
        PrincipalKind::Bot,
        bot_id,
    )
    .unwrap();
    let owner_principal = Principal::new(
        PrincipalId::parse(owner_id).unwrap(),
        PrincipalKind::Human,
        owner_id,
    )
    .unwrap();
    let attr = BotActionAttribution::new(
        bot_principal,
        BotId::parse(bot_id).unwrap(),
        owner_principal,
        "ses_owner_01",
        PrincipalRole::Owner,
        RoomId::parse(room_id).unwrap(),
        BotRunId::parse(run_id).unwrap(),
    )
    .expect("valid bot attribution");
    policy
        .resolve_caller(CallerResolutionInput {
            authenticated_session: Some(CallerIdentity::Bot(attr)),
            client_supplied_principal_ids: &[],
            surface: ProtectedSurface::Rest,
            operation: OperationKind::Write,
            policy_revision: Revision::new(1).unwrap(),
            timestamp_epoch_ms: 1_768_487_400_000,
        })
        .expect("resolve bot caller")
        .0
}

async fn create_room(env: &TestEnv, kind: RoomKind, key: &str, now: &str) -> RoomId {
    let detail = env
        .room_store
        .create_room(CreateRoomCommand {
            actor_principal_id: PrincipalId::parse("prn_owner_human").unwrap(),
            title: if kind == RoomKind::Temporary {
                "Temp Privacy Room".to_owned()
            } else {
                "Persistent Desk Room".to_owned()
            },
            purpose: Some("TDD privacy room".to_owned()),
            profile: RoomProfile::General,
            room_kind: kind,
            preset_id: None,
            initial_bot_principal_ids: Vec::new(),
            reply_policy: None,
            execution_limits: None,
            ttl_hours: if kind == RoomKind::Temporary {
                Some(24)
            } else {
                None
            },
            acknowledge_temporary_exceptions: kind == RoomKind::Temporary,
            idempotency_key: IdempotencyKey::parse(key).unwrap(),
            now: now.to_owned(),
        })
        .await
        .expect("create room");
    RoomId::parse(detail.room.room_id).unwrap()
}

#[tokio::test]
async fn vigil_private_analysis_stays_owner_only_until_bound_owner_approval_and_blocks_bot_self_approval()
 {
    let env = setup("vigil-read-vs-disclosure").await;
    let now = "2026-01-15T14:00:00Z";
    let room_id = create_room(&env, RoomKind::Persistent, "room-create-0001", now).await;
    let owner = human_caller("prn_owner_human", PrincipalRole::Owner);
    let other = human_caller("prn_other_human", PrincipalRole::Member);
    let vigil = bot_caller(
        "bot_vigil",
        "prn_owner_human",
        room_id.as_str(),
        "run_vigil_01",
    );

    let binding = env
        .service_store
        .connect(
            &owner,
            ConnectServiceBindingRequest {
                binding_id: "bnd_portfolio_vigil".to_owned(),
                provider: ServiceProviderKind::Portfolio,
                account_ref: "acct-core-01".to_owned(),
                account_label: "Core Portfolio (RO)".to_owned(),
                granted_scopes: vec!["portfolio:read".to_owned()],
                vault_ref: "vlt_portfolio_01".to_owned(),
                vault_status: VaultStatus::Available,
                processing_policy: None,
                expires_at: None,
                now: now.to_owned(),
                timestamp_epoch_ms: 1_768_487_400_000,
            },
        )
        .await
        .expect("connect portfolio binding");

    // VIGIL creates a disclosure proposal for derived summary (raw holdings never disclosed).
    let summary = "Derived concentration check: top sector stays under 20% mandate cap.";
    let expected_sha = compute_content_sha256(summary);
    let created = env
        .disclosure_store
        .create_proposal(
            &vigil,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_vigil_0001".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "VIGIL".to_owned(),
                source_binding_id: Some(binding.binding_id.clone()),
                source_run_id: "run_vigil_01".to_owned(),
                destination_room_id: room_id.clone(),
                audience_scope: DisclosureAudienceScope::RoomMembers,
                proposed_summary: summary.to_owned(),
                non_recallable_notice: None,
                processing_destination: None,
                expires_at: "2026-01-15T15:00:00Z".to_owned(),
                now: now.to_owned(),
                timestamp_epoch_ms: 1_768_487_400_000,
            },
        )
        .await
        .expect("create disclosure proposal");

    assert_eq!(created.proposal.status, DisclosureStatus::Pending);
    assert_eq!(created.proposal.content_sha256, expected_sha);
    assert_eq!(created.proposal.policy_version, 1);
    assert_eq!(created.proposal.revision, 1);
    assert_eq!(created.event.event_type(), "disclosure.requested");
    assert!(
        !created.event.payload_json().contains("top sector"),
        "SSE event must never leak proposed summary text"
    );

    // Before approval, zero contributions exist in room_messages.
    let pre_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM room_messages WHERE room_id = ?")
        .bind(room_id.as_str())
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(pre_count, 0);

    // Other human and bot cannot read the owner-private proposal.
    let other_read = env
        .disclosure_store
        .get_proposal(&other, "dsc_vigil_0001", now, 1_768_487_400_000)
        .await;
    assert!(matches!(
        other_read,
        Err(DisclosureStoreError::Unauthorized(_))
    ));

    let bot_read = env
        .disclosure_store
        .get_proposal(&vigil, "dsc_vigil_0001", now, 1_768_487_400_000)
        .await;
    assert!(matches!(
        bot_read,
        Err(DisclosureStoreError::Unauthorized(_))
    ));

    // Bot attempting self-approval fails closed with BotMutationDenied.
    let bot_self_approve = env
        .disclosure_store
        .decide_proposal(
            &vigil,
            "dsc_vigil_0001",
            DecideDisclosureRequest {
                decision: DisclosureDecisionKind::ApproveOnce,
                expected_revision: Revision::new(1).unwrap(),
                expected_content_sha256: expected_sha.clone(),
                expected_destination_room_id: room_id.clone(),
                expected_audience_scope: DisclosureAudienceScope::RoomMembers,
                expected_policy_version: 1,
                acknowledge_non_recallable: Some(true),
                note: None,
                idempotency_key: None,
                now: "2026-01-15T14:05:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_487_700_000,
            },
        )
        .await;
    match bot_self_approve {
        Err(DisclosureStoreError::Unauthorized(denial)) => {
            assert_eq!(denial.reason, PolicyDenialReason::BotMutationDenied);
        }
        other => panic!("expected BotMutationDenied, got {other:?}"),
    }

    // Owner approval without acknowledge_non_recallable: true fails with Validation (400).
    let missing_ack = env
        .disclosure_store
        .decide_proposal(
            &owner,
            "dsc_vigil_0001",
            DecideDisclosureRequest {
                decision: DisclosureDecisionKind::ApproveOnce,
                expected_revision: Revision::new(1).unwrap(),
                expected_content_sha256: expected_sha.clone(),
                expected_destination_room_id: room_id.clone(),
                expected_audience_scope: DisclosureAudienceScope::RoomMembers,
                expected_policy_version: 1,
                acknowledge_non_recallable: Some(false),
                note: None,
                idempotency_key: None,
                now: "2026-01-15T14:05:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_487_700_000,
            },
        )
        .await;
    assert!(matches!(
        missing_ack,
        Err(DisclosureStoreError::Validation(_))
    ));

    // Owner approves once with exact bindings and idempotency_key.
    let idem_key = IdempotencyKey::parse("decide-vigil-0001").unwrap();
    let approved = env
        .disclosure_store
        .decide_proposal(
            &owner,
            "dsc_vigil_0001",
            DecideDisclosureRequest {
                decision: DisclosureDecisionKind::ApproveOnce,
                expected_revision: Revision::new(1).unwrap(),
                expected_content_sha256: expected_sha.clone(),
                expected_destination_room_id: room_id.clone(),
                expected_audience_scope: DisclosureAudienceScope::RoomMembers,
                expected_policy_version: 1,
                acknowledge_non_recallable: Some(true),
                note: Some("Approved for room review".to_owned()),
                idempotency_key: Some(idem_key.clone()),
                now: "2026-01-15T14:06:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_487_760_000,
            },
        )
        .await
        .expect("owner approve_once succeeds");

    assert_eq!(
        approved.result.disclosure.status,
        DisclosureStatus::Approved
    );
    assert_eq!(approved.result.disclosure.revision, 2);
    let published_id = approved
        .result
        .published_contribution_id
        .clone()
        .expect("published_contribution_id present");
    assert!(published_id.starts_with("ctb_"));
    assert_eq!(approved.event.event_type(), "disclosure.resolved");

    // Replaying same idempotency_key returns identical contribution without duplicate message.
    let replayed = env
        .disclosure_store
        .decide_proposal(
            &owner,
            "dsc_vigil_0001",
            DecideDisclosureRequest {
                decision: DisclosureDecisionKind::ApproveOnce,
                expected_revision: Revision::new(1).unwrap(),
                expected_content_sha256: expected_sha,
                expected_destination_room_id: room_id.clone(),
                expected_audience_scope: DisclosureAudienceScope::RoomMembers,
                expected_policy_version: 1,
                acknowledge_non_recallable: Some(true),
                note: Some("Approved for room review".to_owned()),
                idempotency_key: Some(idem_key),
                now: "2026-01-15T14:06:05Z".to_owned(),
                timestamp_epoch_ms: 1_768_487_765_000,
            },
        )
        .await
        .expect("idempotent replay succeeds");
    assert_eq!(
        replayed.result.published_contribution_id.as_deref(),
        Some(published_id.as_str())
    );

    let post_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM room_messages WHERE room_id = ?")
            .bind(room_id.as_str())
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(post_count, 1);
}

#[tokio::test]
async fn changed_content_destination_audience_expiry_revocation_and_policy_drift_invalidate_approval()
 {
    let env = setup("drift-conflicts").await;
    let now = "2026-01-15T14:00:00Z";
    let room_a = create_room(&env, RoomKind::Persistent, "room-drift-a-0001", now).await;
    let room_b = create_room(&env, RoomKind::Persistent, "room-drift-b-0001", now).await;
    let owner = human_caller("prn_owner_human", PrincipalRole::Owner);

    // 1. Content / destination / audience drift -> 409 approval_invalidated.
    let summary_v1 = "Initial summary v1";
    let sha_v1 = compute_content_sha256(summary_v1);
    let p1 = env
        .disclosure_store
        .create_proposal(
            &owner,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_drift_0001".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "VIGIL".to_owned(),
                source_binding_id: None,
                source_run_id: "run_drift_01".to_owned(),
                destination_room_id: room_a.clone(),
                audience_scope: DisclosureAudienceScope::OwnerOnly,
                proposed_summary: summary_v1.to_owned(),
                non_recallable_notice: None,
                processing_destination: None,
                expires_at: "2026-01-15T15:00:00Z".to_owned(),
                now: now.to_owned(),
                timestamp_epoch_ms: 1_768_487_400_000,
            },
        )
        .await
        .unwrap();

    // Revise summary -> original proposal invalidated; replacement gets new content_sha256.
    let revised = env
        .disclosure_store
        .revise_pending_proposal(
            &owner,
            "dsc_drift_0001",
            ReviseDisclosureProposalRequest {
                replacement_disclosure_id: "dsc_drift_0002".to_owned(),
                proposed_summary: Some("Modified summary v2".to_owned()),
                destination_room_id: None,
                audience_scope: None,
                now: "2026-01-15T14:02:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_487_520_000,
            },
        )
        .await
        .unwrap();
    assert_ne!(revised.content_sha256, sha_v1);
    assert_eq!(revised.disclosure_id, "dsc_drift_0002");

    // Approving the invalidated original proposal fails with ApprovalInvalidated.
    let invalidated_old = env
        .disclosure_store
        .decide_proposal(
            &owner,
            "dsc_drift_0001",
            DecideDisclosureRequest {
                decision: DisclosureDecisionKind::ApproveOnce,
                expected_revision: Revision::new(1).unwrap(),
                expected_content_sha256: sha_v1.clone(),
                expected_destination_room_id: room_a.clone(),
                expected_audience_scope: DisclosureAudienceScope::OwnerOnly,
                expected_policy_version: p1.proposal.policy_version,
                acknowledge_non_recallable: Some(true),
                note: None,
                idempotency_key: None,
                now: "2026-01-15T14:03:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_487_580_000,
            },
        )
        .await;
    assert!(matches!(
        invalidated_old,
        Err(DisclosureStoreError::Conflict {
            code: PrivacyConflictCode::ApprovalInvalidated,
            ..
        })
    ));

    // Approving the replacement proposal with the old digest fails with ApprovalInvalidated.
    let stale_content = env
        .disclosure_store
        .decide_proposal(
            &owner,
            "dsc_drift_0002",
            DecideDisclosureRequest {
                decision: DisclosureDecisionKind::ApproveOnce,
                expected_revision: Revision::new(1).unwrap(),
                expected_content_sha256: sha_v1,
                expected_destination_room_id: room_a.clone(),
                expected_audience_scope: DisclosureAudienceScope::OwnerOnly,
                expected_policy_version: revised.policy_version,
                acknowledge_non_recallable: Some(true),
                note: None,
                idempotency_key: None,
                now: "2026-01-15T14:03:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_487_580_000,
            },
        )
        .await;
    assert!(matches!(
        stale_content,
        Err(DisclosureStoreError::Conflict {
            code: PrivacyConflictCode::ApprovalInvalidated,
            ..
        })
    ));

    // Wrong destination room or wrong audience scope -> ApprovalInvalidated.
    let wrong_dest = env
        .disclosure_store
        .decide_proposal(
            &owner,
            "dsc_drift_0002",
            DecideDisclosureRequest {
                decision: DisclosureDecisionKind::ApproveOnce,
                expected_revision: Revision::new(1).unwrap(),
                expected_content_sha256: revised.content_sha256.clone(),
                expected_destination_room_id: room_b.clone(),
                expected_audience_scope: DisclosureAudienceScope::OwnerOnly,
                expected_policy_version: revised.policy_version,
                acknowledge_non_recallable: Some(true),
                note: None,
                idempotency_key: None,
                now: "2026-01-15T14:03:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_487_580_000,
            },
        )
        .await;
    assert!(matches!(
        wrong_dest,
        Err(DisclosureStoreError::Conflict {
            code: PrivacyConflictCode::ApprovalInvalidated,
            ..
        })
    ));

    let wrong_audience = env
        .disclosure_store
        .decide_proposal(
            &owner,
            "dsc_drift_0002",
            DecideDisclosureRequest {
                decision: DisclosureDecisionKind::ApproveOnce,
                expected_revision: Revision::new(1).unwrap(),
                expected_content_sha256: revised.content_sha256.clone(),
                expected_destination_room_id: room_a.clone(),
                expected_audience_scope: DisclosureAudienceScope::RoomAllParticipants,
                expected_policy_version: revised.policy_version,
                acknowledge_non_recallable: Some(true),
                note: None,
                idempotency_key: None,
                now: "2026-01-15T14:03:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_487_580_000,
            },
        )
        .await;
    assert!(matches!(
        wrong_audience,
        Err(DisclosureStoreError::Conflict {
            code: PrivacyConflictCode::ApprovalInvalidated,
            ..
        })
    ));

    // Stale revision -> StaleRevision.
    let stale_rev = env
        .disclosure_store
        .decide_proposal(
            &owner,
            "dsc_drift_0002",
            DecideDisclosureRequest {
                decision: DisclosureDecisionKind::ApproveOnce,
                expected_revision: Revision::new(99).unwrap(),
                expected_content_sha256: revised.content_sha256.clone(),
                expected_destination_room_id: room_a.clone(),
                expected_audience_scope: DisclosureAudienceScope::OwnerOnly,
                expected_policy_version: revised.policy_version,
                acknowledge_non_recallable: Some(true),
                note: None,
                idempotency_key: None,
                now: "2026-01-15T14:03:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_487_580_000,
            },
        )
        .await;
    assert!(matches!(
        stale_rev,
        Err(DisclosureStoreError::Conflict {
            code: PrivacyConflictCode::StaleRevision,
            ..
        })
    ));

    // 2. Expiry past expires_at -> marks expired and fails with ApprovalInvalidated.
    let expired_decide = env
        .disclosure_store
        .decide_proposal(
            &owner,
            "dsc_drift_0002",
            DecideDisclosureRequest {
                decision: DisclosureDecisionKind::ApproveOnce,
                expected_revision: Revision::new(1).unwrap(),
                expected_content_sha256: revised.content_sha256,
                expected_destination_room_id: room_a.clone(),
                expected_audience_scope: DisclosureAudienceScope::OwnerOnly,
                expected_policy_version: revised.policy_version,
                acknowledge_non_recallable: Some(true),
                note: None,
                idempotency_key: None,
                now: "2026-01-15T16:00:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_494_600_000,
            },
        )
        .await;
    assert!(matches!(
        expired_decide,
        Err(DisclosureStoreError::Conflict {
            code: PrivacyConflictCode::ApprovalInvalidated,
            ..
        })
    ));
    let after_exp = env
        .disclosure_store
        .get_proposal(
            &owner,
            "dsc_drift_0002",
            "2026-01-15T16:00:00Z",
            1_768_494_600_000,
        )
        .await
        .unwrap();
    assert_eq!(after_exp.status, DisclosureStatus::Expired);

    // 3. Revoking source ServiceBinding invalidates pending disclosure -> ApprovalInvalidated.
    let binding = env
        .service_store
        .connect(
            &owner,
            ConnectServiceBindingRequest {
                binding_id: "bnd_revoke_inv".to_owned(),
                provider: ServiceProviderKind::Watchlist,
                account_ref: "watch-01".to_owned(),
                account_label: "Watchlist RO".to_owned(),
                granted_scopes: vec!["watchlist:read".to_owned()],
                vault_ref: "vlt_watch_01".to_owned(),
                vault_status: VaultStatus::Available,
                processing_policy: None,
                expires_at: None,
                now: now.to_owned(),
                timestamp_epoch_ms: 1_768_487_400_000,
            },
        )
        .await
        .unwrap();

    let p2 = env
        .disclosure_store
        .create_proposal(
            &owner,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_revoke_0001".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "VIGIL".to_owned(),
                source_binding_id: Some(binding.binding_id.clone()),
                source_run_id: "run_rev_01".to_owned(),
                destination_room_id: room_a.clone(),
                audience_scope: DisclosureAudienceScope::RoomMembers,
                proposed_summary: "Watchlist momentum note".to_owned(),
                non_recallable_notice: None,
                processing_destination: None,
                expires_at: "2026-01-15T18:00:00Z".to_owned(),
                now: now.to_owned(),
                timestamp_epoch_ms: 1_768_487_400_000,
            },
        )
        .await
        .unwrap();

    let revoked = env
        .service_store
        .revoke(
            &owner,
            &binding.binding_id,
            RevokeServiceBindingRequest {
                expected_revision: Revision::new(1).unwrap(),
                reason: Some("Owner disconnected watchlist".to_owned()),
                now: "2026-01-15T14:10:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_488_000_000,
            },
        )
        .await
        .unwrap();
    assert_eq!(revoked.invalidated_disclosure_count, 1);

    let after_revoke_decide = env
        .disclosure_store
        .decide_proposal(
            &owner,
            "dsc_revoke_0001",
            DecideDisclosureRequest {
                decision: DisclosureDecisionKind::ApproveOnce,
                expected_revision: Revision::new(1).unwrap(),
                expected_content_sha256: p2.proposal.content_sha256,
                expected_destination_room_id: room_a,
                expected_audience_scope: DisclosureAudienceScope::RoomMembers,
                expected_policy_version: p2.proposal.policy_version,
                acknowledge_non_recallable: Some(true),
                note: None,
                idempotency_key: None,
                now: "2026-01-15T14:11:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_488_060_000,
            },
        )
        .await;
    assert!(matches!(
        after_revoke_decide,
        Err(DisclosureStoreError::Conflict {
            code: PrivacyConflictCode::ApprovalInvalidated,
            ..
        })
    ));
}

#[tokio::test]
async fn temporary_room_privacy_defaults_expiry_refusal_and_promotion_confirmation_retention() {
    let env = setup("temp-room-privacy").await;
    let now = "2026-01-15T14:00:00Z";
    let owner = human_caller("prn_owner_human", PrincipalRole::Owner);

    // Pre-creation survival rules surface 24h renewable defaults.
    let preview = default_temporary_room_privacy_rules(None).expect("default rules");
    assert_eq!(preview.default_ttl_hours, 24);
    assert!(preview.renewable);
    assert!(preview.excluded_from_backups);
    assert_eq!(preview.purge_target_minutes, 60);
    assert!(preview.tombstone_retained);
    assert!(preview.survival_notice.contains("24h"));

    let temp_room = create_room(&env, RoomKind::Temporary, "temp-privacy-0001", now).await;

    // Temporary room defaults memory_capture_mode to Disabled and surfaces temporary_room_rules.
    let policy = env
        .disclosure_store
        .get_room_privacy_policy(&owner, &temp_room, now, 1_768_487_400_000)
        .await
        .expect("read temp room privacy policy");
    assert_eq!(policy.room_kind, "temporary");
    assert_eq!(policy.memory_capture_mode, MemoryCaptureMode::Disabled);
    assert!(policy.memory_recall_enabled);
    assert!(policy.local_only_processing);
    assert!(policy.paid_ai_disabled_in_v1);
    assert!(policy.temporary_room_rules.is_some());

    // Disable recall via optimistic concurrency PUT; local_only_processing = false fails closed.
    let external_rejected = env
        .disclosure_store
        .update_room_privacy_policy(
            &owner,
            &temp_room,
            UpdateRoomPrivacyPolicyRequest {
                expected_policy_version: 1,
                memory_capture_mode: MemoryCaptureMode::Disabled,
                memory_recall_enabled: false,
                allow_service_invocations: false,
                allowed_service_providers: vec![],
                local_only_processing: Some(false),
                idempotency_key: None,
                now: "2026-01-15T14:05:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_487_700_000,
            },
        )
        .await;
    assert!(matches!(
        external_rejected,
        Err(DisclosureStoreError::Validation(_))
    ));

    let updated = env
        .disclosure_store
        .update_room_privacy_policy(
            &owner,
            &temp_room,
            UpdateRoomPrivacyPolicyRequest {
                expected_policy_version: 1,
                memory_capture_mode: MemoryCaptureMode::Disabled,
                memory_recall_enabled: false,
                allow_service_invocations: true,
                allowed_service_providers: vec![ServiceProviderKind::MarketData],
                local_only_processing: Some(true),
                idempotency_key: Some(IdempotencyKey::parse("policy-upd-0001").unwrap()),
                now: "2026-01-15T14:05:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_487_700_000,
            },
        )
        .await
        .expect("update room privacy policy");
    assert_eq!(updated.policy.policy_version, 2);
    assert!(!updated.policy.memory_recall_enabled);
    assert!(updated.policy.allow_service_invocations);

    // Expired temporary room refuses access cleanly.
    let after_expiry = "2026-01-16T15:00:00Z";
    let expired_get = env
        .disclosure_store
        .get_room_privacy_policy(&owner, &temp_room, after_expiry, 1_768_577_400_000)
        .await;
    assert!(matches!(
        expired_get,
        Err(DisclosureStoreError::RoomExpired)
    ));

    // Seed two messages in temp_room before expiry and confirm promotion retaining ONLY ctb_keep_01.
    sqlx::raw_sql(&format!(
        "INSERT INTO room_messages (
             contribution_id, room_id, room_seq, message_order, revision,
             author_principal_id, contribution_kind, title, body, summary,
             status, audience_json, created_at
         ) VALUES
             ('ctb_keep_01', '{}', 2, 1, 1, 'prn_owner_human', 'message', 'Keep', 'Keep this note', 'Keep', 'filed', '[]', '2026-01-15T14:10:00Z'),
             ('ctb_drop_02', '{}', 3, 2, 1, 'prn_owner_human', 'message', 'Drop', 'Ephemeral scratch', 'Drop', 'filed', '[]', '2026-01-15T14:11:00Z');",
        temp_room.as_str(),
        temp_room.as_str(),
    ))
    .execute(&env.pool)
    .await
    .expect("seed temp room messages");

    let confirmed = env
        .disclosure_store
        .record_promotion_confirmation(
            &owner,
            &temp_room,
            RecordPromotionConfirmationRequest {
                retained_content_ids: vec!["ctb_keep_01".to_owned()],
                retained_memory_scope: Some("room_shared".to_owned()),
                audience_scope: DisclosureAudienceScope::RoomMembers,
                retention_policy: PromotionRetentionPolicy::Days90,
                enable_durable_memory: true,
                now: "2026-01-15T14:20:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_488_600_000,
            },
        )
        .await
        .expect("record promotion confirmation");

    assert_eq!(confirmed.pruned_message_count, 1);
    assert_eq!(
        confirmed.confirmation.retained_content_ids,
        vec!["ctb_keep_01"]
    );
    assert_eq!(
        confirmed.confirmation.audience_scope,
        DisclosureAudienceScope::RoomMembers
    );
    assert_eq!(
        confirmed.confirmation.retention_policy,
        PromotionRetentionPolicy::Days90
    );

    let remaining_ids: Vec<String> = sqlx::query_scalar(
        "SELECT contribution_id FROM room_messages WHERE room_id = ? ORDER BY contribution_id",
    )
    .bind(temp_room.as_str())
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(remaining_ids, vec!["ctb_keep_01"]);

    let listed = env
        .disclosure_store
        .list_promotion_confirmations(&owner, &temp_room, 1_768_488_600_000)
        .await
        .expect("list promotion confirmations");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].promotion_id, confirmed.confirmation.promotion_id);
}

#[tokio::test]
async fn list_disclosures_pagination_and_local_only_processing_rejection() {
    let env = setup("list-and-local-only").await;
    let now = "2026-01-15T14:00:00Z";
    let room_id = create_room(&env, RoomKind::Persistent, "room-list-0001", now).await;
    let owner = human_caller("prn_owner_human", PrincipalRole::Owner);

    // External/paid processing destination fails closed.
    let external = env
        .disclosure_store
        .create_proposal(
            &owner,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_ext_0001".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "VIGIL".to_owned(),
                source_binding_id: None,
                source_run_id: "run_ext_01".to_owned(),
                destination_room_id: room_id.clone(),
                audience_scope: DisclosureAudienceScope::OwnerOnly,
                proposed_summary: "Blocked external summary".to_owned(),
                non_recallable_notice: None,
                processing_destination: Some(ProcessingDestinationWire {
                    kind: "paid_api".to_owned(),
                    endpoint_id: None,
                    destination_id: Some("ext_1".to_owned()),
                    provider_id: Some("paid_1".to_owned()),
                }),
                expires_at: "2026-01-15T15:00:00Z".to_owned(),
                now: now.to_owned(),
                timestamp_epoch_ms: 1_768_487_400_000,
            },
        )
        .await;
    assert!(matches!(external, Err(DisclosureStoreError::Validation(_))));

    for i in 1..=3 {
        env.disclosure_store
            .create_proposal(
                &owner,
                CreateDisclosureProposalRequest {
                    disclosure_id: format!("dsc_page_000{i}"),
                    requester_bot_id: "bot_vigil".to_owned(),
                    requester_display_name: "VIGIL".to_owned(),
                    source_binding_id: None,
                    source_run_id: format!("run_page_0{i}"),
                    destination_room_id: room_id.clone(),
                    audience_scope: DisclosureAudienceScope::RoomMembers,
                    proposed_summary: format!("Summary item {i}"),
                    non_recallable_notice: None,
                    processing_destination: None,
                    expires_at: "2026-01-15T18:00:00Z".to_owned(),
                    now: format!("2026-01-15T14:0{i}:00Z"),
                    timestamp_epoch_ms: 1_768_487_400_000,
                },
            )
            .await
            .unwrap();
    }

    let page1 = env
        .disclosure_store
        .list_proposals(
            &owner,
            ListDisclosuresFilter {
                status: Some(DisclosureStatus::Pending),
                room_id: Some(room_id.clone()),
                limit: Some(2),
                cursor: None,
                now: "2026-01-15T14:10:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_488_000_000,
            },
        )
        .await
        .unwrap();
    assert_eq!(page1.items.len(), 2);
    assert_eq!(page1.total, 3);
    assert_eq!(page1.pending_count, 3);
    assert!(page1.next_cursor.is_some());

    let page2 = env
        .disclosure_store
        .list_proposals(
            &owner,
            ListDisclosuresFilter {
                status: Some(DisclosureStatus::Pending),
                room_id: Some(room_id),
                limit: Some(2),
                cursor: page1.next_cursor,
                now: "2026-01-15T14:10:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_488_000_000,
            },
        )
        .await
        .unwrap();
    assert_eq!(page2.items.len(), 1);
    assert_eq!(page2.next_cursor, None);
}

#[test]
fn prd4_sse_event_types_are_registered_and_strictly_validated_in_tx() {
    assert_eq!(
        PRIVACY_DURABLE_EVENT_TYPES,
        &[
            "service.revoked",
            "disclosure.requested",
            "disclosure.resolved",
            "memory.updated",
            "deletion.progressed",
        ]
    );
    let ts = "2026-01-15T14:30:00Z";
    let sha = compute_content_sha256("hello");

    NewEvent::new(
        EventId::parse("evt_svc_0001").unwrap(),
        "service.revoked",
        serde_json::json!({
            "binding_id": "bnd_0001",
            "owner_principal_id": "prn_owner_human",
            "provider": "portfolio",
            "vault_status": "revoked",
            "status": "revoked",
            "revocation_epoch": 2,
            "policy_version": 2,
            "revision": 2,
            "invalidated_disclosure_count": 1,
            "revoked_at": ts
        })
        .to_string(),
        ts,
    )
    .expect("service.revoked valid");

    NewEvent::new(
        EventId::parse("evt_dsc_0001").unwrap(),
        "disclosure.requested",
        serde_json::json!({
            "disclosure_id": "dsc_0001",
            "owner_principal_id": "prn_owner_human",
            "requester_bot_id": "bot_vigil",
            "source_run_id": "run_0001",
            "destination_room_id": "room_0001",
            "audience_scope": "room_members",
            "content_sha256": sha,
            "policy_version": 1,
            "status": "pending",
            "revision": 1,
            "expires_at": "2026-01-15T15:30:00Z"
        })
        .to_string(),
        ts,
    )
    .expect("disclosure.requested valid");

    NewEvent::new(
        EventId::parse("evt_dsc_0002").unwrap(),
        "disclosure.resolved",
        serde_json::json!({
            "disclosure_id": "dsc_0001",
            "owner_principal_id": "prn_owner_human",
            "destination_room_id": "room_0001",
            "status": "approved",
            "decision": "approve_once",
            "published_contribution_id": "ctb_0001",
            "invalidation_reason": null,
            "policy_version": 1,
            "revision": 2,
            "resolved_at": ts
        })
        .to_string(),
        ts,
    )
    .expect("disclosure.resolved valid");

    NewEvent::new(
        EventId::parse("evt_mem_0001").unwrap(),
        "memory.updated",
        serde_json::json!({
            "memory_id": "mem_0001",
            "owner_principal_id": "prn_owner_human",
            "scope": "user_private",
            "visibility": "owner_private",
            "confirmation_status": "confirmed",
            "status": "active",
            "version": 1,
            "revision": 1,
            "policy_version": 1,
            "excluded_from_recall": false,
            "supersedes_memory_id": null,
            "superseded_by_memory_id": null
        })
        .to_string(),
        ts,
    )
    .expect("memory.updated valid");

    NewEvent::new(
        EventId::parse("evt_del_0001").unwrap(),
        "deletion.progressed",
        serde_json::json!({
            "deletion_id": "del_0001",
            "owner_principal_id": "prn_owner_human",
            "target_kind": "saved_memory",
            "target_id_digest": sha,
            "status": "completed",
            "completed_surface_count": 3,
            "total_surface_count": 3,
            "revision": 2,
            "updated_at": ts,
            "completed_at": ts
        })
        .to_string(),
        ts,
    )
    .expect("deletion.progressed valid");

    // Unknown field (e.g. raw summary leak) in disclosure.requested MUST fail closed.
    assert!(
        NewEvent::new(
            EventId::parse("evt_dsc_bad").unwrap(),
            "disclosure.requested",
            serde_json::json!({
                "disclosure_id": "dsc_0001",
                "owner_principal_id": "prn_owner_human",
                "requester_bot_id": "bot_vigil",
                "source_run_id": "run_0001",
                "destination_room_id": "room_0001",
                "audience_scope": "room_members",
                "content_sha256": sha,
                "policy_version": 1,
                "status": "pending",
                "revision": 1,
                "expires_at": "2026-01-15T15:30:00Z",
                "proposed_summary": "LEAKED"
            })
            .to_string(),
            ts,
        )
        .is_err()
    );

    // F13: expired/invalidated disclosure.resolved MUST reject non-null decision or published_contribution_id.
    for terminal_status in ["expired", "invalidated"] {
        assert!(
            NewEvent::new(
                EventId::parse("evt_dsc_bad_term_dec").unwrap(),
                "disclosure.resolved",
                serde_json::json!({
                    "disclosure_id": "dsc_0001",
                    "owner_principal_id": "prn_owner_human",
                    "destination_room_id": "room_0001",
                    "status": terminal_status,
                    "decision": "deny",
                    "published_contribution_id": null,
                    "invalidation_reason": "expired",
                    "policy_version": 1,
                    "revision": 2,
                    "resolved_at": ts
                })
                .to_string(),
                ts,
            )
            .is_err(),
            "{terminal_status} with non-null decision must fail closed"
        );
        assert!(
            NewEvent::new(
                EventId::parse("evt_dsc_bad_term_pub").unwrap(),
                "disclosure.resolved",
                serde_json::json!({
                    "disclosure_id": "dsc_0001",
                    "owner_principal_id": "prn_owner_human",
                    "destination_room_id": "room_0001",
                    "status": terminal_status,
                    "decision": null,
                    "published_contribution_id": "ctb_0001",
                    "invalidation_reason": "expired",
                    "policy_version": 1,
                    "revision": 2,
                    "resolved_at": ts
                })
                .to_string(),
                ts,
            )
            .is_err(),
            "{terminal_status} with non-null published_contribution_id must fail closed"
        );
    }
}

#[tokio::test]
async fn round1_regression_store_invariants_f01_f03_f06_f08_f09_f11_f12() {
    let env = setup("round1-regressions").await;
    let now = "2026-01-15T14:00:00Z";
    let owner = human_caller("prn_owner_human", PrincipalRole::Owner);
    let other = human_caller("prn_other_human", PrincipalRole::Member);

    let active_room = create_room(&env, RoomKind::Persistent, "reg-active-0001", now).await;
    let temp_room = create_room(&env, RoomKind::Temporary, "reg-temp-0001", now).await;
    let archived_room = create_room(&env, RoomKind::Persistent, "reg-arch-0001", now).await;
    let non_member_room = RoomId::parse(
        env.room_store
            .create_room(CreateRoomCommand {
                actor_principal_id: PrincipalId::parse("prn_other_human").unwrap(),
                title: "Other Owner Room".to_owned(),
                purpose: Some("Non-member target".to_owned()),
                profile: RoomProfile::General,
                room_kind: RoomKind::Persistent,
                preset_id: None,
                initial_bot_principal_ids: Vec::new(),
                reply_policy: None,
                execution_limits: None,
                ttl_hours: None,
                acknowledge_temporary_exceptions: false,
                idempotency_key: IdempotencyKey::parse("reg-nomem-0001").unwrap(),
                now: now.to_owned(),
            })
            .await
            .expect("create other owner room")
            .room
            .room_id,
    )
    .unwrap();

    // Archive `archived_room`.
    sqlx::query(
        "UPDATE room_settings SET room_status = 'archived', archived_at = ? WHERE room_id = ?",
    )
    .bind(now)
    .bind(archived_room.as_str())
    .execute(&env.pool)
    .await
    .unwrap();

    // F01: Bot caller is denied get_room_privacy_policy even when owner is room member.
    let vigil = bot_caller(
        "bot_vigil",
        "prn_owner_human",
        active_room.as_str(),
        "run_vigil_f01",
    );
    let bot_pol = env
        .disclosure_store
        .get_room_privacy_policy(&vigil, &active_room, now, 1_768_487_400_000)
        .await;
    assert!(matches!(
        bot_pol,
        Err(DisclosureStoreError::Unauthorized(d))
            if d.reason == PolicyDenialReason::BotGrantRequired
    ));

    // F08: list_owner_room_ids excludes archived and expired rooms; append_service_revoked_event rejects them.
    let active_ids = env
        .disclosure_store
        .list_owner_room_ids(owner.initiating_user_id(), now)
        .await
        .expect("list owner rooms");
    assert!(active_ids.contains(&active_room));
    assert!(active_ids.contains(&temp_room));
    assert!(!active_ids.contains(&archived_room));

    let after_temp_expiry = "2026-01-16T15:00:00Z";
    let active_after_exp = env
        .disclosure_store
        .list_owner_room_ids(owner.initiating_user_id(), after_temp_expiry)
        .await
        .expect("list owner rooms after expiry");
    assert!(active_after_exp.contains(&active_room));
    assert!(!active_after_exp.contains(&temp_room));

    let rev_archived = env
        .disclosure_store
        .append_service_revoked_event(
            &archived_room,
            owner.initiating_user_id(),
            "bnd_test_01",
            ServiceProviderKind::Portfolio,
            VaultStatus::Revoked,
            terminalq_store::service_bindings::ServiceConnectionStatus::Revoked,
            2,
            2,
            2,
            0,
            now,
        )
        .await;
    assert!(matches!(
        rev_archived,
        Err(DisclosureStoreError::Conflict {
            code: PrivacyConflictCode::PolicyChanged,
            ..
        })
    ));
    let rev_expired = env
        .disclosure_store
        .append_service_revoked_event(
            &temp_room,
            owner.initiating_user_id(),
            "bnd_test_01",
            ServiceProviderKind::Portfolio,
            VaultStatus::Revoked,
            terminalq_store::service_bindings::ServiceConnectionStatus::Revoked,
            2,
            2,
            2,
            0,
            after_temp_expiry,
        )
        .await;
    assert!(matches!(
        rev_expired,
        Err(DisclosureStoreError::RoomExpired)
    ));

    // F03 + F06: promote_temporary_room_atomically rolls back completely on invalid retained_content_ids.
    sqlx::raw_sql(&format!(
        "INSERT INTO room_messages (
             contribution_id, room_id, room_seq, message_order, revision,
             author_principal_id, contribution_kind, title, body, summary,
             status, audience_json, created_at
         ) VALUES
             ('ctb_atom_keep', '{}', 2, 1, 1, 'prn_owner_human', 'message', 'Keep', 'Keep atom', 'Keep', 'filed', '[]', '2026-01-15T14:10:00Z'),
             ('ctb_atom_drop', '{}', 3, 2, 1, 'prn_owner_human', 'message', 'Drop', 'Drop atom', 'Drop', 'filed', '[]', '2026-01-15T14:11:00Z');",
        temp_room.as_str(),
        temp_room.as_str(),
    ))
    .execute(&env.pool)
    .await
    .unwrap();

    let bad_promote = env
        .disclosure_store
        .promote_temporary_room_atomically(
            &owner,
            &temp_room,
            AtomicPromotionRequest {
                confirm_promotion: true,
                enable_durable_memory: true,
                expected_revision: 1,
                retained_content_ids: vec!["ctb_nonexistent_99".to_owned()],
                retained_memory_scope: None,
                audience_scope: DisclosureAudienceScope::RoomMembers,
                retention_policy: PromotionRetentionPolicy::Days90,
                idempotency_key: None,
                now: "2026-01-15T14:15:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_488_300_000,
            },
        )
        .await;
    assert!(matches!(
        bad_promote,
        Err(DisclosureStoreError::Validation(_))
    ));

    // Verify zero partial state: room is STILL temporary, both messages remain, zero confirmations.
    let room_kind_after_fail: String =
        sqlx::query_scalar("SELECT room_kind FROM room_settings WHERE room_id = ?")
            .bind(temp_room.as_str())
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(room_kind_after_fail, "temporary");
    let msg_count_after_fail: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM room_messages WHERE room_id = ?")
            .bind(temp_room.as_str())
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(msg_count_after_fail, 2);
    let conf_count_after_fail: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM room_promotion_confirmations WHERE room_id = ?")
            .bind(temp_room.as_str())
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(conf_count_after_fail, 0);

    // S1: Seed a mandate, a turn triggered by the unconfirmed message `ctb_atom_drop`,
    // and a `room_rebrief_links` row referencing that turn so atomic promotion MUST
    // delete `room_rebrief_links` before `room_turns` without hitting FK RESTRICT.
    sqlx::raw_sql(&format!(
        "INSERT INTO room_mandate_versions (
             artifact_id, room_id, version, revision, status, risk_band, summary,
             created_by_principal_id, created_at
         ) VALUES (
             'art_mnd_01', '{}', 1, 1, 'current', 'moderate', 'Base mandate',
             'prn_owner_human', '2026-01-15T14:10:00Z'
         );
         INSERT INTO room_turns (
             turn_id, room_id, revision, initiator_principal_id,
             trigger_contribution_id, root_contribution_id, status,
             input_cutoff_seq, policy_revision, roster_revision, mandate_version_id,
             planned_bot_principal_ids_json, max_bot_replies, max_handoff_hops,
             max_runs, max_tool_calls, token_budget, run_timeout_seconds,
             created_at, updated_at, settled_at
         ) VALUES (
             'trn_rebrief_01', '{}', 1, 'prn_owner_human',
             'ctb_atom_drop', 'ctb_atom_drop', 'complete',
             3, 1, 1, 'art_mnd_01',
             '[]', 1, 1, 1, 0, 1024, 15,
             '2026-01-15T14:11:00Z', '2026-01-15T14:11:00Z', '2026-01-15T14:11:00Z'
         );
         INSERT INTO room_rebrief_links (
             rebrief_id, room_id, source_briefing_artifact_id, mandate_artifact_id,
             turn_id, created_by_principal_id, created_at
         ) VALUES (
             'rbr_link_01', '{}', 'art_brief_01', 'art_mnd_01',
             'trn_rebrief_01', 'prn_owner_human', '2026-01-15T14:11:00Z'
         );",
        temp_room.as_str(),
        temp_room.as_str(),
        temp_room.as_str(),
    ))
    .execute(&env.pool)
    .await
    .expect("seed rebrief link referencing unconfirmed message turn");

    // Valid atomic promotion succeeds, prunes unconfirmed, advances owner_policy_version, and replays idempotently.
    let promo_key = IdempotencyKey::parse("atom-promo-0001").unwrap();
    let ok_promote = env
        .disclosure_store
        .promote_temporary_room_atomically(
            &owner,
            &temp_room,
            AtomicPromotionRequest {
                confirm_promotion: true,
                enable_durable_memory: true,
                expected_revision: 1,
                retained_content_ids: vec!["ctb_atom_keep".to_owned()],
                retained_memory_scope: Some("room_shared".to_owned()),
                audience_scope: DisclosureAudienceScope::RoomMembers,
                retention_policy: PromotionRetentionPolicy::Days90,
                idempotency_key: Some(promo_key.clone()),
                now: "2026-01-15T14:16:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_488_360_000,
            },
        )
        .await
        .expect("atomic promote succeeds");
    assert!(!ok_promote.replayed);
    assert_eq!(ok_promote.pruned_message_count, 1);
    assert!(ok_promote.owner_policy_version >= 2);
    assert!(ok_promote.room_updated_event.is_some());

    let replay_promote = env
        .disclosure_store
        .promote_temporary_room_atomically(
            &owner,
            &temp_room,
            AtomicPromotionRequest {
                confirm_promotion: true,
                enable_durable_memory: true,
                expected_revision: 1,
                retained_content_ids: vec!["ctb_atom_keep".to_owned()],
                retained_memory_scope: Some("room_shared".to_owned()),
                audience_scope: DisclosureAudienceScope::RoomMembers,
                retention_policy: PromotionRetentionPolicy::Days90,
                idempotency_key: Some(promo_key),
                now: "2026-01-15T14:16:05Z".to_owned(),
                timestamp_epoch_ms: 1_768_488_365_000,
            },
        )
        .await
        .expect("idempotent replay succeeds");
    assert!(replay_promote.replayed);

    // F11: ApproveOnce emits distinct contribution.created at room_seq N and disclosure.resolved at N+1.
    let created_ok = env
        .disclosure_store
        .create_proposal(
            &vigil,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_f11_0001".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "VIGIL".to_owned(),
                source_binding_id: None,
                source_run_id: "run_f11_01".to_owned(),
                destination_room_id: active_room.clone(),
                audience_scope: DisclosureAudienceScope::RoomMembers,
                proposed_summary: "F11 contribution event test".to_owned(),
                non_recallable_notice: None,
                processing_destination: None,
                expires_at: "2026-01-15T16:00:00Z".to_owned(),
                now: "2026-01-15T14:20:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_488_600_000,
            },
        )
        .await
        .unwrap();
    let approved_f11 = env
        .disclosure_store
        .decide_proposal(
            &owner,
            "dsc_f11_0001",
            DecideDisclosureRequest {
                decision: DisclosureDecisionKind::ApproveOnce,
                expected_revision: Revision::new(1).unwrap(),
                expected_content_sha256: created_ok.proposal.content_sha256,
                expected_destination_room_id: active_room.clone(),
                expected_audience_scope: DisclosureAudienceScope::RoomMembers,
                expected_policy_version: created_ok.proposal.policy_version,
                acknowledge_non_recallable: Some(true),
                note: None,
                idempotency_key: None,
                now: "2026-01-15T14:21:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_488_660_000,
            },
        )
        .await
        .unwrap();
    let msg_evt = approved_f11
        .published_message_event
        .expect("ApproveOnce must return contribution.created event");
    assert_eq!(msg_evt.event_type(), "contribution.created");
    assert_eq!(approved_f11.event.event_type(), "disclosure.resolved");
    assert_eq!(
        msg_evt.room_sequence() + 1,
        approved_f11.event.room_sequence()
    );
    let pub_id = approved_f11
        .result
        .published_contribution_id
        .as_deref()
        .unwrap();
    let stored_msg_seq: i64 =
        sqlx::query_scalar("SELECT room_seq FROM room_messages WHERE contribution_id = ?")
            .bind(pub_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(stored_msg_seq, msg_evt.room_sequence());

    // F09: Expiry conflict on decide_proposal attaches committed disclosure.resolved event.
    let exp_prop = env
        .disclosure_store
        .create_proposal(
            &vigil,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_f09_0001".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "VIGIL".to_owned(),
                source_binding_id: None,
                source_run_id: "run_f09_01".to_owned(),
                destination_room_id: active_room.clone(),
                audience_scope: DisclosureAudienceScope::RoomMembers,
                proposed_summary: "F09 expiry event test".to_owned(),
                non_recallable_notice: None,
                processing_destination: None,
                expires_at: "2026-01-15T14:30:00Z".to_owned(),
                now: "2026-01-15T14:22:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_488_720_000,
            },
        )
        .await
        .unwrap();
    let exp_err = env
        .disclosure_store
        .decide_proposal(
            &owner,
            "dsc_f09_0001",
            DecideDisclosureRequest {
                decision: DisclosureDecisionKind::ApproveOnce,
                expected_revision: Revision::new(1).unwrap(),
                expected_content_sha256: exp_prop.proposal.content_sha256,
                expected_destination_room_id: active_room.clone(),
                expected_audience_scope: DisclosureAudienceScope::RoomMembers,
                expected_policy_version: exp_prop.proposal.policy_version,
                acknowledge_non_recallable: Some(true),
                note: None,
                idempotency_key: None,
                now: "2026-01-15T15:00:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_491_000_000,
            },
        )
        .await;
    match exp_err {
        Err(DisclosureStoreError::Conflict {
            code: PrivacyConflictCode::ApprovalInvalidated,
            committed_event: Some(evt),
            ..
        }) => {
            assert_eq!(evt.event_type(), "disclosure.resolved");
            assert!(evt.payload_json().contains(r#""status":"expired""#));
        }
        other => panic!("expected Conflict with committed_event, got {other:?}"),
    }

    // F12: revise_pending_proposal enforces requester bot / owner authorization, active destination,
    // and unique replacement_disclosure_id.
    let f12_prop = env
        .disclosure_store
        .create_proposal(
            &vigil,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_f12_0001".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "VIGIL".to_owned(),
                source_binding_id: None,
                source_run_id: "run_f12_01".to_owned(),
                destination_room_id: active_room.clone(),
                audience_scope: DisclosureAudienceScope::OwnerOnly,
                proposed_summary: "F12 initial summary".to_owned(),
                non_recallable_notice: None,
                processing_destination: None,
                expires_at: "2026-01-15T18:00:00Z".to_owned(),
                now: "2026-01-15T14:25:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_488_900_000,
            },
        )
        .await
        .unwrap();
    let _ = f12_prop;

    // Different bot (QUILL) cannot revise VIGIL's proposal.
    let quill = bot_caller(
        "bot_quill",
        "prn_owner_human",
        active_room.as_str(),
        "run_quill_01",
    );
    let wrong_bot = env
        .disclosure_store
        .revise_pending_proposal(
            &quill,
            "dsc_f12_0001",
            ReviseDisclosureProposalRequest {
                replacement_disclosure_id: "dsc_f12_bad_bot".to_owned(),
                proposed_summary: Some("Hijacked".to_owned()),
                destination_room_id: None,
                audience_scope: None,
                now: "2026-01-15T14:26:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_488_960_000,
            },
        )
        .await;
    assert!(matches!(
        wrong_bot,
        Err(DisclosureStoreError::Unauthorized(_))
    ));

    // Non-owner human cannot revise.
    let wrong_human = env
        .disclosure_store
        .revise_pending_proposal(
            &other,
            "dsc_f12_0001",
            ReviseDisclosureProposalRequest {
                replacement_disclosure_id: "dsc_f12_bad_human".to_owned(),
                proposed_summary: Some("Hijacked".to_owned()),
                destination_room_id: None,
                audience_scope: None,
                now: "2026-01-15T14:26:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_488_960_000,
            },
        )
        .await;
    assert!(matches!(
        wrong_human,
        Err(DisclosureStoreError::Unauthorized(_))
    ));

    // Revising to archived destination fails closed.
    let archived_dest = env
        .disclosure_store
        .revise_pending_proposal(
            &owner,
            "dsc_f12_0001",
            ReviseDisclosureProposalRequest {
                replacement_disclosure_id: "dsc_f12_bad_arch".to_owned(),
                proposed_summary: None,
                destination_room_id: Some(archived_room),
                audience_scope: None,
                now: "2026-01-15T14:26:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_488_960_000,
            },
        )
        .await;
    assert!(matches!(
        archived_dest,
        Err(DisclosureStoreError::Conflict {
            code: PrivacyConflictCode::PolicyChanged,
            ..
        })
    ));

    // Revising to a room where owner is not a member fails closed.
    let non_member_dest = env
        .disclosure_store
        .revise_pending_proposal(
            &owner,
            "dsc_f12_0001",
            ReviseDisclosureProposalRequest {
                replacement_disclosure_id: "dsc_f12_bad_nomem".to_owned(),
                proposed_summary: None,
                destination_room_id: Some(non_member_room),
                audience_scope: None,
                now: "2026-01-15T14:26:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_488_960_000,
            },
        )
        .await;
    assert!(matches!(
        non_member_dest,
        Err(DisclosureStoreError::Unauthorized(_))
    ));

    // Reusing an existing disclosure_id as replacement_disclosure_id fails with Conflict.
    let dup_id = env
        .disclosure_store
        .revise_pending_proposal(
            &owner,
            "dsc_f12_0001",
            ReviseDisclosureProposalRequest {
                replacement_disclosure_id: "dsc_f11_0001".to_owned(),
                proposed_summary: Some("Dup id".to_owned()),
                destination_room_id: None,
                audience_scope: None,
                now: "2026-01-15T14:26:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_488_960_000,
            },
        )
        .await;
    assert!(matches!(
        dup_id,
        Err(DisclosureStoreError::Conflict {
            code: PrivacyConflictCode::ConflictingIdempotencyKey,
            ..
        })
    ));

    // B1 (Store): Approving an `owner_only` disclosure MUST NOT emit a room-visible
    // `contribution.created` durable event (prevents plaintext summary leak over SSE).
    let owner_only_prop = env
        .disclosure_store
        .create_proposal(
            &vigil,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_b1_owner_only".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "VIGIL".to_owned(),
                source_binding_id: None,
                source_run_id: "run_b1_01".to_owned(),
                destination_room_id: active_room.clone(),
                audience_scope: DisclosureAudienceScope::OwnerOnly,
                proposed_summary: "OWNER_ONLY_CONFIDENTIAL_SUMMARY_B1".to_owned(),
                non_recallable_notice: None,
                processing_destination: None,
                expires_at: "2026-01-15T18:00:00Z".to_owned(),
                now: "2026-01-15T14:27:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_489_020_000,
            },
        )
        .await
        .unwrap();
    let approved_owner_only = env
        .disclosure_store
        .decide_proposal(
            &owner,
            "dsc_b1_owner_only",
            DecideDisclosureRequest {
                decision: DisclosureDecisionKind::ApproveOnce,
                expected_revision: Revision::new(1).unwrap(),
                expected_content_sha256: owner_only_prop.proposal.content_sha256,
                expected_destination_room_id: active_room.clone(),
                expected_audience_scope: DisclosureAudienceScope::OwnerOnly,
                expected_policy_version: owner_only_prop.proposal.policy_version,
                acknowledge_non_recallable: Some(true),
                note: None,
                idempotency_key: None,
                now: "2026-01-15T14:28:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_489_080_000,
            },
        )
        .await
        .expect("approve owner_only proposal");
    assert!(
        approved_owner_only.published_message_event.is_none(),
        "owner_only disclosure must never emit a room-visible contribution.created durable event"
    );
    assert_eq!(
        approved_owner_only.event.event_type(),
        "disclosure.resolved"
    );
    let leaked_events: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM durable_events WHERE room_id = ? AND payload_json LIKE '%OWNER_ONLY_CONFIDENTIAL_SUMMARY_B1%'",
    )
    .bind(active_room.as_str())
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(leaked_events, 0);

    // S2 (Store): Revising a pending proposal with destination_room_id: None MUST STILL
    // fail closed if its existing destination room has since been archived.
    let s2_room = create_room(&env, RoomKind::Persistent, "reg-s2-arch-0001", now).await;
    env.disclosure_store
        .create_proposal(
            &vigil,
            CreateDisclosureProposalRequest {
                disclosure_id: "dsc_s2_0001".to_owned(),
                requester_bot_id: "bot_vigil".to_owned(),
                requester_display_name: "VIGIL".to_owned(),
                source_binding_id: None,
                source_run_id: "run_s2_01".to_owned(),
                destination_room_id: s2_room.clone(),
                audience_scope: DisclosureAudienceScope::RoomMembers,
                proposed_summary: "Before archive".to_owned(),
                non_recallable_notice: None,
                processing_destination: None,
                expires_at: "2026-01-15T18:00:00Z".to_owned(),
                now: "2026-01-15T14:29:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_489_140_000,
            },
        )
        .await
        .unwrap();
    sqlx::query(
        "UPDATE room_settings SET room_status = 'archived', archived_at = ? WHERE room_id = ?",
    )
    .bind("2026-01-15T14:30:00Z")
    .bind(s2_room.as_str())
    .execute(&env.pool)
    .await
    .unwrap();
    let revise_archived_same_room = env
        .disclosure_store
        .revise_pending_proposal(
            &owner,
            "dsc_s2_0001",
            ReviseDisclosureProposalRequest {
                replacement_disclosure_id: "dsc_s2_0002".to_owned(),
                proposed_summary: Some("After archive".to_owned()),
                destination_room_id: None,
                audience_scope: None,
                now: "2026-01-15T14:31:00Z".to_owned(),
                timestamp_epoch_ms: 1_768_489_260_000,
            },
        )
        .await;
    assert!(matches!(
        revise_archived_same_room,
        Err(DisclosureStoreError::Conflict {
            code: PrivacyConflictCode::PolicyChanged,
            ..
        })
    ));
}
