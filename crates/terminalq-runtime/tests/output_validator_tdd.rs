//! TDD suite for grounded `OutputValidator` and `CompletionPolicy`
//! (`terminalq-03-runtime:T312`, R015, R016, D003).
//!
//! Verifies:
//! - Grounded contributions with authorized `EvidenceEnvelope`s, traceable
//!   `terminalq-finance` `CalculationLineage`, observation/interpretation
//!   separation, conflicting evidence preservation, and deterministic
//!   structured `DISSENT:` callsign attribution
//! - Rejection and policy-bounded correction retries for malformed outputs,
//!   invented/unauthorized/revoked citations, revoked calculation inputs,
//!   ungrounded numbers, forbidden private content, omitted conflicts, and
//!   unlinked or misattributed dissent
//! - Strict completion on Night Wire / synthesis rooms vs. clearly marked
//!   partial coverage in permissive rooms
//! - Strict refusal to represent synthetic, stale, or unavailable data as
//!   current live evidence

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::json;
use terminalq_domain::approval::DisclosureAudience;
use terminalq_domain::bot::{BotId, BotOutputType, BotVersion, ToolId, ToolVersion};
use terminalq_domain::bot_run::{BotRunId, ExecutionGeneration};
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::room::RoomId;
use terminalq_finance::demo_holdings;
use terminalq_runtime::execution::{
    AuthorizedEvidence, CompletionDecision, CompletionPolicy, CompletionPolicyConfig,
    EvidenceFreshnessLabel, ExecutionPlan, GroundingContext, KnownConflict, KnownContribution,
    OutputValidator, PlannedSource, RoomCompletionProfile, RunTerminalFailure, SourceOutcome,
    ValidationAttemptOutcome, ValidationIssueCode, ValidationPolicy, parse_structured_dissent_line,
};
use terminalq_runtime::tools::{
    CacheStatus, DocumentRecord, EvidenceEnvelope, EvidenceId, EvidenceRecordStatus,
    EvidenceSourceKind, EvidenceVisibility, ExecutionMode, INITIAL_READONLY_TOOL_VERSION,
    InMemoryDocumentProvider, InMemoryEvidenceStatusResolver, ReadOnlyToolSuite, SourceReference,
    StaticPortfolioProvider, TOOL_ID_DETERMINISTIC_CALCULATE, ToolCallId, ToolInvocationRequest,
    ToolManifestRegistry, register_initial_readonly_manifests,
};
use terminalq_store::bot_runs::CompletionOutcome;

const T0_RFC3339: &str = "2026-01-10T09:00:00Z";
const T1_RFC3339: &str = "2026-01-10T09:05:00Z";
const STALE_OBS_RFC3339: &str = "2026-01-09T09:00:00Z";

fn room_id(s: &str) -> RoomId {
    RoomId::parse(s).unwrap()
}

fn run_id(s: &str) -> BotRunId {
    BotRunId::parse(s).unwrap()
}

fn bot_id(s: &str) -> BotId {
    BotId::parse(s).unwrap()
}

fn ev_id(s: &str) -> EvidenceId {
    EvidenceId::parse(s).unwrap()
}

fn principal_id(s: &str) -> PrincipalId {
    PrincipalId::parse(s).unwrap()
}

fn human(id: &str, name: &str) -> Principal {
    Principal::new(principal_id(id), PrincipalKind::Human, name).unwrap()
}

fn make_doc_envelope(
    id: &str,
    call_id: &str,
    excerpt: &str,
    visibility: EvidenceVisibility,
    execution_mode: ExecutionMode,
    cache_status: CacheStatus,
    observation_time: &str,
) -> EvidenceEnvelope {
    EvidenceEnvelope {
        call_id: ToolCallId::parse(call_id).unwrap(),
        evidence_id: ev_id(id),
        run_id: run_id("run_val_1"),
        tool_id: ToolId::parse("document_retrieve").unwrap(),
        tool_version: ToolVersion::parse(INITIAL_READONLY_TOOL_VERSION).unwrap(),
        effect_class: terminalq_runtime::tools::ToolEffectClass::ReadOnly,
        source_refs: vec![
            SourceReference::new(
                format!("synthetic://docs/{id}"),
                "Desk Filing Library",
                EvidenceSourceKind::Document,
                None,
            )
            .unwrap(),
        ],
        observation_time: observation_time.to_owned(),
        retrieved_at: T1_RFC3339.to_owned(),
        execution_mode,
        cache_status,
        warnings: Vec::new(),
        visibility,
        confidence: None,
        revoked: false,
        redacted_reason: None,
        calculation_lineage: None,
        output: json!({
            "document_id": id,
            "excerpt": excerpt,
            "revenue_usd": 125000,
            "margin_pct": 42.5
        }),
    }
}

