use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use terminalq_api::health::APPLICATION_VERSION;
use terminalq_qualification::evidence::{
    ArtifactRecord, BuildIdentity, CheckEvidence, ConfigurationIdentity, EvidenceManifest,
    EvidenceManifestBuilder, ExecutionEnvironment, ExecutionMode, RequiredCheckSpec, RevisionPin,
};
use terminalq_qualification::live::{
    AdapterErrorCategory, Capability, CostAuthorization, DataScope, LOCAL_ANVIL_CAPABILITY,
    LOCAL_ANVIL_DESTINATION, LOCAL_SMOKE_OPT_IN, LOCAL_TEST_BOOK_SCOPE, LiveAuthorization,
    LiveDestination, LiveSmokeEvidence, LiveVerificationGate, LocalAnvilSmokeAdapter,
    LocalAnvilSmokeRequest, REQUIRED_RELEASE_LIVE_CAPABILITIES, ReleaseCapabilityInventory,
    SmokeObservation,
};
use terminalq_qualification::promotion::{
    BlockingCause, PROMOTION_DECISION_SCHEMA_VERSION, PROMOTION_POLICY_SCHEMA_VERSION,
    PromotionDecision, PromotionError, PromotionGate, PromotionPolicy, PromotionStatus,
};
use terminalq_qualification::scenario::{QualificationScenario, execute_scenario};
use terminalq_store::STORE_SCHEMA_VERSION;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn temp_test_dir(label: &str) -> PathBuf {
    let mut random = [0u8; 8];
    getrandom::getrandom(&mut random).expect("generate test directory suffix");
    let suffix: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let dir = std::env::temp_dir().join(format!("terminalq-promotion-{label}-{suffix}"));
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        Self(temp_test_dir(label))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sample_build(release_id: &str) -> BuildIdentity {
    BuildIdentity {
        release_id: release_id.to_owned(),
        git_commit: "499f16ad53c61fac01dd244ad973ed62733c6fe9".to_owned(),
        application_version: APPLICATION_VERSION.to_owned(),
        store_schema_version: STORE_SCHEMA_VERSION,
        rust_toolchain: "rustc 1.85.0".to_owned(),
        dependency_lock_sha256: "a".repeat(64),
        web_lock_sha256: Some("b".repeat(64)),
        build_profile: "ci-locked".to_owned(),
        clean_worktree: true,
    }
}

fn sample_configuration() -> ConfigurationIdentity {
    ConfigurationIdentity::new(
        "synthetic_isolated",
        "night-wire-standard-v1",
        [
            ("live_smoke", false),
            ("sse_framing_strict", true),
            ("synthetic_network_guard", true),
        ],
        [
            ("heartbeat_interval_ms", json!(50)),
            ("max_handoffs", json!(3)),
        ],
    )
    .expect("build valid configuration identity")
}

fn synthetic_linux_env() -> ExecutionEnvironment {
    ExecutionEnvironment {
        environment_id: "linux-ci-synthetic".to_owned(),
        os: "linux".to_owned(),
        arch: "x86_64".to_owned(),
        execution_mode: ExecutionMode::SyntheticIsolated,
        browser: None,
        network_policy: "loopback-only-isolated".to_owned(),
        storage_mode: "isolated-sqlite-file".to_owned(),
        labels: BTreeMap::from([("runner".to_owned(), "ci-offline".to_owned())]),
    }
}

fn sample_contract_pins() -> Vec<RevisionPin> {
    let root = repo_root();
    vec![
        RevisionPin::from_file("openapi", "contracts/openapi.yaml", "1.0.0", &root)
            .expect("pin contracts/openapi.yaml"),
        RevisionPin::from_file("events", "contracts/events.yaml", "1.0.0", &root)
            .expect("pin contracts/events.yaml"),
    ]
}

fn sample_fixture_pins() -> Vec<RevisionPin> {
    let root = repo_root();
    vec![
        RevisionPin::from_file(
            "night-wire-standard",
            "scenarios/qualification/night-wire.json",
            "schema-v1",
            &root,
        )
        .expect("pin scenarios/qualification/night-wire.json"),
    ]
}

fn sample_required_specs() -> Vec<RequiredCheckSpec> {
    vec![
        RequiredCheckSpec::new(
            "contract-validation",
            ["R001", "R002", "R003"],
            "OpenAPI and SSE contract validation",
        ),
        RequiredCheckSpec::new(
            "isolation-suite",
            ["R010"],
            "Principal, room and bot isolation suite",
        ),
        RequiredCheckSpec::new(
            "scenario-night-wire",
            ["R005", "R006", "R007"],
            "Deterministic Night Wire synthetic scenario execution",
        ),
    ]
}

fn sample_policy() -> PromotionPolicy {
    PromotionPolicy::new(sample_required_specs()).expect("build valid promotion policy")
}

fn passing_check(check_id: &str, reqs: &[&str], command: &str) -> CheckEvidence {
    CheckEvidence::passed(
        check_id,
        reqs.iter().copied(),
        true,
        "linux-ci-synthetic",
        command,
    )
}

fn build_complete_passing_manifest(release_id: &str) -> EvidenceManifest {
    EvidenceManifestBuilder::new(sample_build(release_id), sample_configuration())
        .contract_revisions(sample_contract_pins())
        .fixture_revisions(sample_fixture_pins())
        .add_environment(synthetic_linux_env())
        .required_checks(sample_required_specs())
        .add_check(passing_check(
            "contract-validation",
            &["R001", "R002", "R003"],
            "./scripts/validate-contracts",
        ))
        .add_check(passing_check(
            "isolation-suite",
            &["R010"],
            "cargo test --locked -p terminalq-qualification --test isolation_tdd",
        ))
        .add_check(passing_check(
            "scenario-night-wire",
            &["R005", "R006", "R007"],
            "cargo test --locked -p terminalq-qualification --test synthetic_harness_tdd",
        ))
        .build()
        .expect("build complete passing manifest")
}

struct StubZeroSpendAdapter;

impl LocalAnvilSmokeAdapter for StubZeroSpendAdapter {
    type Error = ();

    fn error_category(_error: &Self::Error) -> AdapterErrorCategory {
        AdapterErrorCategory::Execution
    }

    fn verify_local_test_book(
        &mut self,
        _request: &LocalAnvilSmokeRequest<'_>,
    ) -> Result<SmokeObservation, Self::Error> {
        Ok(SmokeObservation::new(0))
    }
}

fn sample_live_smoke_evidence(release_id: &str) -> LiveSmokeEvidence {
    let inventory_bytes = serde_json::to_vec(&json!({
        "schema_version": 1,
        "release_id": release_id,
        "inventory_complete": true,
        "live_capabilities": REQUIRED_RELEASE_LIVE_CAPABILITIES,
    }))
    .expect("serialize inventory");
    let inventory =
        ReleaseCapabilityInventory::from_manifest_bytes(&inventory_bytes).expect("valid inventory");
    let authorization = LiveAuthorization::default()
        .authorize_capability(Capability::new(LOCAL_ANVIL_CAPABILITY))
        .authorize_destination(LiveDestination::new(
            LOCAL_ANVIL_DESTINATION,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 30000),
        ))
        .authorize_data_scope(DataScope::new(LOCAL_TEST_BOOK_SCOPE))
        .authorize_cost(CostAuthorization::NoPaidSpend);
    let gate = LiveVerificationGate::from_opt_in_value(Some(LOCAL_SMOKE_OPT_IN));
    let mut adapter = StubZeroSpendAdapter;
    gate.run_local_anvil_smoke(&authorization, &inventory, &mut adapter)
        .expect("run zero-spend local smoke")
}

