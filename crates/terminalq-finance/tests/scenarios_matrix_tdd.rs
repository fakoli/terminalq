//! TDD verification suite for Night Wire 5-agent preset, 3×3 scenario matrix,
//! conflict-first provenance ledger, honest unmatched-prompt scope fallback,
//! and missing-quote/degraded fixtures (`terminalq-06-night-wire:T603`).

use std::collections::HashSet;
use std::str::FromStr;

use terminalq_finance::{
    CapStatusKind, Coverage, DispatchStance, EM_DASH, FinanceError, Horizon, MAX_ACTIVITY_CHARS,
    MandateConfig, NBSP, NIGHT_WIRE_PROFILE_ID, NightWireAgent, ParticipantActivityStatus,
    PromptResolution, ProvenanceLedger, ProvenanceLedgerEntry, ProvenanceStatus, RiskBand,
    ScenarioId, TOP_LEDGER_VISIBLE_ROWS, TargetMix, apply_cap_policy, build_missing_quote_fixture,
    build_provenance_ledger, compute_demo_megacap_cluster, compute_portfolio_drift,
    instantiate_night_wire_preset, match_synthetic_prompt, provider_timeout_failure_fixture,
    resolve_all_nine_cells, resolve_prompt, resolve_scenario, value_demo_book,
};

fn is_valid_openapi_identifier(id: &str) -> bool {
    let Some((prefix, rest)) = id.split_once('_') else {
        return false;
    };
    let mut prefix_chars = prefix.chars();
    let Some(first) = prefix_chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase()
        || !prefix_chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    {
        return false;
    }
    let mut rest_chars = rest.chars();
    let Some(rest_first) = rest_chars.next() else {
        return false;
    };
    (rest_first.is_ascii_lowercase() || rest_first.is_ascii_digit())
        && rest_chars
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-'))
}

