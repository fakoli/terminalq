use terminalq_domain::approval::{
    ApprovalBinding, ApprovalBindingSpec, ApprovalDecisionKind, ApprovalError, ApprovalId,
    ApprovalInvocation, ApprovalRequest, ApprovalStatus, CanonicalArgsDigest, DisclosureAudience,
    SINGLE_USE_MAX_USES,
};
use terminalq_domain::bot::{BotId, BotVersion, ProcessingDestination, ToolId, ToolVersion};
use terminalq_domain::bot_run::{
    BotRun, BotRunError, BotRunId, BotRunState, BudgetDimension, BudgetUsage, CancellationScope,
    ExecutionGeneration, MAX_RUN_TIME_BUDGET_MS, TurnBudget, TurnId,
};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::room::{ResourceId, RoomId};

fn human(id: &str) -> Principal {
    Principal::new(
        PrincipalId::parse(id).expect("valid principal id"),
        PrincipalKind::Human,
        "Resource Owner",
    )
    .expect("valid human")
}

fn bot_principal(id: &str) -> Principal {
    Principal::new(
        PrincipalId::parse(id).expect("valid principal id"),
        PrincipalKind::Bot,
        "Specialist Bot",
    )
    .expect("valid bot")
}

fn root_run(run_id: &str, turn_id: &str, bot_id: &str, budget: TurnBudget) -> BotRun {
    BotRun::new_root(
        BotRunId::parse(run_id).expect("run id"),
        TurnId::parse(turn_id).expect("turn id"),
        RoomId::parse("room_night_wire").expect("room id"),
        BotId::parse(bot_id).expect("bot id"),
        BotVersion::initial(),
        budget,
        Revision::new(1).expect("revision"),
    )
}

fn sample_digest(ch: char) -> CanonicalArgsDigest {
    let hex: String = std::iter::repeat_n(ch, 64).collect();
    CanonicalArgsDigest::parse(hex).expect("valid sha256 hex digest")
}

fn sample_binding_spec() -> ApprovalBindingSpec {
    ApprovalBindingSpec {
        tool_id: ToolId::parse("portfolio_inspect").unwrap(),
        tool_version: ToolVersion::parse("1.0.0").unwrap(),
        canonical_args_digest: sample_digest('a'),
        target: ResourceId::parse("res_portfolio_primary").unwrap(),
        acting_principal: PrincipalId::parse("prn_owner").unwrap(),
        disclosure_audience: DisclosureAudience::PrivateOwner(
            PrincipalId::parse("prn_owner").unwrap(),
        ),
        destination: ProcessingDestination::local_default(),
        expires_at_epoch_ms: 2_000_000,
        policy_revision: Revision::new(4).unwrap(),
        max_uses: SINGLE_USE_MAX_USES,
    }
}

fn matching_invocation(invoked_at_epoch_ms: u64) -> ApprovalInvocation {
    ApprovalInvocation {
        run_id: BotRunId::parse("run_01").unwrap(),
        tool_id: ToolId::parse("portfolio_inspect").unwrap(),
        tool_version: ToolVersion::parse("1.0.0").unwrap(),
        canonical_args_digest: sample_digest('a'),
        target: ResourceId::parse("res_portfolio_primary").unwrap(),
        acting_principal: PrincipalId::parse("prn_owner").unwrap(),
        disclosure_audience: DisclosureAudience::PrivateOwner(
            PrincipalId::parse("prn_owner").unwrap(),
        ),
        destination: ProcessingDestination::local_default(),
        invoked_at_epoch_ms,
        policy_revision: Revision::new(4).unwrap(),
    }
}