#[test]
fn complete_passing_required_evidence_yields_explicit_deterministic_promotion_eligibility() {
    let manifest = build_complete_passing_manifest("rc-2026.12.25");
    let gate = PromotionGate::new(sample_policy()).expect("construct gate");

    let first = gate
        .enforce(&manifest)
        .expect("complete passing candidate must be eligible");
    let second = gate
        .evaluate(&manifest)
        .expect("re-evaluation must succeed");

    assert_eq!(first, second);
    assert_eq!(first.schema_version(), PROMOTION_DECISION_SCHEMA_VERSION);
    assert_eq!(first.status(), PromotionStatus::Eligible);
    assert!(first.is_eligible());
    assert!(!first.is_blocked());
    assert!(first.decision_id().starts_with("prom_"));
    assert_eq!(first.decision_sha256().len(), 64);
    assert_eq!(first.candidate_id(), manifest.candidate_id());
    assert_eq!(first.candidate_sha256(), manifest.candidate_sha256());
    assert_eq!(first.manifest_id(), manifest.manifest_id());
    assert_eq!(first.manifest_sha256(), manifest.manifest_sha256());
    assert_eq!(first.policy_sha256(), gate.policy_sha256());
    assert_eq!(first.required_checks_evaluated(), 3);
    assert_eq!(
        first.passed_required_checks(),
        &[
            "contract-validation",
            "isolation-suite",
            "scenario-night-wire",
        ]
    );
    assert_eq!(
        first.satisfied_requirements(),
        &["R001", "R002", "R003", "R005", "R006", "R007", "R010"]
    );
    assert!(first.blocking_checks().is_empty());
    assert!(first.blocking_requirements().is_empty());
    assert!(first.blockers().is_empty());
    // Synthetic-only eligibility still surfaces unverified live capabilities explicitly.
    assert!(first.verified_capabilities().is_empty());
    assert_eq!(
        first.unverified_capabilities(),
        &[
            "hosted-model",
            "local-anvil-adapter",
            "personal-market-data"
        ]
    );

    let pretty = first.to_pretty_json().expect("serialize decision");
    let reparsed = PromotionDecision::from_json_str(&pretty).expect("reparse decision");
    assert_eq!(reparsed, first);
    assert!(
        first
            .format_blocking_summary()
            .contains("promotion eligible")
    );
}