fn make_server_calculation_envelope(
    calc_ev_id: &str,
    input_ev_id: &str,
    visibility: EvidenceVisibility,
) -> EvidenceEnvelope {
    let operator = human("prn_op", "Operator");
    let mut reg = ToolManifestRegistry::new();
    register_initial_readonly_manifests(&mut reg, &operator, T0_RFC3339).unwrap();
    let doc_provider = Arc::new(InMemoryDocumentProvider::new(
        Vec::<DocumentRecord>::new(),
        CacheStatus::CacheHit,
        EvidenceVisibility::Room,
    ));
    let portfolio_provider = Arc::new(StaticPortfolioProvider::demo("pf_demo", T0_RFC3339));
    let suite = ReadOnlyToolSuite::with_initial_tools(doc_provider, portfolio_provider);

    let req = ToolInvocationRequest {
        call_id: ToolCallId::parse("tc_calc_1").unwrap(),
        evidence_id: ev_id(calc_ev_id),
        run_id: run_id("run_val_1"),
        tool_id: ToolId::parse(TOOL_ID_DETERMINISTIC_CALCULATE).unwrap(),
        tool_version: ToolVersion::parse(INITIAL_READONLY_TOOL_VERSION).unwrap(),
        execution_mode: ExecutionMode::Synthetic,
        retrieved_at: T1_RFC3339.to_owned(),
        input: json!({
            "operation": "cap_policy_check",
            "input_evidence_ids": [input_ev_id],
            "as_of": T0_RFC3339,
            "input_visibility": visibility,
            "currency": "USD",
            "holdings": demo_holdings(),
            "risk_band": "balanced"
        }),
    };
    suite
        .execute(&reg, &req)
        .expect("server calculation succeeds")
}

fn base_context() -> GroundingContext {
    let rm = room_id("rm_nightwire");
    GroundingContext::new(
        rm.clone(),
        run_id("run_val_1"),
        bot_id("bot_synth"),
        BotVersion::initial(),
        ExecutionGeneration::initial(),
        DisclosureAudience::Room(rm),
    )
}

#[test]
fn commits_valid_grounded_draft_with_calculation_lineage_conflicts_and_dissent() {
    let rm = room_id("rm_nightwire");
    let ev_filing = make_doc_envelope(
        "ev_filing_1",
        "tc_doc_1",
        "Quarterly filing shows $125,000 revenue and 42.5% gross margin.",
        EvidenceVisibility::Room,
        ExecutionMode::Synthetic,
        CacheStatus::CacheHit,
        T0_RFC3339,
    );
    let ev_alt = make_doc_envelope(
        "ev_alt_2",
        "tc_doc_2",
        "Desk update notes 38.0% adjusted margin excluding deferred credits.",
        EvidenceVisibility::Room,
        ExecutionMode::Synthetic,
        CacheStatus::CacheHit,
        T0_RFC3339,
    );
    let ev_calc =
        make_server_calculation_envelope("ev_calc_cap", "ev_filing_1", EvidenceVisibility::Room);
    let calc_id = ev_calc
        .calculation_lineage
        .as_ref()
        .expect("server calculation has lineage")
        .calculation_id
        .as_str()
        .to_owned();
    let cap_pct = ev_calc.output["result"]["cap_pct"]
        .as_u64()
        .expect("cap_pct present");

    let ctx = base_context()
        .with_evidence(AuthorizedEvidence::room_authorized(ev_filing, rm.clone()))
        .with_evidence(AuthorizedEvidence::room_authorized(ev_alt, rm.clone()))
        .with_evidence(AuthorizedEvidence::room_authorized(ev_calc, rm))
        .with_known_contribution(KnownContribution {
            contribution_id: "contrib_risk_1".to_owned(),
            author_callsign: "RISK".to_owned(),
            author_principal_id: principal_id("prn_bot_risk"),
            stance: Some("objection".to_owned()),
            evidence_ids: vec![ev_id("ev_alt_2")],
            is_dissent: true,
        })
        .with_required_conflict(KnownConflict {
            conflict_id: "conf_margin".to_owned(),
            left_evidence_id: ev_id("ev_filing_1"),
            right_evidence_id: ev_id("ev_alt_2"),
            summary: "Reported vs adjusted margin diverges".to_owned(),
        });

    let payload = json!({
        "summary": format!("Revenue is $125,000 under a {cap_pct}% balanced cap."),
        "observations": [
            {
                "text": "Quarterly filing reports $125,000 revenue and 42.5% gross margin.",
                "evidence_ids": ["ev_filing_1"]
            },
            {
                "text": format!("Server cap policy check applies a {cap_pct}% single-name cap."),
                "evidence_ids": ["ev_calc_cap"],
                "calculation_id": calc_id,
                "numerical_claims": [
                    {
                        "label": "single_name_cap",
                        "value": format!("{cap_pct}%"),
                        "unit": "pct",
                        "evidence_id": "ev_calc_cap",
                        "calculation_id": calc_id
                    }
                ]
            }
        ],
        "interpretations": [
            {
                "text": "Margin stability warrants monitoring while deferred credits normalize.",
                "supporting_evidence_ids": ["ev_filing_1", "ev_alt_2"],
                "based_on_observations": [0, 1]
            },
            {
                "text": "DISSENT:RISK(contrib_risk_1)[ev_alt_2]: Adjusted margin at 38.0% signals tighter operating leverage.",
                "supporting_evidence_ids": ["ev_alt_2"],
                "based_on_observations": [0]
            }
        ],
        "conflicts": [
            {
                "conflict_id": "conf_margin",
                "left_evidence_id": "ev_filing_1",
                "right_evidence_id": "ev_alt_2",
                "summary": "42.5% headline gross margin conflicts with 38.0% adjusted margin."
            }
        ],
        "citations": ["ev_filing_1", "ev_alt_2", "ev_calc_cap"]
    });

    let validator = OutputValidator::default();
    let outcome = validator.evaluate_attempt(0, BotOutputType::Contribution, &payload, &ctx, None);
    let ValidationAttemptOutcome::Committed(committed) = outcome else {
        panic!("expected grounded draft to commit, got: {outcome:?}");
    };

    assert_eq!(committed.observations.len(), 2);
    assert_eq!(committed.interpretations.len(), 2);
    assert_eq!(committed.conflicts.len(), 1);
    assert_eq!(committed.calculation_lineages.len(), 1);
    assert_eq!(
        committed.calculation_lineages[0].calculation_id.as_str(),
        calc_id
    );
    assert_eq!(committed.numerical_values.len(), 1);
    assert!(committed.numerical_values[0].server_calculated);
    assert_eq!(committed.dissent_links.len(), 1);
    assert_eq!(committed.dissent_links[0].callsign, "RISK");
    assert_eq!(
        committed.dissent_links[0].originating_contribution_id,
        "contrib_risk_1"
    );
    assert_eq!(
        committed.dissent_links[0].originating_principal_id,
        principal_id("prn_bot_risk")
    );
    assert!(
        committed.dissent_links[0]
            .rendered_attribution
            .starts_with("DISSENT:RISK(contrib_risk_1): ")
    );
}