#[test]
fn bot_run_enforces_valid_state_transitions_and_rejects_illegal_ones() {
    let budget = TurnBudget::new(60_000, 8_000, 6, 2).expect("valid budget");
    let mut run = root_run("run_01", "turn_01", "bot_macro", budget);

    assert_eq!(run.state(), BotRunState::Queued);
    assert_eq!(run.execution_generation(), ExecutionGeneration::initial());

    // Illegal jumps from Queued.
    assert_eq!(
        run.transition_to(BotRunState::Completed),
        Err(BotRunError::IllegalStateTransition {
            from: BotRunState::Queued,
            to: BotRunState::Completed,
        })
    );
    assert_eq!(
        run.transition_to(BotRunState::AwaitingApproval),
        Err(BotRunError::IllegalStateTransition {
            from: BotRunState::Queued,
            to: BotRunState::AwaitingApproval,
        })
    );

    // Valid lifecycle: Queued -> Running -> AwaitingApproval -> Running -> Completed.
    run.transition_to(BotRunState::Running).unwrap();
    run.transition_to(BotRunState::AwaitingApproval).unwrap();

    // Cannot complete directly from AwaitingApproval or revert to Queued.
    assert_eq!(
        run.transition_to(BotRunState::Completed),
        Err(BotRunError::IllegalStateTransition {
            from: BotRunState::AwaitingApproval,
            to: BotRunState::Completed,
        })
    );
    assert_eq!(
        run.transition_to(BotRunState::Queued),
        Err(BotRunError::IllegalStateTransition {
            from: BotRunState::AwaitingApproval,
            to: BotRunState::Queued,
        })
    );

    run.transition_to(BotRunState::Running).unwrap();
    run.transition_to(BotRunState::Completed).unwrap();
    assert!(run.state().is_terminal());

    // Terminal state rejects all further transitions and budget mutations.
    for next in [
        BotRunState::Queued,
        BotRunState::Running,
        BotRunState::AwaitingApproval,
        BotRunState::Failed,
        BotRunState::Cancelled,
        BotRunState::TimedOut,
        BotRunState::Interrupted,
    ] {
        assert_eq!(
            run.transition_to(next),
            Err(BotRunError::IllegalStateTransition {
                from: BotRunState::Completed,
                to: next,
            })
        );
    }
    assert_eq!(
        run.consume_budget(BudgetUsage {
            elapsed_ms: 10,
            tokens_used: 10,
            tool_calls_used: 0,
        }),
        Err(BotRunError::RunNotActive {
            state: BotRunState::Completed,
        })
    );
}