#[test]
fn failed_missing_and_skipped_required_checks_block_promotion_and_name_every_blocking_requirement()
{
    let manifest =
        EvidenceManifestBuilder::new(sample_build("rc-blocked-multi"), sample_configuration())
            .contract_revisions(sample_contract_pins())
            .fixture_revisions(sample_fixture_pins())
            .add_environment(synthetic_linux_env())
            .required_checks(sample_required_specs())
            .add_check(CheckEvidence::failed(
                "contract-validation",
                ["R001", "R002", "R003"],
                true,
                "linux-ci-synthetic",
                "./scripts/validate-contracts",
                "SSE heartbeat frame omitted room_id",
            ))
            .add_check(CheckEvidence::skipped(
                "isolation-suite",
                ["R010"],
                true,
                Some("linux-ci-synthetic".to_owned()),
                "suite skipped during abbreviated local run",
            ))
            // scenario-night-wire is omitted so builder emits CheckStatus::Missing for R005/R006/R007.
            .build()
            .expect("build manifest with failed, skipped and missing checks");

    let gate = PromotionGate::new(sample_policy()).expect("construct gate");
    let err = gate
        .enforce(&manifest)
        .expect_err("failed, skipped, and missing required checks must block promotion");
    let PromotionError::Blocked(decision) = err else {
        panic!("expected PromotionError::Blocked, got {err:?}");
    };

    assert_eq!(decision.status(), PromotionStatus::Blocked);
    assert!(decision.is_blocked());
    assert!(!decision.is_eligible());
    assert!(decision.passed_required_checks().is_empty());
    assert!(decision.satisfied_requirements().is_empty());
    assert_eq!(
        decision.blocking_checks(),
        &[
            "contract-validation",
            "isolation-suite",
            "scenario-night-wire",
        ]
    );
    assert_eq!(
        decision.blocking_requirements(),
        &["R001", "R002", "R003", "R005", "R006", "R007", "R010"]
    );
    assert_eq!(decision.blockers().len(), 3);
    assert!(decision.blockers().iter().any(|b| {
        b.cause == BlockingCause::CheckFailed
            && b.check_id.as_deref() == Some("contract-validation")
            && b.requirement_ids == vec!["R001", "R002", "R003"]
    }));
    assert!(decision.blockers().iter().any(|b| {
        b.cause == BlockingCause::CheckSkipped
            && b.check_id.as_deref() == Some("isolation-suite")
            && b.requirement_ids == vec!["R010"]
    }));
    assert!(decision.blockers().iter().any(|b| {
        b.cause == BlockingCause::CheckMissing
            && b.check_id.as_deref() == Some("scenario-night-wire")
            && b.requirement_ids == vec!["R005", "R006", "R007"]
    }));

    let summary = decision.format_blocking_summary();
    for req in ["R001", "R002", "R003", "R005", "R006", "R007", "R010"] {
        assert!(
            summary.contains(req),
            "blocking summary must identify requirement {req}: {summary}"
        );
    }
}

#[test]
fn policy_required_check_completely_omitted_from_manifest_blocks_promotion() {
    // Manifest declares and passes ONLY contract-validation, omitting isolation-suite & scenario-night-wire completely.
    let partial_manifest =
        EvidenceManifestBuilder::new(sample_build("rc-omitted-checks"), sample_configuration())
            .contract_revisions(sample_contract_pins())
            .fixture_revisions(sample_fixture_pins())
            .add_environment(synthetic_linux_env())
            .add_check(passing_check(
                "contract-validation",
                &["R001", "R002", "R003"],
                "./scripts/validate-contracts",
            ))
            .build()
            .expect("manifest itself is internally valid");

    // Manifest has zero internal gaps, yet MUST be blocked against authoritative release policy!
    assert!(!partial_manifest.summary().has_required_gaps);

    let gate = PromotionGate::new(sample_policy()).expect("construct gate");
    let decision = gate
        .evaluate(&partial_manifest)
        .expect("evaluate partial manifest");

    assert!(decision.is_blocked());
    assert_eq!(decision.required_checks_evaluated(), 3);
    assert_eq!(decision.passed_required_checks(), &["contract-validation"]);
    assert_eq!(decision.satisfied_requirements(), &["R001", "R002", "R003"]);
    assert_eq!(
        decision.blocking_checks(),
        &["isolation-suite", "scenario-night-wire"]
    );
    assert_eq!(
        decision.blocking_requirements(),
        &["R005", "R006", "R007", "R010"]
    );
    assert!(
        decision
            .blockers()
            .iter()
            .all(|blocker| blocker.cause == BlockingCause::MissingFromManifest)
    );
}

#[test]
fn limitation_note_undiagnosed_retry_and_unrelated_passing_tests_never_substitute_for_passing_evidence()
 {
    let manifest =
        EvidenceManifestBuilder::new(sample_build("rc-no-substitutes"), sample_configuration())
            .contract_revisions(sample_contract_pins())
            .fixture_revisions(sample_fixture_pins())
            .add_environment(synthetic_linux_env())
            .required_checks(sample_required_specs())
            // Failed required check WITH a limitation note -> STILL BLOCKED.
            .add_check(
                CheckEvidence::failed(
                    "contract-validation",
                    ["R001", "R002", "R003"],
                    true,
                    "linux-ci-synthetic",
                    "./scripts/validate-contracts",
                    "openapi schema drift detected",
                )
                .with_limitation_note("known limitation tracked in follow-up ticket"),
            )
            // Passed required check WITH undiagnosed retry -> STILL BLOCKED.
            .add_check(
                CheckEvidence::passed(
                    "isolation-suite",
                    ["R010"],
                    true,
                    "linux-ci-synthetic",
                    "cargo test --locked -p terminalq-qualification --test isolation_tdd",
                )
                .with_retry(2, None),
            )
            // Passed required check WITH a limitation note trying to caveat passing evidence -> STILL BLOCKED.
            .add_check(
                CheckEvidence::passed(
                    "scenario-night-wire",
                    ["R005", "R006", "R007"],
                    true,
                    "linux-ci-synthetic",
                    "cargo test --locked -p terminalq-qualification --test synthetic_harness_tdd",
                )
                .with_limitation_note("ran reduced fixture subset only"),
            )
            // Unrelated optional passing tests claiming the exact same requirement IDs -> NEVER substitute!
            .add_check(CheckEvidence::passed(
                "unrelated-optional-smoke",
                ["R001", "R002", "R003", "R005", "R006", "R007", "R010"],
                false,
                "linux-ci-synthetic",
                "cargo test --locked -p terminalq-domain",
            ))
            .build()
            .expect("build manifest with prohibited substitutions");

    let gate = PromotionGate::new(sample_policy()).expect("construct gate");
    let decision = gate.evaluate(&manifest).expect("evaluate manifest");

    assert!(decision.is_blocked());
    assert!(decision.passed_required_checks().is_empty());
    assert!(decision.satisfied_requirements().is_empty());
    assert_eq!(
        decision.ignored_unrelated_passing_checks(),
        &["unrelated-optional-smoke"]
    );
    assert_eq!(
        decision.blocking_checks(),
        &[
            "contract-validation",
            "isolation-suite",
            "scenario-night-wire",
        ]
    );
    assert_eq!(
        decision.blocking_requirements(),
        &["R001", "R002", "R003", "R005", "R006", "R007", "R010"]
    );

    let failed_blocker = decision
        .blockers()
        .iter()
        .find(|b| b.check_id.as_deref() == Some("contract-validation"))
        .expect("contract-validation blocker");
    assert_eq!(failed_blocker.cause, BlockingCause::CheckFailed);
    assert!(failed_blocker.limitation_note_rejected);

    let retry_blocker = decision
        .blockers()
        .iter()
        .find(|b| b.check_id.as_deref() == Some("isolation-suite"))
        .expect("isolation-suite blocker");
    assert_eq!(retry_blocker.cause, BlockingCause::UndiagnosedRetry);
    assert!(retry_blocker.undiagnosed_retry);

    let limitation_blocker = decision
        .blockers()
        .iter()
        .find(|b| b.check_id.as_deref() == Some("scenario-night-wire"))
        .expect("scenario-night-wire blocker");
    assert_eq!(
        limitation_blocker.cause,
        BlockingCause::LimitationNoteSubstitution
    );
    assert!(limitation_blocker.limitation_note_rejected);
}