#[test]
fn night_wire_preset_instantiates_five_room_profile_specialists() {
    let room_a =
        instantiate_night_wire_preset("room_night_wire_a", "2026-12-22T22:40:00Z").unwrap();
    let room_b =
        instantiate_night_wire_preset("room_night_wire_b", "2026-12-22T22:45:00Z").unwrap();

    assert_eq!(room_a.profile_id, NIGHT_WIRE_PROFILE_ID);
    assert_eq!(room_a.room_id, "room_night_wire_a");
    assert_eq!(room_b.room_id, "room_night_wire_b");
    assert_eq!(room_a.participants.len(), 5);
    assert_eq!(room_a.starters.len(), 3);

    let expected = [
        (
            NightWireAgent::Atlas,
            "prn_atlas_bot",
            "ATLAS",
            "A",
            "@atlas",
            "desk chief",
        ),
        (
            NightWireAgent::Mara,
            "prn_mara_bot",
            "MARA",
            "M",
            "@macro",
            "macro strategist",
        ),
        (
            NightWireAgent::Vigil,
            "prn_vigil_bot",
            "VIGIL",
            "V",
            "@risk",
            "risk officer",
        ),
        (
            NightWireAgent::Quill,
            "prn_quill_bot",
            "QUILL",
            "Q",
            "@quill",
            "research analyst",
        ),
        (
            NightWireAgent::Ledger,
            "prn_ledger_bot",
            "LEDGER",
            "L",
            "@ledger",
            "data steward",
        ),
    ];

    for (idx, (agent, principal_id, callsign, mark, handle, specialty)) in
        expected.into_iter().enumerate()
    {
        let p = &room_a.participants[idx];
        assert_eq!(p.room_id, "room_night_wire_a");
        assert_eq!(p.profile_id, NIGHT_WIRE_PROFILE_ID);
        assert_eq!(p.agent, agent);
        assert_eq!(p.principal_id, principal_id);
        assert!(is_valid_openapi_identifier(&p.principal_id));
        assert_eq!(p.callsign, callsign);
        assert_eq!(p.mark, mark);
        assert_eq!(p.handle, handle);
        assert_eq!(p.specialty, specialty);
        assert_eq!(p.kind, "bot");
        assert_eq!(p.role, "bot");
        assert_eq!(p.status, "active");
        assert_eq!(p.activity_status, ParticipantActivityStatus::Ready);
        assert!(!p.activity.is_empty());
        assert!(
            p.activity.chars().count() <= MAX_ACTIVITY_CHARS,
            "activity '{}' for {callsign} exceeds {MAX_ACTIVITY_CHARS} chars",
            p.activity
        );
        // Room B owns its own room_id binding rather than sharing global state.
        assert_eq!(room_b.participants[idx].room_id, "room_night_wire_b");
    }

    // Activity length limit and blank-field validation fail closed.
    let mut room_mut = room_a;
    let vigil = room_mut.participant_mut(NightWireAgent::Vigil).unwrap();
    let too_long = "a".repeat(MAX_ACTIVITY_CHARS + 1);
    assert_eq!(
        vigil.set_activity(too_long, ParticipantActivityStatus::Dissent),
        Err(FinanceError::ActivityTooLong {
            agent: "VIGIL".to_string(),
            len: MAX_ACTIVITY_CHARS + 1,
            max: MAX_ACTIVITY_CHARS,
        })
    );
    assert_eq!(
        vigil.set_activity("   ", ParticipantActivityStatus::Ready),
        Err(FinanceError::EmptyField { field: "activity" })
    );
    vigil
        .set_activity("over cap +7.1 pts", ParticipantActivityStatus::Dissent)
        .unwrap();
    assert_eq!(vigil.activity, "over cap +7.1 pts");
    assert_eq!(vigil.activity_status, ParticipantActivityStatus::Dissent);

    // Empty room_id or joined_at fail closed.
    assert_eq!(
        instantiate_night_wire_preset(" ", "2026-12-22T22:40:00Z"),
        Err(FinanceError::EmptyField { field: "room_id" })
    );
    assert_eq!(
        instantiate_night_wire_preset("room_ok", ""),
        Err(FinanceError::EmptyField { field: "joined_at" })
    );

    // Mention aliases map cleanly to specialists.
    assert_eq!(
        NightWireAgent::from_mention("@risk"),
        Some(NightWireAgent::Vigil)
    );
    assert_eq!(
        NightWireAgent::from_mention("macro"),
        Some(NightWireAgent::Mara)
    );
    assert_eq!(
        NightWireAgent::from_mention("@quill"),
        Some(NightWireAgent::Quill)
    );
    assert_eq!(
        NightWireAgent::from_mention("chief"),
        Some(NightWireAgent::Atlas)
    );
    assert_eq!(
        NightWireAgent::from_mention("@ledger"),
        Some(NightWireAgent::Ledger)
    );
    assert_eq!(NightWireAgent::from_mention("@unknown"), None);
}