#[test]
fn validates_compact_local_anvil_contribution_and_calculation_report_schemas() {
    let rm = room_id("rm_nightwire");
    let ev_filing = make_doc_envelope(
        "ev_doc_compact",
        "tc_doc_compact",
        "Compact memo notes $125,000 revenue.",
        EvidenceVisibility::Room,
        ExecutionMode::Synthetic,
        CacheStatus::CacheHit,
        T0_RFC3339,
    );
    let ev_calc = make_server_calculation_envelope(
        "ev_calc_compact",
        "ev_doc_compact",
        EvidenceVisibility::Room,
    );
    let cap_pct = ev_calc.output["result"]["cap_pct"].as_u64().unwrap();

    let ctx = base_context()
        .with_evidence(AuthorizedEvidence::room_authorized(ev_filing, rm.clone()))
        .with_evidence(AuthorizedEvidence::room_authorized(ev_calc, rm));

    let validator = OutputValidator::default();

    let compact_contrib = json!({
        "summary": "Filing reports $125,000 revenue.",
        "observations": ["Revenue stands at $125,000 per the filing."],
        "interpretations": ["Top-line scale remains steady."],
        "citations": ["ev_doc_compact"]
    });
    let committed = validator
        .validate_value(BotOutputType::Contribution, &compact_contrib, &ctx, None)
        .expect("compact Contribution schema validates");
    assert_eq!(committed.observations.len(), 1);
    assert_eq!(committed.interpretations.len(), 1);

    let compact_calc = json!({
        "summary": format!("Balanced cap is {cap_pct}%."),
        "calculations": [
            { "label": "cap_pct", "value": format!("{cap_pct}%"), "unit": "pct" }
        ],
        "citations": ["ev_calc_compact"]
    });
    let committed_calc = validator
        .validate_value(BotOutputType::CalculationReport, &compact_calc, &ctx, None)
        .expect("compact CalculationReport schema validates");
    assert_eq!(committed_calc.calculation_lineages.len(), 1);
    assert_eq!(committed_calc.numerical_values.len(), 1);
    assert!(committed_calc.numerical_values[0].server_calculated);
}