#[test]
fn turn_budget_enforces_120s_cap_consumption_and_blocks_handoff_expansions() {
    // 120s cap enforced fail-closed.
    assert!(TurnBudget::new(MAX_RUN_TIME_BUDGET_MS, 10_000, 4, 2).is_ok());
    assert_eq!(
        TurnBudget::new(MAX_RUN_TIME_BUDGET_MS + 1, 10_000, 4, 2),
        Err(BotRunError::TimeBudgetExceedsCap {
            requested_ms: MAX_RUN_TIME_BUDGET_MS + 1,
            max_ms: MAX_RUN_TIME_BUDGET_MS,
        })
    );

    let budget = TurnBudget::new(60_000, 4_000, 4, 2).unwrap();
    let mut parent = root_run("run_parent", "turn_02", "bot_lead", budget);

    // Parent must be Running before spawning a handoff.
    let child_req = TurnBudget::new(30_000, 2_000, 2, 1).unwrap();
    assert_eq!(
        parent.spawn_handoff(
            BotRunId::parse("run_child").unwrap(),
            BotId::parse("bot_risk").unwrap(),
            BotVersion::initial(),
            child_req,
        ),
        Err(BotRunError::HandoffRequiresRunningParent {
            state: BotRunState::Queued,
        })
    );

    parent.transition_to(BotRunState::Running).unwrap();
    parent
        .consume_budget(BudgetUsage {
            elapsed_ms: 15_000,
            tokens_used: 1_500,
            tool_calls_used: 1,
        })
        .unwrap();
    assert_eq!(parent.budget().remaining_time_ms(), 45_000);
    assert_eq!(parent.budget().remaining_tokens(), 2_500);
    assert_eq!(parent.budget().remaining_tool_calls(), 3);

    // Exhausting any budget dimension fails closed without mutating remaining budget.
    assert_eq!(
        parent.consume_budget(BudgetUsage {
            elapsed_ms: 0,
            tokens_used: 2_501,
            tool_calls_used: 0,
        }),
        Err(BotRunError::BudgetExhausted {
            dimension: BudgetDimension::Tokens,
            requested: 2_501,
            remaining: 2_500,
        })
    );

    // Reject handoff budget expansion across every dimension.
    assert_eq!(
        parent.spawn_handoff(
            BotRunId::parse("run_child_time").unwrap(),
            BotId::parse("bot_risk").unwrap(),
            BotVersion::initial(),
            TurnBudget::new(45_001, 2_000, 2, 1).unwrap(),
        ),
        Err(BotRunError::HandoffBudgetExpansion {
            dimension: BudgetDimension::TimeMs,
            requested: 45_001,
            parent_remaining: 45_000,
        })
    );
    assert_eq!(
        parent.spawn_handoff(
            BotRunId::parse("run_child_tokens").unwrap(),
            BotId::parse("bot_risk").unwrap(),
            BotVersion::initial(),
            TurnBudget::new(40_000, 2_501, 2, 1).unwrap(),
        ),
        Err(BotRunError::HandoffBudgetExpansion {
            dimension: BudgetDimension::Tokens,
            requested: 2_501,
            parent_remaining: 2_500,
        })
    );
    assert_eq!(
        parent.spawn_handoff(
            BotRunId::parse("run_child_tools").unwrap(),
            BotId::parse("bot_risk").unwrap(),
            BotVersion::initial(),
            TurnBudget::new(40_000, 2_000, 4, 1).unwrap(),
        ),
        Err(BotRunError::HandoffBudgetExpansion {
            dimension: BudgetDimension::ToolCalls,
            requested: 4,
            parent_remaining: 3,
        })
    );
    assert_eq!(
        parent.spawn_handoff(
            BotRunId::parse("run_child_hops").unwrap(),
            BotId::parse("bot_risk").unwrap(),
            BotVersion::initial(),
            TurnBudget::new(40_000, 2_000, 2, 2).unwrap(),
        ),
        Err(BotRunError::HandoffBudgetExpansion {
            dimension: BudgetDimension::Handoffs,
            requested: 2,
            parent_remaining: 1,
        })
    );

    // Valid handoff succeeds and strictly deducts delegated budgets from parent (F001).
    let mut child = parent
        .spawn_handoff(
            BotRunId::parse("run_child_ok").unwrap(),
            BotId::parse("bot_risk").unwrap(),
            BotVersion::initial(),
            TurnBudget::new(30_000, 2_000, 2, 0).unwrap(),
        )
        .expect("valid handoff");
    assert_eq!(parent.budget().remaining_time_ms(), 15_000);
    assert_eq!(parent.budget().remaining_tokens(), 500);
    assert_eq!(parent.budget().remaining_tool_calls(), 1);
    assert_eq!(parent.budget().remaining_handoffs(), 1);
    assert_eq!(child.parent_run_id(), Some(parent.run_id()));
    assert_eq!(child.root_run_id(), parent.root_run_id());
    assert_eq!(child.turn_id(), parent.turn_id());

    // Sibling handoff cannot exceed parent's post-deduction remaining budget.
    assert_eq!(
        parent.spawn_handoff(
            BotRunId::parse("run_sibling_over").unwrap(),
            BotId::parse("bot_extra").unwrap(),
            BotVersion::initial(),
            TurnBudget::new(10_000, 501, 1, 0).unwrap(),
        ),
        Err(BotRunError::HandoffBudgetExpansion {
            dimension: BudgetDimension::Tokens,
            requested: 501,
            parent_remaining: 500,
        })
    );

    // Delegating sub-handoff capacity deducts 1 + child.remaining_handoffs from parent,
    // preventing 2^H - 1 exponential handoff amplification across the tree.
    let mut tree_parent = root_run(
        "run_tree_root",
        "turn_tree",
        "bot_lead",
        TurnBudget::new(60_000, 4_000, 4, 2).unwrap(),
    );
    tree_parent.transition_to(BotRunState::Running).unwrap();
    let mut tree_child = tree_parent
        .spawn_handoff(
            BotRunId::parse("run_tree_c1").unwrap(),
            BotId::parse("bot_risk").unwrap(),
            BotVersion::initial(),
            TurnBudget::new(40_000, 3_000, 3, 1).unwrap(),
        )
        .expect("handoff with 1 sub-handoff");
    assert_eq!(tree_parent.budget().remaining_handoffs(), 0);
    assert_eq!(tree_parent.budget().remaining_time_ms(), 20_000);
    assert_eq!(tree_parent.budget().remaining_tokens(), 1_000);
    assert_eq!(tree_parent.budget().remaining_tool_calls(), 1);
    assert_eq!(
        tree_parent.spawn_handoff(
            BotRunId::parse("run_tree_c2").unwrap(),
            BotId::parse("bot_extra").unwrap(),
            BotVersion::initial(),
            TurnBudget::new(10_000, 500, 1, 0).unwrap(),
        ),
        Err(BotRunError::BudgetExhausted {
            dimension: BudgetDimension::Handoffs,
            requested: 1,
            remaining: 0,
        })
    );
    tree_child.transition_to(BotRunState::Running).unwrap();
    let _grandchild = tree_child
        .spawn_handoff(
            BotRunId::parse("run_tree_gc1").unwrap(),
            BotId::parse("bot_extra").unwrap(),
            BotVersion::initial(),
            TurnBudget::new(20_000, 1_500, 1, 0).unwrap(),
        )
        .expect("single permitted grandchild handoff");
    assert_eq!(tree_child.budget().remaining_handoffs(), 0);

    // Child with 0 remaining handoffs cannot delegate further.
    child.transition_to(BotRunState::Running).unwrap();
    assert_eq!(
        child.spawn_handoff(
            BotRunId::parse("run_grandchild").unwrap(),
            BotId::parse("bot_extra").unwrap(),
            BotVersion::initial(),
            TurnBudget::new(10_000, 500, 1, 0).unwrap(),
        ),
        Err(BotRunError::BudgetExhausted {
            dimension: BudgetDimension::Handoffs,
            requested: 1,
            remaining: 0,
        })
    );
}