#[test]
fn all_nine_scenario_cells_match_settled_stances_t602_math_dissent_and_provenance() {
    let cells = resolve_all_nine_cells(Horizon::TenYear, Coverage::UsDm).unwrap();
    assert_eq!(cells.len(), 9);

    let expected_matrix = [
        (
            ScenarioId::AaplEarnings,
            RiskBand::Conservative,
            "CAP NOW",
            format!("−12.1 pts to 10% · ≈{NBSP}$14,750"),
            "before 06 Jan print",
            "cap_now",
            2u32, // FINNHUB EPS conflict + MSFT secondary cap breach
        ),
        (
            ScenarioId::AaplEarnings,
            RiskBand::Balanced,
            "HOLD & TRIM",
            format!("−7.1 pts to 15% · ≈{NBSP}$8,650"),
            "into strength, before 06 Jan",
            "hold_and_trim",
            1u32,
        ),
        (
            ScenarioId::AaplEarnings,
            RiskBand::Active,
            "HOLD THROUGH",
            "no forced trim · cap 22%".to_string(),
            "re-check 07 Jan",
            "hold_through",
            1u32,
        ),
        (
            ScenarioId::PortfolioDrift,
            RiskBand::Conservative,
            "CAP, THEN REBALANCE",
            format!("≈{NBSP}$11,200 to BND + cap at 10%"),
            "over two contributions",
            "cap_then_rebalance",
            1u32, // MSFT secondary cap breach
        ),
        (
            ScenarioId::PortfolioDrift,
            RiskBand::Balanced,
            "REBALANCE",
            format!("−9.2 pts · ≈{NBSP}$11,200 to BND"),
            "next two contributions, 02–16 Jan",
            "rebalance",
            0u32,
        ),
        (
            ScenarioId::PortfolioDrift,
            RiskBand::Active,
            "TOLERATE DRIFT",
            "trim only above 96%".to_string(),
            "re-check 02 Jan",
            "tolerate_drift",
            0u32,
        ),
        (
            ScenarioId::NvdaPrint,
            RiskBand::Conservative,
            "HOLD · NO ADD",
            "no change · 8.0% weight".to_string(),
            "through the print",
            "hold_no_add",
            1u32, // MSFT secondary cap breach
        ),
        (
            ScenarioId::NvdaPrint,
            RiskBand::Balanced,
            "HOLD THROUGH PRINT",
            "no change · 8.0% weight".to_string(),
            "re-check after the guide",
            "hold_through_print",
            0u32,
        ),
        (
            ScenarioId::NvdaPrint,
            RiskBand::Active,
            "HOLD · ADD AFTER",
            "add only after guide · max 12%".to_string(),
            "after the print",
            "hold_add_after",
            0u32,
        ),
    ];

    for (
        idx,
        (scenario_id, risk_band, stance, move_summary, window, verdict_code, expected_conflicts),
    ) in expected_matrix.into_iter().enumerate()
    {
        let cell = &cells[idx];
        assert_eq!(cell.scenario_id, scenario_id);
        assert_eq!(cell.starter_id, scenario_id.as_str());
        assert_eq!(cell.mandate.risk_band, risk_band);

        // 1. Exact settled 3-column verdict strip (PRD D001 / D008).
        assert_eq!(cell.lede.verdict.stance_label, stance);
        assert_eq!(cell.lede.verdict.move_summary, move_summary);
        assert_eq!(cell.lede.verdict.window_label, window);
        assert_eq!(cell.lede.verdict.verdict_code, verdict_code);
        assert!(cell.lede.verdict.verdict.contains(stance));
        assert!(cell.lede.verdict.verdict.contains(&move_summary));

        // 2. Server-computed numbers match T602 verbatim.
        let mut expected_book = value_demo_book();
        let expected_cap = apply_cap_policy(&mut expected_book, risk_band).unwrap();
        let expected_drift =
            compute_portfolio_drift(&expected_book, TargetMix::demo_default()).unwrap();
        let expected_cluster = compute_demo_megacap_cluster(&expected_book);

        assert_eq!(cell.portfolio, expected_book);
        assert_eq!(cell.cap_evaluation, expected_cap);
        assert_eq!(cell.drift, expected_drift);
        assert_eq!(cell.megacap_cluster, expected_cluster);
        assert_eq!(cell.portfolio.total_value_display, "$121,890.05");
        assert!(cell.portfolio.is_weight_sum_within_tolerance());
        assert!(cell.portfolio.holding("VTI").unwrap().flags.is_empty());
        assert_eq!(
            cell.megacap_cluster.breakdown_display,
            "AAPL 22.1% + MSFT 14.9% + NVDA 8.0% = 45.0%"
        );

        // Active-band AAPL tolerance rule (PRD D008): cap_status is still Over while within_tolerance.
        if risk_band == RiskBand::Active {
            let status = cell.cap_evaluation.book_cap_status.as_ref().unwrap();
            assert_eq!(status.status, CapStatusKind::Over);
            assert!(status.within_tolerance);
            assert_eq!(
                status.text,
                "AAPL 22.1% — 0.1 pts over the 22% single-name cap"
            );
        }

        // 3. Five distinct attributed dispatches covering all 5 Night Wire specialists.
        assert_eq!(cell.dispatches.len(), 5);
        let agents: HashSet<NightWireAgent> = cell.dispatches.iter().map(|d| d.agent).collect();
        assert_eq!(agents.len(), 5);
        for agent in NightWireAgent::ALL {
            assert!(agents.contains(&agent));
        }

        // 4. Linked VIGIL dissent exists and points to VIGIL's dissenting dispatch.
        let dissenting: Vec<_> = cell.dispatches.iter().filter(|d| d.dissent).collect();
        assert_eq!(dissenting.len(), 1);
        let vigil_disp = dissenting[0];
        assert_eq!(vigil_disp.agent, NightWireAgent::Vigil);
        assert_eq!(vigil_disp.stance, DispatchStance::Challenges);
        assert_eq!(cell.lede.dissent.agent, NightWireAgent::Vigil);
        assert_eq!(cell.lede.dissent.dispatch_id, vigil_disp.dispatch_id);
        assert_eq!(cell.dissenting_dispatch(), Some(vigil_disp));
        assert!(is_valid_openapi_identifier(&cell.lede.dissent.dissent_id));
        assert!(!cell.lede.dissent.evidence_ids.is_empty());

        // 5. Non-empty structured SourceRef provenance on lede and every dispatch.
        assert!(!cell.lede.sources.is_empty());
        for src in &cell.lede.sources {
            assert!(is_valid_openapi_identifier(&src.evidence_id));
            assert!(src.locator.starts_with("synthetic://"));
            assert!(!src.label.trim().is_empty());
            assert!(!src.detail.trim().is_empty());
        }
        for disp in &cell.dispatches {
            assert!(is_valid_openapi_identifier(&disp.dispatch_id));
            assert!(!disp.sources.is_empty());
            for src in &disp.sources {
                assert!(is_valid_openapi_identifier(&src.evidence_id));
                assert!(src.locator.starts_with("synthetic://"));
                assert!(!src.label.trim().is_empty());
                assert!(!src.detail.trim().is_empty());
            }
        }
        assert!(!cell.all_sources().is_empty());
        if scenario_id == ScenarioId::NvdaPrint {
            let sources = cell.all_sources();
            assert!(
                sources
                    .iter()
                    .any(|s| s.evidence_id == "evd_local_positions_megacap"
                        && s.locator == "synthetic://positions/2026-12-22-close#megacap"),
                "NVDA megacap cluster evidence must remain distinct in all_sources()"
            );
            let ledger_act = cell
                .participant_activities
                .iter()
                .find(|a| a.agent == NightWireAgent::Ledger)
                .unwrap();
            assert_eq!(ledger_act.activity, "2 stale estimates");
        }

        // 6. Conflict-first ProvenanceLedger invariants (entries == [], all flags in top 3)
        //    plus strict evidence_id referential integrity against all_sources().
        let source_ids: HashSet<String> = cell
            .all_sources()
            .into_iter()
            .map(|s| s.evidence_id)
            .collect();
        for ev_id in &cell.lede.dissent.evidence_ids {
            assert!(
                source_ids.contains(ev_id),
                "dissent evidence_id '{ev_id}' missing from all_sources()"
            );
        }
        assert!(cell.ledger.entries.is_empty());
        assert_eq!(cell.ledger.conflict_count, expected_conflicts);
        assert!(cell.ledger.invariants_hold());
        for (row_idx, row) in cell.ledger.provenance_entries.iter().enumerate() {
            assert!(is_valid_openapi_identifier(&row.entry_id));
            for ev_id in &row.evidence_ids {
                assert!(
                    source_ids.contains(ev_id),
                    "ledger row '{}' evidence_id '{ev_id}' missing from all_sources()",
                    row.entry_id
                );
            }
            if row.status == ProvenanceStatus::Flag {
                assert!(
                    row_idx < TOP_LEDGER_VISIBLE_ROWS,
                    "flagged ledger row '{}' at index {row_idx} must be within top 3",
                    row.entry_id
                );
            }
        }
        if risk_band == RiskBand::Conservative {
            assert!(
                cell.ledger
                    .provenance_entries
                    .iter()
                    .take(TOP_LEDGER_VISIBLE_ROWS)
                    .any(|r| r.entry_id == "prov_cap_secondary_msft"
                        && r.status == ProvenanceStatus::Flag
                        && r.text.contains("MSFT 14.9%")
                        && r.text.contains(&format!("≈{NBSP}$5,950"))),
                "Conservative 10% cap must record MSFT secondary breach as a top-3 flag row"
            );
        }

        // 7. Participant activities stay <= 40 chars and reflect VIGIL dissent status.
        assert_eq!(cell.participant_activities.len(), 5);
        for act in &cell.participant_activities {
            assert!(act.activity.chars().count() <= MAX_ACTIVITY_CHARS);
            if act.agent == NightWireAgent::Vigil {
                assert_eq!(act.activity_status, ParticipantActivityStatus::Dissent);
            } else {
                assert_eq!(act.activity_status, ParticipantActivityStatus::Ready);
            }
        }

        // 8. Zero unrendered template placeholders and zero legacy mockup typos.
        let serialized = serde_json::to_string(cell).unwrap();
        assert!(
            !serialized.contains("{{") && !serialized.contains("}}"),
            "unrendered template marker found in cell {scenario_id:?}/{risk_band:?}"
        );
        assert!(
            !serialized.contains("MSFT 22.0%"),
            "legacy Astra Gap #5 typo 'MSFT 22.0%' must never appear"
        );
        assert!(
            !serialized.contains("60 / 25 / 15"),
            "legacy target mix typo '60 / 25 / 15' must never appear"
        );
    }
}