#[test]
fn diagnosed_retry_with_root_cause_is_eligible_when_all_other_required_checks_pass() {
    let manifest =
        EvidenceManifestBuilder::new(sample_build("rc-diagnosed-retry"), sample_configuration())
            .contract_revisions(sample_contract_pins())
            .fixture_revisions(sample_fixture_pins())
            .add_environment(synthetic_linux_env())
            .required_checks(sample_required_specs())
            .add_check(passing_check(
                "contract-validation",
                &["R001", "R002", "R003"],
                "./scripts/validate-contracts",
            ))
            .add_check(
                passing_check(
                    "isolation-suite",
                    &["R010"],
                    "cargo test --locked -p terminalq-qualification --test isolation_tdd",
                )
                .with_retry(
                    1,
                    Some(
                        "root cause fixed: isolated SQLite temp directory per worker before rerun"
                            .to_owned(),
                    ),
                ),
            )
            .add_check(passing_check(
                "scenario-night-wire",
                &["R005", "R006", "R007"],
                "cargo test --locked -p terminalq-qualification --test synthetic_harness_tdd",
            ))
            .build()
            .expect("build manifest with diagnosed retry");

    let gate = PromotionGate::new(sample_policy()).expect("construct gate");
    let decision = gate
        .enforce(&manifest)
        .expect("diagnosed retry with complete passing required checks should be eligible");

    assert!(decision.is_eligible());
    assert_eq!(decision.passed_required_checks().len(), 3);
    assert!(decision.blockers().is_empty());
}

#[test]
fn downgraded_optional_check_and_missing_requirement_binding_and_uncovered_requirement_block_promotion()
 {
    let policy = sample_policy()
        .with_required_requirements(["R018"])
        .expect("add extra required requirement");

    let manifest =
        EvidenceManifestBuilder::new(sample_build("rc-downgraded"), sample_configuration())
            .contract_revisions(sample_contract_pins())
            .fixture_revisions(sample_fixture_pins())
            .add_environment(synthetic_linux_env())
            // Policy requires contract-validation with R001, R002, R003, but manifest omits R003!
            .add_check(passing_check(
                "contract-validation",
                &["R001", "R002"],
                "./scripts/validate-contracts",
            ))
            // Policy requires isolation-suite as required=true, but manifest downgraded it to required=false!
            .add_check(CheckEvidence::passed(
                "isolation-suite",
                ["R010"],
                false,
                "linux-ci-synthetic",
                "cargo test --locked -p terminalq-qualification --test isolation_tdd",
            ))
            .add_check(passing_check(
                "scenario-night-wire",
                &["R005", "R006", "R007"],
                "cargo test --locked -p terminalq-qualification --test synthetic_harness_tdd",
            ))
            // Optional passing check claiming R018 cannot satisfy required requirement R018!
            .add_check(CheckEvidence::passed(
                "optional-r018-smoke",
                ["R018"],
                false,
                "linux-ci-synthetic",
                "cargo test --locked -p terminalq-qualification",
            ))
            .build()
            .expect("build manifest");

    let gate = PromotionGate::new(policy).expect("construct gate");
    let decision = gate.evaluate(&manifest).expect("evaluate manifest");

    assert!(decision.is_blocked());
    assert_eq!(decision.passed_required_checks(), &["scenario-night-wire"]);
    assert_eq!(decision.satisfied_requirements(), &["R005", "R006", "R007"]);
    assert_eq!(
        decision.blocking_checks(),
        &["contract-validation", "isolation-suite"]
    );
    assert_eq!(
        decision.blocking_requirements(),
        &["R001", "R002", "R003", "R010", "R018"]
    );
    assert_eq!(
        decision.ignored_unrelated_passing_checks(),
        &["optional-r018-smoke"]
    );
    assert!(decision.blockers().iter().any(|b| {
        b.cause == BlockingCause::MissingRequirementBinding
            && b.check_id.as_deref() == Some("contract-validation")
            && b.requirement_ids == vec!["R003"]
    }));
    assert!(decision.blockers().iter().any(|b| {
        b.cause == BlockingCause::DowngradedToOptional
            && b.check_id.as_deref() == Some("isolation-suite")
            && b.requirement_ids == vec!["R010"]
    }));
    assert!(decision.blockers().iter().any(|b| {
        b.cause == BlockingCause::UncoveredRequirement
            && b.check_id.is_none()
            && b.requirement_ids == vec!["R018"]
    }));
}