#[test]
fn withholds_invented_unauthorized_and_revoked_citations_with_bounded_retry_limit() {
    let rm = room_id("rm_nightwire");
    let other_rm = room_id("rm_other");
    let owner = principal_id("usr_alice");

    let ev_valid = make_doc_envelope(
        "ev_valid",
        "tc_1",
        "Authorized room filing reports $125,000 revenue.",
        EvidenceVisibility::Room,
        ExecutionMode::Synthetic,
        CacheStatus::CacheHit,
        T0_RFC3339,
    );
    let ev_private = make_doc_envelope(
        "ev_private",
        "tc_2",
        "SECRET_TAX_LOT_NOTE: confidential private owner data.",
        EvidenceVisibility::PrivateOwner,
        ExecutionMode::Synthetic,
        CacheStatus::CacheHit,
        T0_RFC3339,
    );
    let ev_cross_room = make_doc_envelope(
        "ev_cross_room",
        "tc_3",
        "Other room memo.",
        EvidenceVisibility::Room,
        ExecutionMode::Synthetic,
        CacheStatus::CacheHit,
        T0_RFC3339,
    );
    let mut ev_revoked = make_doc_envelope(
        "ev_revoked",
        "tc_4",
        "Previously available memo.",
        EvidenceVisibility::Room,
        ExecutionMode::Synthetic,
        CacheStatus::CacheHit,
        T0_RFC3339,
    );
    ev_revoked
        .redact_after_revocation("owner revoked source")
        .unwrap();

    let ctx = base_context()
        .with_evidence(AuthorizedEvidence::room_authorized(ev_valid, rm))
        .with_evidence(AuthorizedEvidence::private_owner(ev_private, owner, false))
        .with_evidence(AuthorizedEvidence::room_authorized(ev_cross_room, other_rm))
        .with_evidence(AuthorizedEvidence {
            envelope: ev_revoked,
            authorized_for_audience: true,
            origin_room_id: Some(room_id("rm_nightwire")),
            owner_principal_id: None,
        });

    // Policy permits at most 1 bounded retry (attempts 0 and 1 max).
    let validator = OutputValidator::new(ValidationPolicy::default().with_max_retries(1));

    // 1. Invented citation -> RetryRequired on attempt 0, FailedExplicitly on attempt 1.
    let invented_draft = json!({
        "summary": "Claim cites an invented envelope.",
        "observations": ["Revenue is $125,000."],
        "interpretations": [],
        "citations": ["ev_hallucinated_999"]
    });
    match validator.evaluate_attempt(0, BotOutputType::Contribution, &invented_draft, &ctx, None) {
        ValidationAttemptOutcome::RetryRequired {
            attempt_index,
            remaining_retries,
            failure,
            correction_feedback,
        } => {
            assert_eq!(attempt_index, 0);
            assert_eq!(remaining_retries, 0);
            assert!(failure.has_code(ValidationIssueCode::InventedCitation));
            assert!(correction_feedback.contains("invented_citation"));
        }
        other => panic!("expected RetryRequired on attempt 0, got {other:?}"),
    }
    match validator.evaluate_attempt(1, BotOutputType::Contribution, &invented_draft, &ctx, None) {
        ValidationAttemptOutcome::FailedExplicitly {
            attempts_made,
            failure,
        } => {
            assert_eq!(attempts_made, 2);
            assert!(failure.has_code(ValidationIssueCode::InventedCitation));
        }
        other => panic!("expected FailedExplicitly after retry budget exhausted, got {other:?}"),
    }

    // 2. Unauthorized private-owner citation -> withheld without leaking private payload.
    let private_draft = json!({
        "summary": "Cites private owner note in room.",
        "observations": ["Private note cited."],
        "interpretations": [],
        "citations": ["ev_private"]
    });
    match validator.evaluate_attempt(0, BotOutputType::Contribution, &private_draft, &ctx, None) {
        ValidationAttemptOutcome::RetryRequired {
            failure,
            correction_feedback,
            ..
        } => {
            assert!(failure.has_code(ValidationIssueCode::UnauthorizedCitation));
            assert!(!correction_feedback.contains("SECRET_TAX_LOT_NOTE"));
        }
        other => panic!("expected UnauthorizedCitation withholding, got {other:?}"),
    }

    // 3. Cross-room citation -> withheld as UnauthorizedCitation.
    let cross_room_draft = json!({
        "summary": "Cites another room's memo.",
        "observations": ["Cross room memo cited."],
        "interpretations": [],
        "citations": ["ev_cross_room"]
    });
    let cross_err = validator
        .validate_value(BotOutputType::Contribution, &cross_room_draft, &ctx, None)
        .expect_err("cross-room citation must fail");
    assert!(cross_err.has_code(ValidationIssueCode::UnauthorizedCitation));

    // 4. Revoked citation -> withheld as RevokedCitation.
    let revoked_draft = json!({
        "summary": "Cites revoked memo.",
        "observations": ["Revoked memo cited."],
        "interpretations": [],
        "citations": ["ev_revoked"]
    });
    let rev_err = validator
        .validate_value(BotOutputType::Contribution, &revoked_draft, &ctx, None)
        .expect_err("revoked citation must fail");
    assert!(rev_err.has_code(ValidationIssueCode::RevokedCitation));

    // 5. Post-execution live revocation via EvidenceStatusResolver blocks derived calculation too.
    let ev_calc =
        make_server_calculation_envelope("ev_calc_rev", "ev_valid", EvidenceVisibility::Room);
    let ctx_with_calc = ctx.with_evidence(AuthorizedEvidence::room_authorized(
        ev_calc,
        room_id("rm_nightwire"),
    ));
    let resolver = InMemoryEvidenceStatusResolver::new();
    resolver.set_status(
        ev_id("ev_valid"),
        EvidenceRecordStatus {
            visibility: EvidenceVisibility::RedactedAfterRevocation,
            revoked: true,
            room_id: Some(room_id("rm_nightwire")),
            owner_principal_id: None,
        },
    );
    let calc_draft = json!({
        "summary": "Derived calculation from now-revoked input.",
        "observations": ["Single-name cap evaluated."],
        "interpretations": [],
        "citations": ["ev_calc_rev"]
    });
    let calc_err = validator
        .validate_value(
            BotOutputType::Contribution,
            &calc_draft,
            &ctx_with_calc,
            Some(&resolver),
        )
        .expect_err("derived calculation depending on revoked input must fail");
    assert!(calc_err.has_code(ValidationIssueCode::RevokedCitation));
}