#[test]
fn horizon_and_coverage_framing_vary_commentary_and_ledger_note_without_altering_math() {
    let base = resolve_scenario(
        ScenarioId::AaplEarnings,
        MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::UsDm),
    )
    .unwrap();
    let short_h = resolve_scenario(
        ScenarioId::AaplEarnings,
        MandateConfig::new(RiskBand::Balanced, Horizon::FiveYear, Coverage::UsDm),
    )
    .unwrap();
    let long_h = resolve_scenario(
        ScenarioId::AaplEarnings,
        MandateConfig::new(RiskBand::Balanced, Horizon::TwentyYear, Coverage::UsDm),
    )
    .unwrap();

    // Horizon changes framing text and mandate summary without changing verdict strip or math.
    assert_ne!(base.lede.horizon_framing, short_h.lede.horizon_framing);
    assert_ne!(base.lede.horizon_framing, long_h.lede.horizon_framing);
    assert_ne!(base.lede.body, short_h.lede.body);
    assert_ne!(base.lede.verdict.foot_note, long_h.lede.verdict.foot_note);
    assert_eq!(
        base.lede.verdict.stance_label,
        short_h.lede.verdict.stance_label
    );
    assert_eq!(
        base.lede.verdict.move_summary,
        short_h.lede.verdict.move_summary
    );
    assert_eq!(
        base.lede.verdict.window_label,
        short_h.lede.verdict.window_label
    );
    assert_eq!(base.portfolio, long_h.portfolio);
    assert_eq!(base.cap_evaluation, long_h.cap_evaluation);
    assert_eq!(base.drift, long_h.drift);

    let us_cov = resolve_scenario(
        ScenarioId::PortfolioDrift,
        MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::Us),
    )
    .unwrap();
    let usdm_cov = resolve_scenario(
        ScenarioId::PortfolioDrift,
        MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::UsDm),
    )
    .unwrap();
    let global_cov = resolve_scenario(
        ScenarioId::PortfolioDrift,
        MandateConfig::new(RiskBand::Balanced, Horizon::TenYear, Coverage::Global),
    )
    .unwrap();

    // Coverage changes commentary framing AND ledger note without changing arithmetic.
    assert_ne!(us_cov.lede.coverage_framing, usdm_cov.lede.coverage_framing);
    assert_ne!(
        usdm_cov.lede.coverage_framing,
        global_cov.lede.coverage_framing
    );
    assert_ne!(us_cov.ledger.note, usdm_cov.ledger.note);
    assert_ne!(usdm_cov.ledger.note, global_cov.ledger.note);
    assert!(us_cov.ledger.note.contains("US coverage"));
    assert!(usdm_cov.ledger.note.contains("US+DM coverage"));
    assert!(global_cov.ledger.note.contains("GLOBAL coverage"));
    assert_eq!(
        us_cov.lede.verdict.stance_label,
        global_cov.lede.verdict.stance_label
    );
    assert_eq!(
        us_cov.lede.verdict.move_summary,
        global_cov.lede.verdict.move_summary
    );
    assert_eq!(us_cov.drift, global_cov.drift);
}