#[test]
fn additional_failed_required_check_in_manifest_blocks_even_when_not_listed_in_policy() {
    let manifest =
        EvidenceManifestBuilder::new(sample_build("rc-extra-failed"), sample_configuration())
            .contract_revisions(sample_contract_pins())
            .fixture_revisions(sample_fixture_pins())
            .add_environment(synthetic_linux_env())
            .required_checks(sample_required_specs())
            .add_check(passing_check(
                "contract-validation",
                &["R001", "R002", "R003"],
                "./scripts/validate-contracts",
            ))
            .add_check(passing_check(
                "isolation-suite",
                &["R010"],
                "cargo test --locked -p terminalq-qualification --test isolation_tdd",
            ))
            .add_check(passing_check(
                "scenario-night-wire",
                &["R005", "R006", "R007"],
                "cargo test --locked -p terminalq-qualification --test synthetic_harness_tdd",
            ))
            .add_check(CheckEvidence::failed(
                "accessibility-wcag-signoff",
                ["R014"],
                true,
                "linux-ci-synthetic",
                "npm --prefix apps/web test -- tests/accessibility.test.ts",
                "focus trap broke keyboard escape on modal",
            ))
            .build()
            .expect("build manifest");

    let gate = PromotionGate::new(sample_policy()).expect("construct gate");
    let decision = gate.evaluate(&manifest).expect("evaluate manifest");

    assert!(decision.is_blocked());
    assert_eq!(decision.required_checks_evaluated(), 4);
    assert_eq!(decision.passed_required_checks().len(), 3);
    assert_eq!(decision.blocking_checks(), &["accessibility-wcag-signoff"]);
    assert_eq!(decision.blocking_requirements(), &["R014"]);
}

#[test]
fn overlapping_requirement_is_never_satisfied_when_any_required_check_for_it_fails() {
    let policy = PromotionPolicy::new([
        RequiredCheckSpec::new("check-a", ["R010"], "Primary isolation suite"),
        RequiredCheckSpec::new("check-b", ["R010", "R011"], "Reconnect isolation suite"),
    ])
    .expect("build policy");

    let manifest =
        EvidenceManifestBuilder::new(sample_build("rc-overlap-req"), sample_configuration())
            .contract_revisions(sample_contract_pins())
            .fixture_revisions(sample_fixture_pins())
            .add_environment(synthetic_linux_env())
            .add_check(passing_check("check-a", &["R010"], "cargo test check-a"))
            .add_check(CheckEvidence::failed(
                "check-b",
                ["R010", "R011"],
                true,
                "linux-ci-synthetic",
                "cargo test check-b",
                "revoked participant received buffered event on reconnect",
            ))
            .build()
            .expect("build manifest");

    let gate = PromotionGate::new(policy).expect("construct gate");
    let decision = gate.evaluate(&manifest).expect("evaluate manifest");

    assert!(decision.is_blocked());
    assert_eq!(decision.passed_required_checks(), &["check-a"]);
    assert_eq!(decision.blocking_checks(), &["check-b"]);
    assert_eq!(decision.blocking_requirements(), &["R010", "R011"]);
    // R010 MUST NOT be listed as satisfied while check-b blocks it.
    assert!(decision.satisfied_requirements().is_empty());
}

#[test]
fn dirty_worktree_and_candidate_identity_mismatch_block_promotion_fail_closed() {
    let mut dirty_build = sample_build("rc-dirty-1");
    dirty_build.clean_worktree = false;

    let manifest = EvidenceManifestBuilder::new(dirty_build, sample_configuration())
        .contract_revisions(sample_contract_pins())
        .fixture_revisions(sample_fixture_pins())
        .add_environment(synthetic_linux_env())
        .required_checks(sample_required_specs())
        .add_check(passing_check(
            "contract-validation",
            &["R001", "R002", "R003"],
            "./scripts/validate-contracts",
        ))
        .add_check(passing_check(
            "isolation-suite",
            &["R010"],
            "cargo test --locked -p terminalq-qualification --test isolation_tdd",
        ))
        .add_check(passing_check(
            "scenario-night-wire",
            &["R005", "R006", "R007"],
            "cargo test --locked -p terminalq-qualification --test synthetic_harness_tdd",
        ))
        .build()
        .expect("build dirty manifest");

    let pinned_policy = sample_policy()
        .with_expected_release_id("rc-release-2")
        .expect("pin release_id")
        .with_expected_git_commit("0".repeat(40))
        .expect("pin git_commit")
        .with_expected_contracts_digest_sha256("1".repeat(64))
        .expect("pin contracts digest")
        .with_expected_fixtures_digest_sha256("2".repeat(64))
        .expect("pin fixtures digest");

    let gate = PromotionGate::new(pinned_policy).expect("construct gate");
    let decision = gate.evaluate(&manifest).expect("evaluate manifest");

    assert!(decision.is_blocked());
    assert_eq!(decision.blocking_requirements(), &["R017"]);
    assert!(
        decision
            .blockers()
            .iter()
            .any(|b| b.cause == BlockingCause::DirtyWorktree)
    );
    let identity_mismatches = decision
        .blockers()
        .iter()
        .filter(|b| b.cause == BlockingCause::CandidateIdentityMismatch)
        .count();
    assert_eq!(identity_mismatches, 4);
}