#[test]
fn execution_generation_fencing_scoped_cancellation_and_interrupted_recovery_fail_closed() {
    let budget = TurnBudget::new(60_000, 5_000, 3, 2).unwrap();
    let mut parent = root_run("run_branch_a", "turn_03", "bot_alpha", budget);
    parent.transition_to(BotRunState::Running).unwrap();
    let initial_gen = parent.execution_generation();
    assert!(parent.validate_output_generation(initial_gen).is_ok());

    let mut child = parent
        .spawn_handoff(
            BotRunId::parse("run_branch_a_child").unwrap(),
            BotId::parse("bot_beta").unwrap(),
            BotVersion::initial(),
            TurnBudget::new(30_000, 2_000, 1, 0).unwrap(),
        )
        .unwrap();
    child.transition_to(BotRunState::Running).unwrap();
    let child_gen = child.execution_generation();

    let mut unrelated = root_run("run_branch_b", "turn_03", "bot_gamma", budget);
    unrelated.transition_to(BotRunState::Running).unwrap();

    // Branch cancellation cancels parent + child, advances generations, and leaves unrelated branch intact.
    let branch_scope = CancellationScope::Branch {
        root_run_id: parent.root_run_id().clone(),
    };
    assert_eq!(parent.cancel_if_in_scope(&branch_scope), Ok(true));
    assert_eq!(child.cancel_if_in_scope(&branch_scope), Ok(true));
    assert_eq!(unrelated.cancel_if_in_scope(&branch_scope), Ok(false));

    assert_eq!(parent.state(), BotRunState::Cancelled);
    assert_eq!(child.state(), BotRunState::Cancelled);
    assert_eq!(unrelated.state(), BotRunState::Running);

    // Late outputs from superseded execution generations are rejected fail-closed.
    assert_eq!(
        parent.validate_output_generation(initial_gen),
        Err(BotRunError::StaleExecutionGeneration {
            expected: ExecutionGeneration::new(2).unwrap(),
            actual: initial_gen,
        })
    );
    assert_eq!(
        child.validate_output_generation(child_gen),
        Err(BotRunError::StaleExecutionGeneration {
            expected: ExecutionGeneration::new(2).unwrap(),
            actual: child_gen,
        })
    );

    // Explicit generation fence during active execution rejects prior generation.
    let prev_unrelated_gen = unrelated.execution_generation();
    let next_unrelated_gen = unrelated.advance_execution_generation().unwrap();
    assert_eq!(
        unrelated.validate_output_generation(prev_unrelated_gen),
        Err(BotRunError::StaleExecutionGeneration {
            expected: next_unrelated_gen,
            actual: prev_unrelated_gen,
        })
    );
    assert!(
        unrelated
            .validate_output_generation(next_unrelated_gen)
            .is_ok()
    );

    // Interrupted run with uncertain external effects refuses silent retry; clean interruption permits recovery.
    let mut uncertain = root_run("run_uncertain", "turn_04", "bot_alpha", budget);
    uncertain.transition_to(BotRunState::Running).unwrap();
    let uncertain_gen = uncertain.mark_interrupted(true).unwrap();
    assert_eq!(uncertain_gen, ExecutionGeneration::new(2).unwrap());
    assert!(uncertain.has_uncertain_external_effect());
    assert_eq!(
        uncertain.require_safe_recovery(),
        Err(BotRunError::UncertainExternalEffectBlocksRetry {
            run_id: uncertain.run_id().clone(),
        })
    );

    // Direct transition_to(Interrupted) fails closed on recovery without explicit attestation (F003).
    let mut direct_interrupted = root_run("run_direct_int", "turn_04", "bot_alpha", budget);
    direct_interrupted
        .transition_to(BotRunState::Running)
        .unwrap();
    direct_interrupted
        .transition_to(BotRunState::Interrupted)
        .unwrap();
    assert!(direct_interrupted.has_uncertain_external_effect());
    assert_eq!(
        direct_interrupted.require_safe_recovery(),
        Err(BotRunError::UncertainExternalEffectBlocksRetry {
            run_id: direct_interrupted.run_id().clone(),
        })
    );

    let mut clean_interrupted = root_run("run_clean_int", "turn_04", "bot_alpha", budget);
    clean_interrupted
        .transition_to(BotRunState::Running)
        .unwrap();
    clean_interrupted.mark_interrupted(false).unwrap();
    assert!(clean_interrupted.require_safe_recovery().is_ok());
}