#[test]
fn provenance_ledger_enforces_empty_entries_conflict_first_order_and_max_three_flags() {
    let unordered = vec![
        ProvenanceLedgerEntry {
            entry_id: "prov_ok_1".to_string(),
            tag: "LOCAL".to_string(),
            text: "positions · 22 Dec close".to_string(),
            status: ProvenanceStatus::Ok,
            recorded_at: None,
            evidence_ids: vec![],
        },
        ProvenanceLedgerEntry {
            entry_id: "prov_ok_2".to_string(),
            tag: "SEC".to_string(),
            text: "10-K FY2025".to_string(),
            status: ProvenanceStatus::Ok,
            recorded_at: None,
            evidence_ids: vec![],
        },
        ProvenanceLedgerEntry {
            entry_id: "prov_warn_1".to_string(),
            tag: "FINNHUB".to_string(),
            text: "2 stale estimates".to_string(),
            status: ProvenanceStatus::Warn,
            recorded_at: None,
            evidence_ids: vec![],
        },
        ProvenanceLedgerEntry {
            entry_id: "prov_flag_late".to_string(),
            tag: "FINNHUB".to_string(),
            text: "EPS differs $0.04".to_string(),
            status: ProvenanceStatus::Flag,
            recorded_at: None,
            evidence_ids: vec!["evd_finnhub_consensus".to_string()],
        },
    ];

    let ledger = build_provenance_ledger(
        unordered,
        None,
        "2026-12-22T22:42:03Z",
        10,
        "Synthetic demo · US+DM coverage · not advice.",
    )
    .unwrap();

    assert!(ledger.entries.is_empty());
    assert_eq!(ledger.conflict_count, 1);
    assert_eq!(ledger.source_count, 10);
    assert_eq!(ledger.provenance_entries[0].entry_id, "prov_flag_late");
    assert_eq!(ledger.provenance_entries[0].status, ProvenanceStatus::Flag);
    assert_eq!(ledger.provenance_entries[1].status, ProvenanceStatus::Warn);
    assert!(ledger.invariants_hold());

    // Wire JSON preserves `"entries":[]` for baseline LedgerArtifact compatibility.
    let json_val = serde_json::to_value(&ledger).unwrap();
    assert_eq!(json_val["entries"], serde_json::json!([]));
    assert_eq!(json_val["conflict_count"], serde_json::json!(1));

    // More than 3 flagged entries roll up into row 3 while preserving the exact
    // pre-rollup conflict_count and top-3 visibility invariant.
    let four_flags: Vec<ProvenanceLedgerEntry> = (1..=4)
        .map(|i| ProvenanceLedgerEntry {
            entry_id: format!("prov_flag_{i}"),
            tag: "CONFLICT".to_string(),
            text: format!("conflict {i}"),
            status: ProvenanceStatus::Flag,
            recorded_at: None,
            evidence_ids: vec![format!("ev_flag_{i}")],
        })
        .collect();
    let rolled_up =
        build_provenance_ledger(four_flags, None, "2026-12-22T22:42:03Z", 10, "note").unwrap();
    assert!(rolled_up.invariants_hold());
    assert_eq!(rolled_up.conflict_count, 4);
    assert_eq!(rolled_up.provenance_entries.len(), 3);
    assert!(
        rolled_up
            .provenance_entries
            .iter()
            .all(|row| row.status == ProvenanceStatus::Flag)
    );
    assert_eq!(
        rolled_up.provenance_entries[2].evidence_ids,
        vec!["ev_flag_3".to_string(), "ev_flag_4".to_string()]
    );

    // Duplicate entry_id fails closed.
    let duplicate_rows = vec![
        ProvenanceLedgerEntry {
            entry_id: "prov_dup".to_string(),
            tag: "LOCAL".to_string(),
            text: "row 1".to_string(),
            status: ProvenanceStatus::Ok,
            recorded_at: None,
            evidence_ids: vec![],
        },
        ProvenanceLedgerEntry {
            entry_id: "prov_dup".to_string(),
            tag: "LOCAL".to_string(),
            text: "row 2".to_string(),
            status: ProvenanceStatus::Ok,
            recorded_at: None,
            evidence_ids: vec![],
        },
    ];
    assert_eq!(
        build_provenance_ledger(duplicate_rows, None, "2026-12-22T22:42:03Z", 5, "note"),
        Err(FinanceError::InvalidLedgerEntry {
            entry_id: "prov_dup".to_string(),
            reason: "duplicate entry_id",
        })
    );

    // Out-of-order or duplicate deserialized ledgers fail invariants_hold().
    let out_of_order = ProvenanceLedger {
        entries: vec![],
        source_count: 2,
        conflict_count: 1,
        provenance_entries: vec![
            ProvenanceLedgerEntry {
                entry_id: "prov_ok".to_string(),
                tag: "LOCAL".to_string(),
                text: "positions".to_string(),
                status: ProvenanceStatus::Ok,
                recorded_at: None,
                evidence_ids: vec![],
            },
            ProvenanceLedgerEntry {
                entry_id: "prov_flag".to_string(),
                tag: "FINNHUB".to_string(),
                text: "EPS differs $0.04".to_string(),
                status: ProvenanceStatus::Flag,
                recorded_at: None,
                evidence_ids: vec![],
            },
        ],
        note: "Synthetic demo · US+DM coverage · not advice.".to_string(),
    };
    assert!(!out_of_order.invariants_hold());
}