#[test]
fn rejects_ungrounded_numbers_malformed_json_forbidden_content_and_unlinked_dissent() {
    let rm = room_id("rm_nightwire");
    let ev_doc = make_doc_envelope(
        "ev_doc_num",
        "tc_num",
        "Filing shows $125,000 revenue and 42.5% margin.",
        EvidenceVisibility::Room,
        ExecutionMode::Synthetic,
        CacheStatus::CacheHit,
        T0_RFC3339,
    );
    let ctx = base_context()
        .with_evidence(AuthorizedEvidence::room_authorized(ev_doc, rm))
        .with_known_contribution(KnownContribution {
            contribution_id: "contrib_risk_9".to_owned(),
            author_callsign: "RISK".to_owned(),
            author_principal_id: principal_id("prn_bot_risk"),
            stance: Some("objection".to_owned()),
            evidence_ids: vec![ev_id("ev_doc_num")],
            is_dissent: true,
        });

    let validator = OutputValidator::new(ValidationPolicy::strict_no_retry());

    // 1. Fabricated numerical value ($999,999 not in evidence) -> UngroundedNumericalValue.
    let bad_number = json!({
        "summary": "Filing shows $125,000 revenue.",
        "observations": ["Revenue jumped to $999,999 with 88.4% margin."],
        "interpretations": ["DISSENT:RISK(contrib_risk_9)[ev_doc_num]: Risk remains elevated."],
        "citations": ["ev_doc_num"]
    });
    let err = validator
        .validate_value(BotOutputType::Contribution, &bad_number, &ctx, None)
        .expect_err("ungrounded number must be rejected");
    assert!(err.has_code(ValidationIssueCode::UngroundedNumericalValue));

    // 2. Malformed output (non-object / unknown field) -> MalformedOutput.
    let malformed = json!(["not", "an", "object"]);
    let err = validator
        .validate_value(BotOutputType::Contribution, &malformed, &ctx, None)
        .expect_err("non-object JSON must fail");
    assert!(err.has_code(ValidationIssueCode::MalformedOutput));

    // 3. Forbidden private reasoning / credentials / personal paths -> ForbiddenContent.
    let leaked_reasoning = json!({
        "summary": "Filing shows $125,000 revenue.",
        "observations": ["Revenue is $125,000."],
        "interpretations": [
            "<think>private scratchpad</think>",
            "DISSENT:RISK(contrib_risk_9)[ev_doc_num]: Risk watch."
        ],
        "citations": ["ev_doc_num"]
    });
    let err = validator
        .validate_value(BotOutputType::Contribution, &leaked_reasoning, &ctx, None)
        .expect_err("private reasoning markers must fail");
    assert!(err.has_code(ValidationIssueCode::ForbiddenContent));

    // 4. Plain English disagreement without deterministic `DISSENT:` attribution does NOT
    //    satisfy required linked dissent (no ad-hoc NLP heuristics!).
    let english_only_dissent = json!({
        "summary": "Filing shows $125,000 revenue.",
        "observations": ["Revenue is $125,000."],
        "interpretations": ["However, the risk analyst disagrees with the base case."],
        "citations": ["ev_doc_num"]
    });
    let err = validator
        .validate_value(
            BotOutputType::Contribution,
            &english_only_dissent,
            &ctx,
            None,
        )
        .expect_err("ad-hoc English prose must not satisfy structured dissent linkage");
    assert!(err.has_code(ValidationIssueCode::OmittedRequiredDissent));

    // 5. Misattributed callsign (`MACRO` claiming `contrib_risk_9` owned by `RISK`) fails.
    let misattributed = json!({
        "summary": "Filing shows $125,000 revenue.",
        "observations": ["Revenue is $125,000."],
        "interpretations": ["DISSENT:MACRO(contrib_risk_9)[ev_doc_num]: Wrong callsign."],
        "citations": ["ev_doc_num"]
    });
    let err = validator
        .validate_value(BotOutputType::Contribution, &misattributed, &ctx, None)
        .expect_err("misattributed callsign must fail");
    assert!(err.has_code(ValidationIssueCode::InvalidDissentAttribution));

    // 6. Direct parser unit check for deterministic `DISSENT:` grammar.
    assert!(
        parse_structured_dissent_line("Normal observation text.")
            .unwrap()
            .is_none()
    );
    let parsed = parse_structured_dissent_line(
        "DISSENT:RISK(contrib_risk_9)[ev_doc_num]: Concentration exceeds tolerance.",
    )
    .unwrap()
    .expect("structured dissent parsed");
    assert_eq!(parsed.callsign, "RISK");
    assert_eq!(
        parsed.originating_contribution_id.as_deref(),
        Some("contrib_risk_9")
    );
    assert_eq!(parsed.evidence_ids, vec!["ev_doc_num".to_owned()]);
    assert!(parse_structured_dissent_line("DISSENT: missing colon header").is_err());
}