#[test]
fn required_live_capability_blocks_synthetic_only_candidate_and_passes_with_zero_spend_local_smoke()
{
    let policy = sample_policy()
        .with_required_verified_capabilities([LOCAL_ANVIL_CAPABILITY])
        .expect("require local-anvil-adapter live smoke");
    let gate = PromotionGate::new(policy).expect("construct gate");

    let synthetic_only = build_complete_passing_manifest("rc-live-gate");
    let blocked = gate
        .evaluate(&synthetic_only)
        .expect("evaluate synthetic-only manifest");
    assert!(blocked.is_blocked());
    assert_eq!(blocked.blocking_requirements(), &["R016"]);
    assert!(blocked.blockers().iter().any(|b| {
        b.cause == BlockingCause::UnverifiedRequiredCapability
            && b.capability.as_deref() == Some(LOCAL_ANVIL_CAPABILITY)
    }));

    let live_evidence = sample_live_smoke_evidence("rc-live-gate");
    let live_manifest =
        EvidenceManifestBuilder::new(sample_build("rc-live-gate"), sample_configuration())
            .contract_revisions(sample_contract_pins())
            .fixture_revisions(sample_fixture_pins())
            .add_environment(synthetic_linux_env())
            .required_checks(sample_required_specs())
            .add_check(passing_check(
                "contract-validation",
                &["R001", "R002", "R003"],
                "./scripts/validate-contracts",
            ))
            .add_check(passing_check(
                "isolation-suite",
                &["R010"],
                "cargo test --locked -p terminalq-qualification --test isolation_tdd",
            ))
            .add_check(passing_check(
                "scenario-night-wire",
                &["R005", "R006", "R007"],
                "cargo test --locked -p terminalq-qualification --test synthetic_harness_tdd",
            ))
            .with_live_smoke_evidence(&live_evidence)
            .expect("attach zero-spend local smoke evidence")
            .build()
            .expect("build manifest with local smoke");

    let eligible = gate
        .enforce(&live_manifest)
        .expect("zero-spend local smoke should satisfy required local-anvil-adapter capability");
    assert!(eligible.is_eligible());
    assert_eq!(eligible.verified_capabilities(), &[LOCAL_ANVIL_CAPABILITY]);
    assert_eq!(
        eligible.unverified_capabilities(),
        &["hosted-model", "personal-market-data"]
    );
}

#[test]
fn tampered_manifest_or_tampered_decision_and_invalid_policy_fail_closed() {
    // Empty policy MUST be rejected fail-closed.
    assert!(matches!(
        PromotionPolicy::new(Vec::<RequiredCheckSpec>::new()),
        Err(PromotionError::InvalidPolicy(_))
    ));

    // Duplicate check_id in policy MUST be rejected fail-closed.
    assert!(matches!(
        PromotionPolicy::new([
            RequiredCheckSpec::new("dup-check", ["R001"], "first"),
            RequiredCheckSpec::new("dup-check", ["R002"], "second"),
        ]),
        Err(PromotionError::InvalidPolicy(_))
    ));

    // Policy JSON round-trip & duplicate-key rejection.
    let policy = sample_policy();
    let policy_json = policy.to_pretty_json().expect("serialize policy");
    let loaded_policy = PromotionPolicy::from_json_str(&policy_json).expect("parse policy");
    assert_eq!(
        loaded_policy.schema_version,
        PROMOTION_POLICY_SCHEMA_VERSION
    );
    assert_eq!(
        loaded_policy.policy_sha256().expect("hash"),
        policy.policy_sha256().expect("hash")
    );
    let dup_key_policy = r#"{"schema_version": 1, "schema_version": 1, "required_checks": []}"#;
    assert!(PromotionPolicy::from_json_str(dup_key_policy).is_err());

    // Tampered manifest JSON MUST fail closed before promotion evaluation.
    let gate = PromotionGate::new(policy).expect("construct gate");
    let manifest = build_complete_passing_manifest("rc-tamper");
    let raw_manifest = manifest.to_pretty_json().expect("serialize manifest");
    let tampered_manifest = raw_manifest.replace("rc-tamper", "rc-forged");
    assert!(matches!(
        gate.enforce_manifest_json(&tampered_manifest),
        Err(PromotionError::Evidence(_))
    ));

    // Tampered PromotionDecision flipping blocked -> eligible MUST fail closed on deserialization.
    let blocked_manifest =
        EvidenceManifestBuilder::new(sample_build("rc-forged-decision"), sample_configuration())
            .contract_revisions(sample_contract_pins())
            .fixture_revisions(sample_fixture_pins())
            .add_environment(synthetic_linux_env())
            .required_checks(sample_required_specs())
            .add_check(CheckEvidence::failed(
                "contract-validation",
                ["R001", "R002", "R003"],
                true,
                "linux-ci-synthetic",
                "./scripts/validate-contracts",
                "schema mismatch",
            ))
            .build()
            .expect("build blocked manifest");
    let blocked_decision = gate
        .evaluate(&blocked_manifest)
        .expect("evaluate blocked manifest");
    let mut parsed_value: Value =
        serde_json::from_str(&blocked_decision.to_pretty_json().expect("json"))
            .expect("parse decision value");
    parsed_value["status"] = json!("eligible");
    let forged_json = serde_json::to_string_pretty(&parsed_value).expect("serialize forged");
    assert!(PromotionDecision::from_json_str(&forged_json).is_err());

    // Immutable persistence refuses silent overwrite and reloads cleanly.
    let dir = TempDirGuard::new("immutable");
    let manifest_path = manifest
        .write_content_addressed(dir.path())
        .expect("write immutable manifest");
    let from_file = gate
        .enforce_manifest_file(&manifest_path)
        .expect("enforce manifest from file");
    let decision_path = from_file
        .write_content_addressed(dir.path())
        .expect("write immutable decision");
    assert!(matches!(
        from_file.write_immutable(&decision_path),
        Err(PromotionError::AlreadyExists(_))
    ));
    let reloaded_decision = PromotionDecision::load_file(&decision_path).expect("load decision");
    assert_eq!(reloaded_decision, from_file);
}