#[test]
fn approval_enforces_single_use_exact_binding_and_refuses_bot_self_approval() {
    let owner = human("prn_owner");
    let bot = bot_principal("prn_bot_wire");

    // Standing approvals (max_uses != 1) fail closed.
    for invalid_max_uses in [0, 2, 10] {
        let mut spec = sample_binding_spec();
        spec.max_uses = invalid_max_uses;
        assert_eq!(
            ApprovalBinding::new(spec),
            Err(ApprovalError::StandingApprovalForbidden {
                requested_max_uses: invalid_max_uses,
            })
        );
    }

    // Canonical arguments digest must be 64-char lowercase hex.
    assert!(CanonicalArgsDigest::parse("abcd").is_err());
    assert!(CanonicalArgsDigest::parse("A".repeat(64)).is_err());
    assert!(CanonicalArgsDigest::parse("g".repeat(64)).is_err());

    // SQLite i64::MAX upper bound on expiry and decision timestamps (F008).
    let mut overflow_expiry = sample_binding_spec();
    overflow_expiry.expires_at_epoch_ms = (i64::MAX as u64) + 1;
    assert_eq!(
        ApprovalBinding::new(overflow_expiry),
        Err(ApprovalError::InvalidExpiry)
    );

    let binding = ApprovalBinding::new(sample_binding_spec()).expect("valid single-use binding");

    // Cannot create an already-expired approval request.
    assert_eq!(
        ApprovalRequest::new(
            ApprovalId::parse("apr_expired").unwrap(),
            BotRunId::parse("run_01").unwrap(),
            binding.clone(),
            2_000_000,
        ),
        Err(ApprovalError::AlreadyExpiredAtCreation {
            created_at_epoch_ms: 2_000_000,
            expires_at_epoch_ms: 2_000_000,
        })
    );

    let mut request = ApprovalRequest::new(
        ApprovalId::parse("apr_01").unwrap(),
        BotRunId::parse("run_01").unwrap(),
        binding,
        1_000_000,
    )
    .expect("pending approval");

    // Invocation fails before approval.
    assert_eq!(
        request.validate_invocation(&matching_invocation(1_500_000)),
        Err(ApprovalError::NotApproved {
            status: ApprovalStatus::Pending,
        })
    );

    // Bot self-approval (and bot denial) fails closed without changing status.
    assert_eq!(
        request.apply_decision(
            &bot,
            ApprovalDecisionKind::Approve,
            1_100_000,
            Revision::new(4).unwrap(),
        ),
        Err(ApprovalError::BotSelfApprovalForbidden {
            principal: bot.id().clone(),
        })
    );
    assert_eq!(request.status(), ApprovalStatus::Pending);

    // Human decision with wrong policy revision or after expiry fails closed.
    assert_eq!(
        request.apply_decision(
            &owner,
            ApprovalDecisionKind::Approve,
            1_100_000,
            Revision::new(5).unwrap(),
        ),
        Err(ApprovalError::PolicyRevisionMismatch {
            expected: Revision::new(4).unwrap(),
            actual: Revision::new(5).unwrap(),
        })
    );
    assert_eq!(
        request.apply_decision(
            &owner,
            ApprovalDecisionKind::Approve,
            2_000_000,
            Revision::new(4).unwrap(),
        ),
        Err(ApprovalError::Expired {
            now_epoch_ms: 2_000_000,
            expires_at_epoch_ms: 2_000_000,
        })
    );

    // Valid human approval succeeds.
    request
        .apply_decision(
            &owner,
            ApprovalDecisionKind::Approve,
            1_200_000,
            Revision::new(4).unwrap(),
        )
        .expect("human approval");
    assert_eq!(request.status(), ApprovalStatus::Approved);

    // Every bound field mismatch fails closed without consuming allowance (including run_id, F002).
    let mut bad_run_id = matching_invocation(1_500_000);
    bad_run_id.run_id = BotRunId::parse("run_02").unwrap();
    assert!(matches!(
        request.validate_and_consume(&bad_run_id),
        Err(ApprovalError::RunIdMismatch { .. })
    ));

    let mut bad_tool_id = matching_invocation(1_500_000);
    bad_tool_id.tool_id = ToolId::parse("doc_retrieve").unwrap();
    assert!(matches!(
        request.validate_and_consume(&bad_tool_id),
        Err(ApprovalError::ToolIdMismatch { .. })
    ));

    let mut bad_version = matching_invocation(1_500_000);
    bad_version.tool_version = ToolVersion::parse("1.0.1").unwrap();
    assert!(matches!(
        request.validate_and_consume(&bad_version),
        Err(ApprovalError::ToolVersionMismatch { .. })
    ));

    let mut bad_digest = matching_invocation(1_500_000);
    bad_digest.canonical_args_digest = sample_digest('b');
    assert!(matches!(
        request.validate_and_consume(&bad_digest),
        Err(ApprovalError::CanonicalArgsDigestMismatch { .. })
    ));

    let mut bad_target = matching_invocation(1_500_000);
    bad_target.target = ResourceId::parse("res_portfolio_other").unwrap();
    assert!(matches!(
        request.validate_and_consume(&bad_target),
        Err(ApprovalError::TargetMismatch { .. })
    ));

    let mut bad_principal = matching_invocation(1_500_000);
    bad_principal.acting_principal = PrincipalId::parse("prn_other").unwrap();
    assert!(matches!(
        request.validate_and_consume(&bad_principal),
        Err(ApprovalError::ActingPrincipalMismatch { .. })
    ));

    let mut bad_audience = matching_invocation(1_500_000);
    bad_audience.disclosure_audience =
        DisclosureAudience::Room(RoomId::parse("room_night_wire").unwrap());
    assert!(matches!(
        request.validate_and_consume(&bad_audience),
        Err(ApprovalError::DisclosureAudienceMismatch { .. })
    ));

    let mut bad_destination = matching_invocation(1_500_000);
    bad_destination.destination = ProcessingDestination::external("external_cluster").unwrap();
    assert!(matches!(
        request.validate_and_consume(&bad_destination),
        Err(ApprovalError::DestinationMismatch { .. })
    ));

    let mut bad_policy = matching_invocation(1_500_000);
    bad_policy.policy_revision = Revision::new(9).unwrap();
    assert!(matches!(
        request.validate_and_consume(&bad_policy),
        Err(ApprovalError::PolicyRevisionMismatch { .. })
    ));

    let expired_inv = matching_invocation(2_000_000);
    assert!(matches!(
        request.validate_and_consume(&expired_inv),
        Err(ApprovalError::Expired { .. })
    ));

    // Allowance is still unconsumed after failed checks.
    assert_eq!(request.uses_consumed(), 0);
    assert_eq!(request.status(), ApprovalStatus::Approved);

    // Exact match redeems the single use and transitions to Consumed.
    let valid_inv = matching_invocation(1_500_000);
    request
        .validate_and_consume(&valid_inv)
        .expect("single-use redemption");
    assert_eq!(request.uses_consumed(), 1);
    assert_eq!(request.status(), ApprovalStatus::Consumed);

    // Second redemption attempt fails closed.
    assert_eq!(
        request.validate_and_consume(&valid_inv),
        Err(ApprovalError::AllowanceExhausted {
            max_uses: 1,
            uses_consumed: 1,
        })
    );
    assert_eq!(
        request.cancel(),
        Err(ApprovalError::CannotCancelInState {
            status: ApprovalStatus::Consumed,
        })
    );
}