#[test]
fn completion_policy_enforces_strict_night_wire_vs_permissive_partial_and_blocks_live_misrepresentation()
 {
    let rm = room_id("rm_nightwire");
    let ev_live = make_doc_envelope(
        "ev_live_1",
        "tc_live_1",
        "Live filing reports $125,000 revenue.",
        EvidenceVisibility::Room,
        ExecutionMode::Live,
        CacheStatus::LiveFetch,
        T0_RFC3339,
    );
    let ctx =
        base_context().with_evidence(AuthorizedEvidence::room_authorized(ev_live.clone(), rm));
    let validator = OutputValidator::default();
    let contrib = validator
        .validate_value(
            BotOutputType::Contribution,
            &json!({
                "summary": "Filing reports $125,000 revenue.",
                "observations": ["Revenue is $125,000."],
                "interpretations": ["Steady quarter."],
                "citations": ["ev_live_1"]
            }),
            &ctx,
            None,
        )
        .unwrap();

    let policy = CompletionPolicy::new(CompletionPolicyConfig::default());

    // 1. Strict Night Wire room fails when required source times out or returns stale data.
    let strict_plan = ExecutionPlan::new(
        "plan_nw_1",
        RoomCompletionProfile::NightWire,
        ExecutionMode::Live,
    )
    .with_source(PlannedSource::required("filing_feed", "SEC Filing Feed").with_max_age_secs(600))
    .with_source(PlannedSource::required("quote_feed", "Market Quotes").with_max_age_secs(600))
    .with_requires_synthesis(true);

    let mut stale_sources = BTreeMap::new();
    stale_sources.insert(
        "filing_feed".to_owned(),
        SourceOutcome::from_envelope(&ev_live, T1_RFC3339, Some(600)),
    );
    let ev_stale = make_doc_envelope(
        "ev_stale_2",
        "tc_stale_2",
        "Stale quote snapshot.",
        EvidenceVisibility::Room,
        ExecutionMode::Live,
        CacheStatus::StaleCache,
        STALE_OBS_RFC3339,
    );
    let stale_outcome = SourceOutcome::from_envelope(&ev_stale, T1_RFC3339, Some(600));
    assert_eq!(
        stale_outcome.freshness_label(),
        EvidenceFreshnessLabel::StaleCached
    );
    stale_sources.insert("quote_feed".to_owned(), stale_outcome);

    let strict_stale_decision: CompletionDecision = policy.evaluate(
        &strict_plan,
        &stale_sources,
        std::slice::from_ref(&contrib),
        true,
        None,
    );
    assert_eq!(
        strict_stale_decision.outcome,
        CompletionOutcome::FailedMissingEvidence
    );
    assert!(!strict_stale_decision.publishable);
    assert!(strict_stale_decision.strict_mode);
    assert!(!strict_stale_decision.is_current_live_complete());

    // Timeout in strict Night Wire room also fails closed.
    let mut timeout_sources = BTreeMap::new();
    timeout_sources.insert(
        "filing_feed".to_owned(),
        SourceOutcome::from_envelope(&ev_live, T1_RFC3339, Some(600)),
    );
    timeout_sources.insert(
        "quote_feed".to_owned(),
        SourceOutcome::TimedOut { budget_ms: 5_000 },
    );
    let strict_timeout = policy.evaluate(
        &strict_plan,
        &timeout_sources,
        std::slice::from_ref(&contrib),
        true,
        None,
    );
    assert_eq!(
        strict_timeout.outcome,
        CompletionOutcome::FailedMissingEvidence
    );
    assert!(!strict_timeout.publishable);

    // Missing required synthesis fails explicitly with FailedMissingSynthesis.
    let mut complete_live_sources = BTreeMap::new();
    complete_live_sources.insert(
        "filing_feed".to_owned(),
        SourceOutcome::from_envelope(&ev_live, T1_RFC3339, Some(600)),
    );
    complete_live_sources.insert(
        "quote_feed".to_owned(),
        SourceOutcome::from_envelope(&ev_live, T1_RFC3339, Some(600)),
    );
    let missing_synth = policy.evaluate(
        &strict_plan,
        &complete_live_sources,
        std::slice::from_ref(&contrib),
        false,
        None,
    );
    assert_eq!(
        missing_synth.outcome,
        CompletionOutcome::FailedMissingSynthesis
    );
    assert!(!missing_synth.publishable);

    // 2. Permissive room publishes clearly marked Partial coverage when a source is stale/timed out
    //    and useful validated contributions remain.
    let permissive_plan = ExecutionPlan::new(
        "plan_desk_1",
        RoomCompletionProfile::ResearchDesk,
        ExecutionMode::Live,
    )
    .with_source(PlannedSource::required("filing_feed", "SEC Filing Feed").with_max_age_secs(600))
    .with_source(PlannedSource::required("quote_feed", "Market Quotes").with_max_age_secs(600))
    .with_requires_synthesis(false);

    let partial_decision = policy.evaluate(
        &permissive_plan,
        &stale_sources,
        std::slice::from_ref(&contrib),
        false,
        None,
    );
    assert_eq!(partial_decision.outcome, CompletionOutcome::Partial);
    assert!(partial_decision.publishable);
    assert!(!partial_decision.is_current_live_complete());
    let partial_report = partial_decision
        .partial_coverage
        .as_ref()
        .expect("partial coverage report attached");
    assert_eq!(partial_report.satisfied_sources, 1);
    assert_eq!(partial_report.total_planned_sources, 2);
    assert_eq!(partial_report.gaps.len(), 1);
    assert_eq!(
        partial_report.gaps[0].freshness_label,
        EvidenceFreshnessLabel::StaleCached
    );

    // 3. Synthetic data in a Live run is NEVER accepted as CurrentLive evidence.
    let ev_synth = make_doc_envelope(
        "ev_synth_leak",
        "tc_synth",
        "Synthetic demo fixture.",
        EvidenceVisibility::Room,
        ExecutionMode::Synthetic,
        CacheStatus::LiveFetch,
        T0_RFC3339,
    );
    let synth_outcome = SourceOutcome::from_envelope(&ev_synth, T1_RFC3339, Some(600));
    assert_eq!(
        synth_outcome.freshness_label(),
        EvidenceFreshnessLabel::SyntheticFixture
    );
    let mut mixed_sources = BTreeMap::new();
    mixed_sources.insert(
        "filing_feed".to_owned(),
        SourceOutcome::from_envelope(&ev_live, T1_RFC3339, Some(600)),
    );
    mixed_sources.insert("quote_feed".to_owned(), synth_outcome);

    let strict_synth_leak = policy.evaluate(
        &strict_plan,
        &mixed_sources,
        std::slice::from_ref(&contrib),
        true,
        None,
    );
    assert_eq!(
        strict_synth_leak.outcome,
        CompletionOutcome::FailedMissingEvidence
    );
    assert!(!strict_synth_leak.publishable);
    assert!(
        strict_synth_leak
            .gaps
            .iter()
            .any(|g| g.reason_code == "synthetic_data_in_live_run")
    );

    // 4. Contribution claiming `claims_current_live_evidence == true` when data is synthetic or stale
    //    is unconditionally withheld (`FailedInvalidOutput`).
    let mut misrepresenting_contrib = contrib.clone();
    misrepresenting_contrib.claims_current_live_evidence = true;
    let synth_plan = ExecutionPlan::new(
        "plan_synth",
        RoomCompletionProfile::ResearchDesk,
        ExecutionMode::Synthetic,
    )
    .with_source(PlannedSource::required("filing_feed", "Synthetic Filing"))
    .with_requires_synthesis(false);
    let mut synth_only_sources = BTreeMap::new();
    synth_only_sources.insert(
        "filing_feed".to_owned(),
        SourceOutcome::from_envelope(&ev_synth, T1_RFC3339, None),
    );
    let misrep_decision = policy.evaluate(
        &synth_plan,
        &synth_only_sources,
        std::slice::from_ref(&misrepresenting_contrib),
        false,
        None,
    );
    assert_eq!(
        misrep_decision.outcome,
        CompletionOutcome::FailedInvalidOutput
    );
    assert!(!misrep_decision.publishable);
    assert_eq!(
        misrep_decision.failure_code.as_deref(),
        Some("misrepresented_live_evidence")
    );

    // 5. Explicit terminal run failures preserve exact CompletionOutcome.
    let cancelled = policy.evaluate(
        &permissive_plan,
        &complete_live_sources,
        &[],
        false,
        Some(&RunTerminalFailure::Cancelled {
            reason: "user_cancelled".to_owned(),
        }),
    );
    assert_eq!(cancelled.outcome, CompletionOutcome::Cancelled);
    assert!(!cancelled.publishable);
}