#[tokio::test]
async fn end_to_end_scenario_manifest_feeds_promotion_gate_cleanly() {
    let root = repo_root();
    let scenario_path = root.join("scenarios/qualification/night-wire.json");
    let scenario = QualificationScenario::load_file(&scenario_path).expect("load scenario");
    let execution = execute_scenario(&scenario)
        .await
        .expect("execute synthetic Night Wire scenario");

    let artifact = ArtifactRecord::from_canonical_outcome(
        "night-wire-outcome",
        "artifacts/night-wire-outcome.json",
        &execution.outcome,
    )
    .expect("create outcome artifact");

    let policy = PromotionPolicy::new([
        RequiredCheckSpec::new(
            "contract-validation",
            ["R001", "R002", "R003"],
            "OpenAPI and SSE contract validation",
        ),
        RequiredCheckSpec::new(
            "scenario-night-wire",
            ["R005", "R006", "R007"],
            "Deterministic Night Wire scenario",
        ),
    ])
    .expect("build policy");

    let manifest =
        EvidenceManifestBuilder::new(sample_build("rc-e2e-night-wire"), sample_configuration())
            .contract_revisions(sample_contract_pins())
            .add_fixture_revision(
                RevisionPin::from_scenario("scenarios/qualification/night-wire.json", &scenario)
                    .expect("pin scenario"),
            )
            .add_environment(synthetic_linux_env())
            .add_artifact(artifact)
            .required_checks(policy.required_checks.clone())
            .add_check(passing_check(
                "contract-validation",
                &["R001", "R002", "R003"],
                "./scripts/validate-contracts",
            ))
            .add_check(CheckEvidence::from_scenario_result(
                "scenario-night-wire",
                ["R005", "R006", "R007"],
                true,
                "linux-ci-synthetic",
                "cargo test --locked -p terminalq-qualification --test synthetic_harness_tdd",
                &execution,
                Some("night-wire-outcome".to_owned()),
            ))
            .build()
            .expect("build end-to-end evidence manifest");

    let gate = PromotionGate::new(policy).expect("construct gate");
    let decision = gate
        .enforce(&manifest)
        .expect("end-to-end passing scenario candidate must be promotion eligible");
    assert!(decision.is_eligible());
    assert_eq!(
        decision.satisfied_requirements(),
        &["R001", "R002", "R003", "R005", "R006", "R007"]
    );
}

#[test]
fn ci_workflow_wires_fail_closed_promotion_gate_without_bypass_or_suppression() {
    let ci_path = repo_root().join(".github/workflows/ci.yml");
    let ci_text = fs::read_to_string(&ci_path).expect("read .github/workflows/ci.yml");

    // Strip comment-only lines and trailing comments so assertions test active workflow config only.
    let active_lines: Vec<String> = ci_text
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                return None;
            }
            let uncommented = line.split(" #").next().unwrap_or(line).trim_end();
            Some(uncommented.to_owned())
        })
        .collect();
    let active_text = active_lines.join("\n");

    // Must not contain any bypass directives anywhere in CI.
    for forbidden in [
        "continue-on-error",
        "|| true",
        "|| :",
        "; true",
        "; :",
        "set +e",
        "always()",
        "failure()",
    ] {
        assert!(
            !active_text.contains(forbidden),
            ".github/workflows/ci.yml must not contain fail-open directive {forbidden:?}"
        );
    }

    // Extract strictly the `promotion-gate:` job block (until the next top-level job under `jobs:`).
    let mut in_promotion_job = false;
    let mut promotion_job_lines = Vec::new();
    for line in &active_lines {
        if line == "  promotion-gate:" {
            in_promotion_job = true;
            promotion_job_lines.push(line.as_str());
            continue;
        }
        if in_promotion_job {
            let indent = line.len() - line.trim_start().len();
            if indent <= 2 && line.trim_end().ends_with(':') {
                break;
            }
            promotion_job_lines.push(line.as_str());
        }
    }
    assert!(
        !promotion_job_lines.is_empty(),
        "ci.yml must define a promotion-gate job"
    );
    let promotion_job = promotion_job_lines.join("\n");
    assert!(
        promotion_job.contains("needs: [contracts, rust, rust-msrv, web]"),
        "promotion-gate job must depend on contracts, rust, rust-msrv, and web jobs"
    );
    assert!(
        promotion_job.contains(
            "cargo test --locked -p terminalq-qualification --test ci_manifest_guard_tdd"
        ),
        "promotion-gate job must run the CI & manifest guard suite with --locked"
    );
    assert!(
        promotion_job.contains(
            "cargo run --locked -p terminalq-qualification --bin terminalq-promotion-gate"
        ) && promotion_job.contains("${GITHUB_SHA}")
            && promotion_job.contains("--require-clean-worktree"),
        "promotion-gate job must generate and verify a real GITHUB_SHA qualification manifest"
    );
}