#[test]
fn unmatched_prompts_return_honest_scope_fallback_and_valid_starters_route_cleanly() {
    let mandate = MandateConfig::default();

    // Exact starter IDs and matching prompts resolve to Filed.
    for scenario_id in ScenarioId::ALL {
        assert_eq!(
            ScenarioId::from_str(scenario_id.as_str()).unwrap(),
            scenario_id
        );
        assert_eq!(
            match_synthetic_prompt(scenario_id.prompt()),
            Some(scenario_id)
        );

        let by_id = resolve_prompt(Some(scenario_id.as_str()), "ignored text", mandate).unwrap();
        assert!(matches!(by_id, PromptResolution::Filed(ref s) if s.scenario_id == scenario_id));

        let by_prompt = resolve_prompt(None, scenario_id.prompt(), mandate).unwrap();
        assert!(
            matches!(by_prompt, PromptResolution::Filed(ref s) if s.scenario_id == scenario_id)
        );
    }

    // Book row prefill prompts for authored tickers route cleanly.
    assert_eq!(
        match_synthetic_prompt("Brief the desk on AAPL."),
        Some(ScenarioId::AaplEarnings)
    );
    assert_eq!(
        match_synthetic_prompt("Brief the desk on NVDA."),
        Some(ScenarioId::NvdaPrint)
    );

    // Unknown or non-canonical starter_id fails closed (strict lowercase OpenAPI Identifier).
    for invalid_id in [
        "str_unknown_ticker",
        "STR_AAPL_EARNINGS",
        " str_aapl_earnings ",
    ] {
        assert_eq!(
            resolve_prompt(Some(invalid_id), "test", mandate),
            Err(FinanceError::UnknownScenario(invalid_id.to_string()))
        );
    }

    // PromptResolution::Filed serde round-trip emits exactly one "status" key.
    let filed = resolve_prompt(Some("str_aapl_earnings"), "ignored", mandate).unwrap();
    let filed_json = serde_json::to_string(&filed).unwrap();
    assert_eq!(filed_json.matches("\"status\":\"filed\"").count(), 1);
    let filed_rt: PromptResolution = serde_json::from_str(&filed_json).unwrap();
    assert_eq!(filed_rt, filed);

    // Unmatched, mixed-ticker, or comparison prompts produce an honest Unsupported scope fallback.
    for unmatched in [
        "Should I buy TSLA ahead of deliveries?",
        "Brief the desk on MSFT.",
        "Compare AAPL and NVDA weights into earnings",
        "Compare AAPL and MSFT weights into earnings",
        "Should I buy TSLA or Apple?",
        "Compare AAPL vs peers",
        "   ",
    ] {
        assert_eq!(match_synthetic_prompt(unmatched), None);
        let outcome = resolve_prompt(None, unmatched, mandate).unwrap();

        // Serde round-trip for PromptResolution::Unsupported must emit exactly one "status" key.
        let wire_json = serde_json::to_string(&outcome).unwrap();
        assert_eq!(
            wire_json.matches("\"status\":").count(),
            1,
            "PromptResolution::Unsupported must emit a single 'status' key, got: {wire_json}"
        );
        let round_trip: PromptResolution = serde_json::from_str(&wire_json).unwrap();
        assert_eq!(round_trip, outcome);

        let PromptResolution::Unsupported(fallback) = outcome else {
            panic!("expected Unsupported scope fallback for '{unmatched}'");
        };

        // Frozen SubmissionResult status="unsupported" invariants (PRD D007).
        assert_eq!(fallback.status(), "unsupported");
        assert_eq!(fallback.lede, None);
        assert!(fallback.dispatches.is_empty());
        assert!(fallback.artifact_ids.is_empty());
        assert_eq!(fallback.available_scenarios.len(), 3);
        assert_eq!(fallback.specialist_remits.len(), 5);

        // Honest scope explanation names all three scenarios and all five specialist remits.
        for scenario_id in ScenarioId::ALL {
            assert!(
                fallback.scope_explanation.contains(scenario_id.as_str()),
                "scope_explanation missing scenario id {}",
                scenario_id.as_str()
            );
            assert!(
                fallback.scope_explanation.contains(scenario_id.label()),
                "scope_explanation missing scenario label {}",
                scenario_id.label()
            );
        }
        for agent in NightWireAgent::ALL {
            assert!(
                fallback.scope_explanation.contains(agent.callsign()),
                "scope_explanation missing callsign {}",
                agent.callsign()
            );
            assert!(
                fallback.scope_explanation.contains(agent.specialty()),
                "scope_explanation missing specialty {}",
                agent.specialty()
            );
        }
        assert!(fallback.scope_explanation.contains(&mandate.summary()));
    }
}