#[test]
fn completion_policy_rejects_live_data_in_synthetic_mode_and_optional_gaps_in_strict_rooms() {
    let rm = room_id("rm_nightwire");
    let ev_live = make_doc_envelope(
        "ev_live_iso",
        "tc_live_iso",
        "Live filing reports $125,000 revenue.",
        EvidenceVisibility::Room,
        ExecutionMode::Live,
        CacheStatus::LiveFetch,
        T0_RFC3339,
    );
    let ev_synth = make_doc_envelope(
        "ev_synth_iso",
        "tc_synth_iso",
        "Synthetic filing reports $125,000 revenue.",
        EvidenceVisibility::Room,
        ExecutionMode::Synthetic,
        CacheStatus::CacheHit,
        T0_RFC3339,
    );

    let ctx = base_context()
        .with_evidence(AuthorizedEvidence::room_authorized(
            ev_live.clone(),
            rm.clone(),
        ))
        .with_evidence(AuthorizedEvidence::room_authorized(ev_synth.clone(), rm));
    let validator = OutputValidator::default();
    let contrib = validator
        .validate_value(
            BotOutputType::Contribution,
            &json!({
                "summary": "Filing reports $125,000 revenue.",
                "observations": ["Revenue is $125,000."],
                "interpretations": ["Steady quarter."],
                "citations": ["ev_synth_iso"]
            }),
            &ctx,
            None,
        )
        .unwrap();

    let policy = CompletionPolicy::new(CompletionPolicyConfig::default());

    // 1. Synthetic plan MUST reject AvailableLive source outcomes (`live_data_in_synthetic_run`).
    let strict_synth_plan = ExecutionPlan::new(
        "plan_synth_iso",
        RoomCompletionProfile::NightWire,
        ExecutionMode::Synthetic,
    )
    .with_source(PlannedSource::required("filing_feed", "Synthetic Filing"))
    .with_requires_synthesis(true);

    let mut live_in_synth_sources = BTreeMap::new();
    live_in_synth_sources.insert(
        "filing_feed".to_owned(),
        SourceOutcome::from_envelope(&ev_live, T1_RFC3339, Some(600)),
    );
    let mode_mismatch = policy.evaluate(
        &strict_synth_plan,
        &live_in_synth_sources,
        std::slice::from_ref(&contrib),
        true,
        None,
    );
    assert_eq!(
        mode_mismatch.outcome,
        CompletionOutcome::FailedMissingEvidence
    );
    assert!(!mode_mismatch.publishable);
    assert!(
        mode_mismatch
            .gaps
            .iter()
            .any(|g| g.reason_code == "live_data_in_synthetic_run")
    );
    assert!(
        mode_mismatch
            .provenance_disclosure
            .contains("synthetic-mode isolation")
    );

    // 2. Strict Night Wire plan with an optional-source gap fails closed (never publishes
    //    contradictory Complete + non-empty gaps).
    let strict_with_opt = ExecutionPlan::new(
        "plan_strict_opt",
        RoomCompletionProfile::NightWire,
        ExecutionMode::Live,
    )
    .with_source(PlannedSource::required("filing_feed", "Live Filing").with_max_age_secs(600))
    .with_source(PlannedSource::optional(
        "sentiment_feed",
        "Optional Sentiment",
    ))
    .with_requires_synthesis(true);

    let mut opt_gap_sources = BTreeMap::new();
    opt_gap_sources.insert(
        "filing_feed".to_owned(),
        SourceOutcome::from_envelope(&ev_live, T1_RFC3339, Some(600)),
    );
    opt_gap_sources.insert(
        "sentiment_feed".to_owned(),
        SourceOutcome::Unavailable {
            reason: "feed offline".to_owned(),
        },
    );
    let strict_opt_res = policy.evaluate(
        &strict_with_opt,
        &opt_gap_sources,
        std::slice::from_ref(&contrib),
        true,
        None,
    );
    assert_eq!(
        strict_opt_res.outcome,
        CompletionOutcome::FailedMissingEvidence
    );
    assert!(!strict_opt_res.publishable);
    assert_eq!(strict_opt_res.gaps.len(), 1);
}