#[test]
fn maximum_length_reasons_and_many_omitted_requirements_emit_valid_blocked_decision() {
    // Valid 1024-byte UTF-8 reason containing multi-byte characters near the truncation boundary.
    let mut long_reason = "failure-".to_owned();
    while long_reason.len() + 3 <= 1024 {
        long_reason.push('§');
        long_reason.push('x');
    }
    assert!(long_reason.len() <= 1024);
    assert!(long_reason.len() >= 1020);

    // 25 long requirement IDs whose joined string exceeds 1024 bytes when omitted.
    let many_reqs: Vec<String> = (0..25)
        .map(|i| format!("R-LONG-ACCEPTANCE-REQUIREMENT-IDENTIFIER-{i:03}-VERIFY"))
        .collect();
    assert!(many_reqs.join(", ").len() > 1024);

    let policy = PromotionPolicy::new([
        RequiredCheckSpec::new(
            "long-reason-failed-check",
            ["R001"],
            "Check with max-length failure reason",
        ),
        RequiredCheckSpec::new(
            "many-omitted-reqs-check",
            many_reqs.iter().cloned(),
            "Check whose omitted requirements exceed 1024 bytes when joined",
        ),
    ])
    .expect("build policy");

    let manifest =
        EvidenceManifestBuilder::new(sample_build("rc-long-details"), sample_configuration())
            .contract_revisions(sample_contract_pins())
            .fixture_revisions(sample_fixture_pins())
            .add_environment(synthetic_linux_env())
            .add_check(
                CheckEvidence::failed(
                    "long-reason-failed-check",
                    ["R001"],
                    true,
                    "linux-ci-synthetic",
                    "cargo test long-reason",
                    long_reason,
                )
                .with_limitation_note("known limitation")
                .with_retry(1, None),
            )
            // Only bind the first requirement so the other 24 long requirements are omitted.
            .add_check(passing_check(
                "many-omitted-reqs-check",
                &[many_reqs[0].as_str()],
                "cargo test many-omitted",
            ))
            .build()
            .expect("manifest with max-length reason is valid");

    let gate = PromotionGate::new(policy).expect("construct gate");
    let decision = gate.evaluate(&manifest).expect(
        "max-length reason and omitted req list must produce Blocked, never InvalidDecision",
    );

    assert!(decision.is_blocked());
    assert!(
        decision
            .blocking_requirements()
            .contains(&"R001".to_owned())
    );
    for req in &many_reqs {
        assert!(
            decision.blocking_requirements().contains(req),
            "omitted requirement {req} must be named in blocking_requirements"
        );
    }
    let failed_blocker = decision
        .blockers()
        .iter()
        .find(|b| b.cause == BlockingCause::CheckFailed)
        .expect("CheckFailed blocker");
    assert!(failed_blocker.detail.len() <= 1024);
    assert!(failed_blocker.detail.contains("limitation note rejected"));
    assert!(failed_blocker.detail.contains("undiagnosed retry recorded"));

    let missing_binding_blocker = decision
        .blockers()
        .iter()
        .find(|b| b.cause == BlockingCause::MissingRequirementBinding)
        .expect("MissingRequirementBinding blocker");
    assert!(missing_binding_blocker.detail.len() <= 1024);
    assert!(missing_binding_blocker.detail.contains("more)"));

    let roundtrip =
        PromotionDecision::from_json_str(&decision.to_pretty_json().expect("serialize decision"))
            .expect("decision with bounded details must round-trip cleanly");
    assert_eq!(roundtrip, decision);
}

#[test]
fn valid_policy_and_manifest_producing_over_512_blocking_checks_and_requirements_emit_valid_decision()
 {
    // 300 policy-required checks absent from manifest + 300 extra failed checks in manifest
    // => 600 blocking checks and 600 blocking requirements (> 512), both from individually valid inputs.
    let policy_specs: Vec<RequiredCheckSpec> = (0..300)
        .map(|i| {
            RequiredCheckSpec::new(
                format!("policy-check-{i:03}"),
                [format!("RPOL-{i:03}")],
                format!("Policy check {i}"),
            )
        })
        .collect();
    let policy = PromotionPolicy::new(policy_specs).expect("build 300-check policy");

    let mut builder =
        EvidenceManifestBuilder::new(sample_build("rc-large-valid"), sample_configuration())
            .contract_revisions(sample_contract_pins())
            .fixture_revisions(sample_fixture_pins())
            .add_environment(synthetic_linux_env());
    for i in 0..300 {
        builder = builder.add_check(CheckEvidence::failed(
            format!("manifest-extra-{i:03}"),
            [format!("RMAN-{i:03}")],
            true,
            "linux-ci-synthetic",
            "cargo test extra",
            "failed extra check",
        ));
    }
    let manifest = builder.build().expect("build 300-check manifest");

    let gate = PromotionGate::new(policy).expect("construct gate");
    let decision = gate
        .evaluate(&manifest)
        .expect("valid policy + manifest with >512 combined blockers must return Blocked");

    assert!(decision.is_blocked());
    assert_eq!(decision.required_checks_evaluated(), 600);
    assert_eq!(decision.blocking_checks().len(), 600);
    assert_eq!(decision.blocking_requirements().len(), 600);
    assert_eq!(decision.blockers().len(), 600);

    let roundtrip = PromotionDecision::from_json_str(
        &decision.to_pretty_json().expect("serialize large decision"),
    )
    .expect("600-blocker decision must round-trip cleanly");
    assert_eq!(roundtrip, decision);
}