#[test]
fn missing_quote_and_provider_failure_fixtures_emit_null_and_em_dash_cleanly() {
    let degraded = build_missing_quote_fixture(RiskBand::Balanced, Coverage::UsDm).unwrap();
    assert_eq!(degraded.portfolio.total_value_display, "$121,890.05");
    assert!(degraded.portfolio.is_weight_sum_within_tolerance());
    assert_eq!(degraded.missing_quote_symbols, vec!["NVDA"]);
    assert!(!degraded.warnings.is_empty());
    assert!(degraded.warnings[0].contains("NVDA"));

    // Both NVDA (missing quote) and CASH emit None -> JSON null and "—" displays.
    for sym in ["NVDA", "CASH"] {
        let h = degraded.portfolio.holding(sym).unwrap();
        assert_eq!(h.last_price_cents, None);
        assert_eq!(h.last_price, None);
        assert_eq!(h.change_bps, None);
        assert_eq!(h.change_pct, None);
        assert_eq!(h.last_display, EM_DASH);
        assert_eq!(h.change_display, EM_DASH);

        let wire = serde_json::to_value(h).unwrap();
        assert!(wire["last_price"].is_null());
        assert!(wire["change_pct"].is_null());
        assert_eq!(wire["last_display"], serde_json::json!("—"));
        assert_eq!(wire["change_display"], serde_json::json!("—"));
    }

    // Priced holdings remain intact.
    let aapl = degraded.portfolio.holding("AAPL").unwrap();
    assert_eq!(aapl.last_price, Some(224.18));
    assert_eq!(aapl.last_display, "224.18");
    assert_eq!(aapl.flags, vec!["cap"]);

    // Degraded ledger preserves entries: [] and surfaces missing-quote warn entry.
    assert!(degraded.ledger.entries.is_empty());
    assert!(degraded.ledger.invariants_hold());
    assert!(
        degraded
            .ledger
            .provenance_entries
            .iter()
            .any(|e| e.status == ProvenanceStatus::Warn && e.text.contains("NVDA"))
    );

    // Conservative missing-quote fixture still flags MSFT secondary cap breach in top 3.
    let degraded_con =
        build_missing_quote_fixture(RiskBand::Conservative, Coverage::Global).unwrap();
    assert_eq!(degraded_con.ledger.conflict_count, 1);
    assert!(degraded_con.ledger.invariants_hold());
    assert_eq!(
        degraded_con.ledger.provenance_entries[0].entry_id,
        "prov_cap_secondary_msft"
    );

    // Provider failure fixture carries honest retryable problem details with zero fabricated numbers.
    let failure = provider_timeout_failure_fixture();
    assert!(is_valid_openapi_identifier(&failure.fixture_id));
    assert!(is_valid_openapi_identifier(&failure.ledger_entry.entry_id));
    assert_eq!(failure.ledger_entry.status, ProvenanceStatus::Flag);
    assert!(failure.retryable);
}
