use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use terminalq_api::health::APPLICATION_VERSION;
use terminalq_qualification::evidence::{
    ArtifactKind, ArtifactOrigin, ArtifactRecord, BuildIdentity, CapabilityCoverage, CheckEvidence,
    CheckStatus, ConfigurationIdentity, EVIDENCE_MANIFEST_SCHEMA_VERSION, EvidenceError,
    EvidenceManifest, EvidenceManifestBuilder, ExecutionEnvironment, ExecutionMode,
    RequiredCheckSpec, RevisionPin, UnverifiedReason,
};
use terminalq_qualification::live::{
    AdapterErrorCategory, Capability, CostAuthorization, DataScope, LOCAL_ANVIL_CAPABILITY,
    LOCAL_ANVIL_DESTINATION, LOCAL_SMOKE_OPT_IN, LOCAL_TEST_BOOK_SCOPE, LiveAuthorization,
    LiveDestination, LiveSmokeEvidence, LiveVerificationGate, LocalAnvilSmokeAdapter,
    LocalAnvilSmokeRequest, REQUIRED_RELEASE_LIVE_CAPABILITIES, ReleaseCapabilityInventory,
    SmokeObservation,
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
    let dir = std::env::temp_dir().join(format!("terminalq-evidence-{label}-{suffix}"));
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
        git_commit: "69b0bf12003c2739072b195199733f3fa1b98a21".to_owned(),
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
            ("viewports", json!([1440, 960, 390, 320])),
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

fn browser_env() -> ExecutionEnvironment {
    ExecutionEnvironment {
        environment_id: "linux-chromium".to_owned(),
        os: "linux".to_owned(),
        arch: "x86_64".to_owned(),
        execution_mode: ExecutionMode::SyntheticIsolated,
        browser: Some("chromium-134".to_owned()),
        network_policy: "loopback-only-isolated".to_owned(),
        storage_mode: "isolated-sqlite-file".to_owned(),
        labels: BTreeMap::from([("wcag".to_owned(), "2.2-aa".to_owned())]),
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
            "scenario-night-wire",
            ["R005", "R006", "R007"],
            "Deterministic Night Wire synthetic scenario execution",
        ),
        RequiredCheckSpec::new(
            "isolation-suite",
            ["R010"],
            "Principal, room and bot isolation suite",
        ),
    ]
}

fn sample_release_inventory_bytes(release_id: &str, extra_capabilities: &[&str]) -> Vec<u8> {
    let mut capabilities: Vec<&str> = REQUIRED_RELEASE_LIVE_CAPABILITIES.to_vec();
    capabilities.extend_from_slice(extra_capabilities);
    serde_json::to_vec(&json!({
        "schema_version": 1,
        "release_id": release_id,
        "inventory_complete": true,
        "live_capabilities": capabilities,
    }))
    .expect("serialize release inventory")
}

fn sample_release_inventory(release_id: &str) -> ReleaseCapabilityInventory {
    let bytes = sample_release_inventory_bytes(release_id, &[]);
    ReleaseCapabilityInventory::from_manifest_bytes(&bytes).expect("valid release inventory")
}

struct ZeroSpendLocalAdapter;

impl LocalAnvilSmokeAdapter for ZeroSpendLocalAdapter {
    type Error = &'static str;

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

#[tokio::test]
async fn release_manifest_binds_candidate_identity_real_scenario_outcome_and_unverified_capabilities()
 {
    let root = repo_root();
    let scenario_path = root.join("scenarios/qualification/night-wire.json");
    let scenario =
        QualificationScenario::load_file(&scenario_path).expect("load night-wire scenario");
    let scenario_result = execute_scenario(&scenario)
        .await
        .expect("execute deterministic Night Wire scenario");

    let outcome_artifact = ArtifactRecord::from_canonical_outcome(
        "art-night-wire-outcome",
        "artifacts/night-wire-standard.canonical.json",
        &scenario_result.outcome,
    )
    .expect("build canonical outcome artifact");

    let contract_report = ArtifactRecord::from_bytes(
        "art-contract-report",
        ArtifactKind::ContractReport,
        "artifacts/contracts.report.json",
        "application/json",
        ArtifactOrigin::Synthetic,
        br#"{"status":"ok","validators":["openapi","sse"]}"#,
    )
    .expect("build contract report artifact");

    let inventory_bytes =
        sample_release_inventory_bytes("rc-2026.12.25", &["broker-order-routing"]);
    let inventory = ReleaseCapabilityInventory::from_manifest_bytes(&inventory_bytes)
        .expect("valid extended release inventory");

    let manifest =
        EvidenceManifestBuilder::new(sample_build("rc-2026.12.25"), sample_configuration())
            .contract_revisions(sample_contract_pins())
            .add_fixture_revision(
                RevisionPin::from_scenario("scenarios/qualification/night-wire.json", &scenario)
                    .expect("pin canonical scenario"),
            )
            .add_environment(synthetic_linux_env())
            .add_environment(browser_env())
            .required_checks(sample_required_specs())
            .add_check(
                CheckEvidence::passed(
                    "contract-validation",
                    ["R001", "R002", "R003"],
                    true,
                    "linux-ci-synthetic",
                    "./scripts/validate-contracts",
                )
                .with_artifact_id("art-contract-report"),
            )
            .add_check(CheckEvidence::from_scenario_result(
                "scenario-night-wire",
                ["R005", "R006", "R007"],
                true,
                "linux-ci-synthetic",
                "cargo test --locked -p terminalq-qualification --test scenario_matrix_tdd",
                &scenario_result,
                Some("art-night-wire-outcome".to_owned()),
            ))
            .add_check(CheckEvidence::passed(
                "isolation-suite",
                ["R010"],
                true,
                "linux-ci-synthetic",
                "cargo test --locked -p terminalq-qualification --test isolation_tdd",
            ))
            .add_artifact(outcome_artifact.clone())
            .add_artifact(contract_report)
            .with_synthetic_capability_inventory_bytes(&inventory_bytes)
            .expect("bind extended synthetic capability inventory")
            .build()
            .expect("build complete synthetic release evidence manifest");

    assert_eq!(manifest.schema_version(), EVIDENCE_MANIFEST_SCHEMA_VERSION);
    assert!(manifest.manifest_id().starts_with("evid_"));
    assert!(manifest.candidate_id().starts_with("cand_"));
    assert_eq!(manifest.build().release_id, "rc-2026.12.25");
    assert_eq!(manifest.build().application_version, APPLICATION_VERSION);
    assert_eq!(manifest.build().store_schema_version, STORE_SCHEMA_VERSION);
    assert_eq!(manifest.contract_revisions().len(), 2);
    assert_eq!(manifest.fixture_revisions().len(), 1);
    assert_eq!(manifest.environments().len(), 2);
    assert_eq!(manifest.checks().len(), 3);
    assert_eq!(manifest.artifacts().len(), 2);

    let scenario_check = manifest
        .check("scenario-night-wire")
        .expect("scenario check recorded");
    assert_eq!(scenario_check.status, CheckStatus::Passed);
    assert_eq!(
        scenario_check.outcome_sha256.as_deref(),
        Some(scenario_result.outcome_sha256.as_str())
    );
    assert_eq!(scenario_check.artifact_ids, vec!["art-night-wire-outcome"]);
    assert_eq!(
        manifest
            .artifact("art-night-wire-outcome")
            .expect("artifact present")
            .sha256,
        outcome_artifact.sha256
    );

    // Synthetic-only run MUST NOT claim any live capability verified.
    assert!(!manifest.capabilities().live_verification_executed);
    assert!(manifest.capabilities().verified_capabilities.is_empty());
    assert_eq!(
        manifest
            .capabilities()
            .capability_inventory_sha256
            .as_deref(),
        Some(inventory.manifest_sha256())
    );
    let mut expected_unverified: Vec<&str> = REQUIRED_RELEASE_LIVE_CAPABILITIES.to_vec();
    expected_unverified.push("broker-order-routing");
    expected_unverified.sort();
    assert_eq!(
        manifest.summary().unverified_capabilities,
        expected_unverified,
        "extended release capability inventory must preserve every declared capability as unverified"
    );
    assert!(!manifest.summary().has_required_gaps);
    assert!(manifest.blocking_checks().is_empty());
    assert_eq!(manifest.summary().passed_required_checks, 3);
    assert_eq!(manifest.summary().required_checks, 3);
}

#[test]
fn regenerating_evidence_for_same_candidate_produces_identical_ids_digests_and_bytes_regardless_of_input_order()
 {
    let contracts = sample_contract_pins();
    let fixtures = sample_fixture_pins();
    let artifact_a = ArtifactRecord::from_bytes(
        "art-alpha",
        ArtifactKind::TestReport,
        "artifacts/alpha.json",
        "application/json",
        ArtifactOrigin::Synthetic,
        br#"{"passed":true}"#,
    )
    .expect("artifact alpha");
    let artifact_b = ArtifactRecord::from_bytes(
        "art-beta",
        ArtifactKind::CoverageReport,
        "artifacts/beta.json",
        "application/json",
        ArtifactOrigin::Synthetic,
        br#"{"coverage_pct":98}"#,
    )
    .expect("artifact beta");

    let first = EvidenceManifestBuilder::new(sample_build("v1.0.0-rc.1"), sample_configuration())
        .contract_revisions(contracts.clone())
        .fixture_revisions(fixtures.clone())
        .add_environment(synthetic_linux_env())
        .add_environment(browser_env())
        .required_checks(sample_required_specs())
        .add_check(
            CheckEvidence::passed(
                "contract-validation",
                ["R003", "R001", "R002"],
                true,
                "linux-ci-synthetic",
                "./scripts/validate-contracts",
            )
            .with_artifact_id("art-beta")
            .with_artifact_id("art-alpha"),
        )
        .add_check(CheckEvidence::passed(
            "scenario-night-wire",
            ["R007", "R005", "R006"],
            true,
            "linux-ci-synthetic",
            "cargo test --locked -p terminalq-qualification --test scenario_matrix_tdd",
        ))
        .add_check(CheckEvidence::passed(
            "isolation-suite",
            ["R010"],
            true,
            "linux-ci-synthetic",
            "cargo test --locked -p terminalq-qualification --test isolation_tdd",
        ))
        .add_artifact(artifact_a.clone())
        .add_artifact(artifact_b.clone())
        .build()
        .expect("build first manifest");

    // Permute every collection order and nested JSON setting order.
    let permuted_config = ConfigurationIdentity::new(
        "synthetic_isolated",
        "night-wire-standard-v1",
        [
            ("synthetic_network_guard", true),
            ("live_smoke", false),
            ("sse_framing_strict", true),
        ],
        [
            ("viewports", json!([1440, 960, 390, 320])),
            ("heartbeat_interval_ms", json!(50)),
            ("max_handoffs", json!(3)),
        ],
    )
    .expect("build permuted configuration");

    let mut reversed_contracts = contracts;
    reversed_contracts.reverse();
    let mut reversed_specs = sample_required_specs();
    reversed_specs.reverse();

    let second = EvidenceManifestBuilder::new(sample_build("v1.0.0-rc.1"), permuted_config)
        .contract_revisions(reversed_contracts)
        .fixture_revisions(fixtures)
        .add_environment(browser_env())
        .add_environment(synthetic_linux_env())
        .required_checks(reversed_specs)
        .add_check(CheckEvidence::passed(
            "isolation-suite",
            ["R010"],
            true,
            "linux-ci-synthetic",
            "cargo test --locked -p terminalq-qualification --test isolation_tdd",
        ))
        .add_check(CheckEvidence::passed(
            "scenario-night-wire",
            ["R005", "R006", "R007"],
            true,
            "linux-ci-synthetic",
            "cargo test --locked -p terminalq-qualification --test scenario_matrix_tdd",
        ))
        .add_check(
            CheckEvidence::passed(
                "contract-validation",
                ["R001", "R002", "R003"],
                true,
                "linux-ci-synthetic",
                "./scripts/validate-contracts",
            )
            .with_artifact_id("art-alpha")
            .with_artifact_id("art-beta"),
        )
        .add_artifact(artifact_b)
        .add_artifact(artifact_a)
        .build()
        .expect("build regenerated manifest");

    assert_eq!(first, second);
    assert_eq!(first.candidate_id(), second.candidate_id());
    assert_eq!(first.candidate_sha256(), second.candidate_sha256());
    assert_eq!(first.manifest_id(), second.manifest_id());
    assert_eq!(first.manifest_sha256(), second.manifest_sha256());
    assert_eq!(
        first.contracts_digest_sha256(),
        second.contracts_digest_sha256()
    );
    assert_eq!(
        first.fixtures_digest_sha256(),
        second.fixtures_digest_sha256()
    );
    assert_eq!(
        first.canonical_json_bytes().expect("first canonical bytes"),
        second
            .canonical_json_bytes()
            .expect("second canonical bytes")
    );
    assert_eq!(
        first.to_pretty_json().expect("first pretty json"),
        second.to_pretty_json().expect("second pretty json")
    );
    assert_eq!(
        first.content_addressed_filename(),
        second.content_addressed_filename()
    );
}

#[test]
fn missing_skipped_failed_and_undiagnosed_retry_evidence_is_explicit_and_never_omitted_or_waived() {
    let manifest =
        EvidenceManifestBuilder::new(sample_build("rc-gap-check"), sample_configuration())
            .contract_revisions(sample_contract_pins())
            .fixture_revisions(sample_fixture_pins())
            .add_environment(synthetic_linux_env())
            .required_checks([
                RequiredCheckSpec::new("check-a-failed", ["R008"], "Contract property suite"),
                RequiredCheckSpec::new("check-b-skipped", ["R015"], "Firefox nightly visual check"),
                RequiredCheckSpec::new("check-c-missing", ["R012"], "Backup restore qualification"),
                RequiredCheckSpec::new("check-d-flaky", ["R009"], "Concurrency verification"),
                RequiredCheckSpec::new("check-e-diagnosed", ["R011"], "Recovery convergence"),
            ])
            // Failed check with a limitation note MUST stay failed and blocking.
            .add_check(
                CheckEvidence::failed(
                    "check-a-failed",
                    ["R008"],
                    true,
                    "linux-ci-synthetic",
                    "cargo test --locked -p terminalq-api --test contract_property_tdd",
                    "RFC 9457 problem response omitted correlation header",
                )
                .with_limitation_note("known issue tracked for next sprint"),
            )
            // Skipped check with a limitation note MUST stay skipped and blocking.
            .add_check(
                CheckEvidence::skipped(
                    "check-b-skipped",
                    ["R015"],
                    true,
                    Some("linux-ci-synthetic".to_owned()),
                    "Firefox runner offline during nightly window",
                )
                .with_limitation_note("Chromium passed"),
            )
            // check-c-missing is intentionally NOT passed in; builder must emit it explicitly!
            // Passed on retry WITHOUT diagnosis MUST remain flagged & blocking.
            .add_check(
                CheckEvidence::passed(
                    "check-d-flaky",
                    ["R009"],
                    true,
                    "linux-ci-synthetic",
                    "cargo test --locked -p terminalq-qualification --test concurrency_tdd",
                )
                .with_retry(2, None),
            )
            // Passed on retry WITH explicit diagnosis counts as passing.
            .add_check(
                CheckEvidence::passed(
                    "check-e-diagnosed",
                    ["R011"],
                    true,
                    "linux-ci-synthetic",
                    "cargo test --locked -p terminalq-qualification --test event_recovery_tdd",
                )
                .with_retry(
                    1,
                    Some(
                        "root cause fixed: deterministic clock barrier added before reconnect"
                            .to_owned(),
                    ),
                ),
            )
            // Unrelated passing optional check CANNOT substitute for missing/failed required checks.
            .add_check(CheckEvidence::passed(
                "unrelated-smoke-bonus",
                ["R005"],
                false,
                "linux-ci-synthetic",
                "cargo test --locked -p terminalq-domain",
            ))
            .build()
            .expect("build manifest with explicit gaps");

    // Missing required check must be materialized explicitly rather than omitted.
    let missing = manifest
        .check("check-c-missing")
        .expect("missing required check must appear explicitly in manifest");
    assert_eq!(missing.status, CheckStatus::Missing);
    assert!(missing.required);
    assert_eq!(missing.requirement_ids, vec!["R012"]);
    assert!(missing.environment_id.is_none());
    assert!(missing.command.is_none());
    assert!(
        missing
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("not executed"))
    );

    let summary = manifest.summary();
    assert_eq!(summary.total_checks, 6);
    assert_eq!(summary.required_checks, 5);
    assert_eq!(summary.passed_required_checks, 1);
    assert_eq!(summary.failed_required_checks, vec!["check-a-failed"]);
    assert_eq!(summary.skipped_required_checks, vec!["check-b-skipped"]);
    assert_eq!(summary.missing_required_checks, vec!["check-c-missing"]);
    assert_eq!(
        summary.undiagnosed_retry_required_checks,
        vec!["check-d-flaky"]
    );
    assert!(summary.has_required_gaps);

    let blocking_ids: Vec<&str> = manifest
        .blocking_checks()
        .into_iter()
        .map(|check| check.check_id.as_str())
        .collect();
    assert_eq!(
        blocking_ids,
        vec![
            "check-a-failed",
            "check-b-skipped",
            "check-c-missing",
            "check-d-flaky",
        ]
    );
}

#[test]
fn authorized_local_anvil_smoke_marks_only_local_anvil_verified_and_keeps_others_unverified() {
    let inventory = sample_release_inventory("rc-live-smoke.1");
    let gate = LiveVerificationGate::from_opt_in_value(Some(LOCAL_SMOKE_OPT_IN));
    let authorization = LiveAuthorization::default()
        .authorize_capability(Capability::new(LOCAL_ANVIL_CAPABILITY))
        .authorize_destination(LiveDestination::new(
            LOCAL_ANVIL_DESTINATION,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9411),
        ))
        .authorize_data_scope(DataScope::new(LOCAL_TEST_BOOK_SCOPE))
        .authorize_cost(CostAuthorization::NoPaidSpend);
    let mut adapter = ZeroSpendLocalAdapter;
    let live_evidence = gate
        .run_local_anvil_smoke(&authorization, &inventory, &mut adapter)
        .expect("authorized zero-spend local smoke succeeds");

    let manifest = EvidenceManifestBuilder::new(
        sample_build("rc-live-smoke.1"),
        sample_configuration(),
    )
    .contract_revisions(sample_contract_pins())
    .fixture_revisions(sample_fixture_pins())
    .add_environment(synthetic_linux_env())
    .add_environment(ExecutionEnvironment {
        environment_id: "linux-local-smoke".to_owned(),
        os: "linux".to_owned(),
        arch: "x86_64".to_owned(),
        execution_mode: ExecutionMode::LocalLoopbackSmoke,
        browser: None,
        network_policy: "loopback-only-authorized-local-anvil".to_owned(),
        storage_mode: "local-test-book".to_owned(),
        labels: BTreeMap::new(),
    })
    .add_check(CheckEvidence::passed(
        "live-local-anvil-smoke",
        ["R016"],
        true,
        "linux-local-smoke",
        "terminalq-live-smoke --opt-in local-anvil-smoke --capability local-anvil-adapter --data-scope local-test-book --cost no-paid-spend",
    ))
    .with_live_smoke_evidence(&live_evidence)
    .expect("attach verified live smoke evidence")
    .build()
    .expect("build manifest with local smoke evidence");

    let caps = manifest.capabilities();
    assert!(caps.live_verification_executed);
    assert_eq!(
        caps.capability_inventory_sha256.as_deref(),
        Some(inventory.manifest_sha256())
    );
    assert_eq!(caps.verified_capabilities.len(), 1);
    assert_eq!(
        caps.verified_capabilities[0].capability,
        LOCAL_ANVIL_CAPABILITY
    );
    assert!(caps.verified_capabilities[0].loopback_only);
    assert_eq!(caps.verified_capabilities[0].paid_spend_microunits, 0);
    assert_eq!(
        caps.verified_capabilities[0].cost_authorization,
        "no-paid-spend"
    );

    assert_eq!(
        manifest.summary().unverified_capabilities,
        vec!["hosted-model", "personal-market-data"]
    );
    assert!(
        caps.unverified_capabilities
            .iter()
            .all(|item| item.reason == UnverifiedReason::NotAuthorized)
    );

    // Candidate identity stays bound to release_id; attaching smoke evidence from a different release fails closed.
    let wrong_release =
        EvidenceManifestBuilder::new(sample_build("rc-different.2"), sample_configuration())
            .contract_revisions(sample_contract_pins())
            .fixture_revisions(sample_fixture_pins())
            .add_environment(synthetic_linux_env())
            .add_check(CheckEvidence::passed(
                "synthetic-harness",
                ["R005"],
                true,
                "linux-ci-synthetic",
                "cargo test --locked -p terminalq-qualification --test synthetic_harness_tdd",
            ))
            .with_live_smoke_evidence(&live_evidence)
            .expect("live evidence itself is valid")
            .build()
            .expect_err(
                "release_id mismatch between build and live smoke evidence must fail closed",
            );
    assert!(matches!(
        wrong_release,
        EvidenceError::IntegrityMismatch {
            field: "build.release_id",
            ..
        }
    ));

    // Ephemeral loopback port differences do NOT change manifest digests for the same candidate.
    let authorization_alt_port = LiveAuthorization::default()
        .authorize_capability(Capability::new(LOCAL_ANVIL_CAPABILITY))
        .authorize_destination(LiveDestination::new(
            LOCAL_ANVIL_DESTINATION,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 41234),
        ))
        .authorize_data_scope(DataScope::new(LOCAL_TEST_BOOK_SCOPE))
        .authorize_cost(CostAuthorization::NoPaidSpend);
    let live_evidence_alt_port = gate
        .run_local_anvil_smoke(&authorization_alt_port, &inventory, &mut adapter)
        .expect("authorized zero-spend local smoke on alternate port");
    let manifest_alt_port = EvidenceManifestBuilder::new(
        sample_build("rc-live-smoke.1"),
        sample_configuration(),
    )
    .contract_revisions(sample_contract_pins())
    .fixture_revisions(sample_fixture_pins())
    .add_environment(synthetic_linux_env())
    .add_environment(ExecutionEnvironment {
        environment_id: "linux-local-smoke".to_owned(),
        os: "linux".to_owned(),
        arch: "x86_64".to_owned(),
        execution_mode: ExecutionMode::LocalLoopbackSmoke,
        browser: None,
        network_policy: "loopback-only-authorized-local-anvil".to_owned(),
        storage_mode: "local-test-book".to_owned(),
        labels: BTreeMap::new(),
    })
    .add_check(CheckEvidence::passed(
        "live-local-anvil-smoke",
        ["R016"],
        true,
        "linux-local-smoke",
        "terminalq-live-smoke --opt-in local-anvil-smoke --capability local-anvil-adapter --data-scope local-test-book --cost no-paid-spend",
    ))
    .with_live_smoke_evidence(&live_evidence_alt_port)
    .expect("attach alternate-port live smoke evidence")
    .build()
    .expect("build alternate-port manifest");
    assert_eq!(
        manifest.manifest_sha256(),
        manifest_alt_port.manifest_sha256()
    );
    assert_eq!(manifest.manifest_id(), manifest_alt_port.manifest_id());
}

#[test]
fn forged_live_smoke_evidence_cannot_claim_paid_spend_remote_host_or_unauthorized_capability() {
    let inventory = sample_release_inventory("rc-forge-test");

    // Forged non-zero paid spend.
    let paid_forged = LiveSmokeEvidence {
        release_id: "rc-forge-test".to_owned(),
        capability_manifest_sha256: inventory.manifest_sha256().to_owned(),
        capability: Capability::new(LOCAL_ANVIL_CAPABILITY),
        destination: LiveDestination::new(
            LOCAL_ANVIL_DESTINATION,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9411),
        ),
        data_scope: DataScope::new(LOCAL_TEST_BOOK_SCOPE),
        cost: CostAuthorization::NoPaidSpend,
        verified_capabilities: vec![Capability::new(LOCAL_ANVIL_CAPABILITY)],
        unverified_capabilities: vec![
            Capability::new("hosted-model"),
            Capability::new("personal-market-data"),
        ],
        paid_spend_microunits: 1,
    };
    assert!(matches!(
        CapabilityCoverage::from_live_smoke(&paid_forged),
        Err(EvidenceError::InvalidManifest(_))
    ));

    // Forged claim that hosted-model was verified.
    let hosted_forged = LiveSmokeEvidence {
        release_id: "rc-forge-test".to_owned(),
        capability_manifest_sha256: inventory.manifest_sha256().to_owned(),
        capability: Capability::new("hosted-model"),
        destination: LiveDestination::new(
            LOCAL_ANVIL_DESTINATION,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9411),
        ),
        data_scope: DataScope::new(LOCAL_TEST_BOOK_SCOPE),
        cost: CostAuthorization::NoPaidSpend,
        verified_capabilities: vec![Capability::new("hosted-model")],
        unverified_capabilities: vec![
            Capability::new(LOCAL_ANVIL_CAPABILITY),
            Capability::new("personal-market-data"),
        ],
        paid_spend_microunits: 0,
    };
    assert!(matches!(
        CapabilityCoverage::from_live_smoke(&hosted_forged),
        Err(EvidenceError::InvalidManifest(_))
    ));

    // Forged remote IP destination.
    let remote_forged = LiveSmokeEvidence {
        release_id: "rc-forge-test".to_owned(),
        capability_manifest_sha256: inventory.manifest_sha256().to_owned(),
        capability: Capability::new(LOCAL_ANVIL_CAPABILITY),
        destination: LiveDestination::new(
            LOCAL_ANVIL_DESTINATION,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10)), 443),
        ),
        data_scope: DataScope::new(LOCAL_TEST_BOOK_SCOPE),
        cost: CostAuthorization::NoPaidSpend,
        verified_capabilities: vec![Capability::new(LOCAL_ANVIL_CAPABILITY)],
        unverified_capabilities: vec![
            Capability::new("hosted-model"),
            Capability::new("personal-market-data"),
        ],
        paid_spend_microunits: 0,
    };
    assert!(matches!(
        CapabilityCoverage::from_live_smoke(&remote_forged),
        Err(EvidenceError::InvalidManifest(_))
    ));

    // Forged omission of required unverified capability.
    let omitted_unverified = LiveSmokeEvidence {
        release_id: "rc-forge-test".to_owned(),
        capability_manifest_sha256: inventory.manifest_sha256().to_owned(),
        capability: Capability::new(LOCAL_ANVIL_CAPABILITY),
        destination: LiveDestination::new(
            LOCAL_ANVIL_DESTINATION,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9411),
        ),
        data_scope: DataScope::new(LOCAL_TEST_BOOK_SCOPE),
        cost: CostAuthorization::NoPaidSpend,
        verified_capabilities: vec![Capability::new(LOCAL_ANVIL_CAPABILITY)],
        unverified_capabilities: vec![Capability::new("hosted-model")],
        paid_spend_microunits: 0,
    };
    assert!(matches!(
        CapabilityCoverage::from_live_smoke(&omitted_unverified),
        Err(EvidenceError::InvalidManifest(_))
    ));
}

#[test]
fn immutable_file_emission_prevents_overwrite_and_roundtrips_with_strict_tamper_detection() {
    let dir = TempDirGuard::new("immutability");
    let manifest = EvidenceManifestBuilder::new(sample_build("rc-immut.1"), sample_configuration())
        .contract_revisions(sample_contract_pins())
        .fixture_revisions(sample_fixture_pins())
        .add_environment(synthetic_linux_env())
        .add_check(CheckEvidence::passed(
            "synthetic-harness",
            ["R005", "R006"],
            true,
            "linux-ci-synthetic",
            "cargo test --locked -p terminalq-qualification --test synthetic_harness_tdd",
        ))
        .build()
        .expect("build immutable manifest");

    let emitted_path = manifest
        .write_content_addressed(dir.path())
        .expect("write content-addressed immutable manifest");
    assert!(emitted_path.exists());
    assert!(
        fs::metadata(&emitted_path)
            .expect("stat emitted manifest")
            .permissions()
            .readonly(),
        "emitted evidence manifest file must be marked read-only"
    );

    // Second write to same path MUST fail closed instead of overwriting.
    let overwrite_err = manifest
        .write_content_addressed(dir.path())
        .expect_err("re-writing existing immutable manifest path must fail closed");
    assert!(matches!(overwrite_err, EvidenceError::AlreadyExists(_)));

    // Loading back from disk must reproduce the exact manifest.
    let reloaded = EvidenceManifest::load_file(&emitted_path).expect("reload emitted manifest");
    assert_eq!(reloaded, manifest);

    // Compact canonical JSON also round-trips cleanly.
    let compact =
        String::from_utf8(manifest.canonical_json_bytes().expect("compact bytes")).expect("utf8");
    let from_compact =
        EvidenceManifest::from_json_str(&compact).expect("reload from compact canonical JSON");
    assert_eq!(from_compact, manifest);

    // Tampering with any field MUST fail integrity verification.
    let raw_json = manifest.to_pretty_json().expect("pretty json");

    // 1. Tamper with clean_worktree boolean.
    let mut tampered_build: Value = serde_json::from_str(&raw_json).expect("parse json");
    tampered_build["build"]["clean_worktree"] = json!(false);
    assert!(matches!(
        EvidenceManifest::from_json_str(&serde_json::to_string(&tampered_build).unwrap()),
        Err(EvidenceError::IntegrityMismatch {
            field: "candidate_sha256",
            ..
        })
    ));

    // 2. Tamper with check status (without updating summary/manifest digest).
    let mut tampered_check: Value = serde_json::from_str(&raw_json).expect("parse json");
    tampered_check["checks"][0]["status"] = json!("failed");
    tampered_check["checks"][0]["reason"] = json!("injected failure");
    assert!(matches!(
        EvidenceManifest::from_json_str(&serde_json::to_string(&tampered_check).unwrap()),
        Err(EvidenceError::IntegrityMismatch {
            field: "summary",
            ..
        })
    ));

    // 3. Tamper with manifest_id.
    let mut tampered_id: Value = serde_json::from_str(&raw_json).expect("parse json");
    tampered_id["manifest_id"] = json!("evid_000000000000000000000000");
    assert!(matches!(
        EvidenceManifest::from_json_str(&serde_json::to_string(&tampered_id).unwrap()),
        Err(EvidenceError::IntegrityMismatch {
            field: "manifest_id",
            ..
        })
    ));

    // 4. Unknown field rejected by deny_unknown_fields.
    let mut unknown_field: Value = serde_json::from_str(&raw_json).expect("parse json");
    unknown_field["waiver_override"] = json!(true);
    assert!(matches!(
        EvidenceManifest::from_json_str(&serde_json::to_string(&unknown_field).unwrap()),
        Err(EvidenceError::Parse(_))
    ));

    // 5. Duplicate JSON keys rejected before deserialization via BOTH from_json_str AND serde Deserialize.
    let duplicate_key_json = raw_json.replacen(
        "\"schema_version\": 1,",
        "\"schema_version\": 1, \"schema_version\": 1,",
        1,
    );
    assert!(matches!(
        EvidenceManifest::from_json_str(&duplicate_key_json),
        Err(EvidenceError::Parse(_))
    ));
    assert!(
        serde_json::from_str::<EvidenceManifest>(&duplicate_key_json).is_err(),
        "serde Deserialize must reject duplicate top-level keys"
    );

    let duplicate_setting_json = raw_json.replacen(
        "\"heartbeat_interval_ms\": 50,",
        "\"heartbeat_interval_ms\": 50, \"heartbeat_interval_ms\": 50,",
        1,
    );
    assert!(
        serde_json::from_str::<EvidenceManifest>(&duplicate_setting_json).is_err(),
        "serde Deserialize must reject duplicate keys inside configuration.settings"
    );

    let duplicate_label_json = raw_json.replacen(
        "\"runner\": \"ci-offline\"",
        "\"runner\": \"ci-offline\", \"runner\": \"ci-offline\"",
        1,
    );
    assert!(
        serde_json::from_str::<EvidenceManifest>(&duplicate_label_json).is_err(),
        "serde Deserialize must reject duplicate keys inside environments[].labels"
    );

    // 5b. Loading a directory instead of a regular file fails closed.
    assert!(matches!(
        EvidenceManifest::load_file(dir.path()),
        Err(EvidenceError::UnsafePath(_))
    ));

    // 6. Claiming live verification without live_verification_executed rejected.
    let mut forged_cap: Value = serde_json::from_str(&raw_json).expect("parse json");
    forged_cap["capabilities"]["verified_capabilities"] = json!([{
        "capability": "local-anvil-adapter",
        "destination_name": "local-anvil",
        "loopback_only": true,
        "data_scope": "local-test-book",
        "cost_authorization": "no-paid-spend",
        "paid_spend_microunits": 0,
        "capability_manifest_sha256": "c".repeat(64)
    }]);
    assert!(matches!(
        EvidenceManifest::from_json_str(&serde_json::to_string(&forged_cap).unwrap()),
        Err(EvidenceError::InvalidManifest(_))
    ));
}

#[test]
fn rejects_secrets_external_urls_path_traversal_and_broken_references() {
    // Forbidden credential key in configuration settings.
    let secret_config = ConfigurationIdentity::new(
        "synthetic_isolated",
        "seed-1",
        Vec::<(&str, bool)>::new(),
        [("api_key", json!("not-allowed"))],
    );
    assert!(matches!(
        secret_config,
        Err(EvidenceError::ForbiddenContent(_))
    ));

    // Forbidden secret token substrings (including tab/newline whitespace and headers) in text fields.
    for secret_sample in [
        "leaked header Bearer super-secret-value",
        "leaked header Bearer\tsuper-secret-value",
        "leaked header Bearer\nsuper-secret-value",
        "leaked header Authorization: Basic abc",
        "leaked query token=super-secret-value",
    ] {
        let secret_err =
            EvidenceManifestBuilder::new(sample_build("rc-secret"), sample_configuration())
                .contract_revisions(sample_contract_pins())
                .fixture_revisions(sample_fixture_pins())
                .add_environment(synthetic_linux_env())
                .add_check(CheckEvidence::failed(
                    "contract-validation",
                    ["R001"],
                    true,
                    "linux-ci-synthetic",
                    "./scripts/validate-contracts",
                    secret_sample,
                ))
                .build()
                .expect_err("secret pattern in failure reason must be rejected");
        assert!(
            matches!(secret_err, EvidenceError::ForbiddenContent(_)),
            "expected ForbiddenContent for {secret_sample:?}, got {secret_err:?}"
        );
    }

    // External URL rejected.
    let url_err = ConfigurationIdentity::new(
        "synthetic_isolated",
        "seed-1",
        Vec::<(&str, bool)>::new(),
        [("upstream", json!("https://api.example.test/v1"))],
    );
    assert!(matches!(url_err, Err(EvidenceError::ForbiddenContent(_))));

    // Unsafe path traversal and non-normalized '.' segments rejected on pins and artifacts.
    for unsafe_path in [
        "../secrets.txt",
        "./contracts/openapi.yaml",
        "contracts/./openapi.yaml",
        "contracts/openapi.yaml/.",
        "contracts//openapi.yaml",
        "contracts/openapi.yaml/",
        "/etc/passwd",
        "contracts\\openapi.yaml",
    ] {
        assert!(
            matches!(
                RevisionPin::from_bytes("bad", unsafe_path, "1", b"x"),
                Err(EvidenceError::UnsafePath(_))
            ),
            "expected UnsafePath for pin path {unsafe_path:?}"
        );
        assert!(
            matches!(
                ArtifactRecord::from_bytes(
                    "bad-path",
                    ArtifactKind::LogExcerpt,
                    unsafe_path,
                    "text/plain",
                    ArtifactOrigin::Synthetic,
                    b"x",
                ),
                Err(EvidenceError::UnsafePath(_))
            ),
            "expected UnsafePath for artifact path {unsafe_path:?}"
        );
    }

    // Unresolved environment reference rejected.
    let missing_env = EvidenceManifestBuilder::new(sample_build("rc-ref"), sample_configuration())
        .contract_revisions(sample_contract_pins())
        .fixture_revisions(sample_fixture_pins())
        .add_environment(synthetic_linux_env())
        .add_check(CheckEvidence::passed(
            "synthetic-harness",
            ["R005"],
            true,
            "nonexistent-env",
            "cargo test --locked",
        ))
        .build()
        .expect_err("unknown environment_id must be rejected");
    assert!(matches!(
        missing_env,
        EvidenceError::MissingReference {
            kind: "environment",
            ..
        }
    ));

    // Unresolved artifact reference rejected.
    let missing_artifact =
        EvidenceManifestBuilder::new(sample_build("rc-ref-art"), sample_configuration())
            .contract_revisions(sample_contract_pins())
            .fixture_revisions(sample_fixture_pins())
            .add_environment(synthetic_linux_env())
            .add_check(
                CheckEvidence::passed(
                    "synthetic-harness",
                    ["R005"],
                    true,
                    "linux-ci-synthetic",
                    "cargo test --locked",
                )
                .with_artifact_id("art-does-not-exist"),
            )
            .build()
            .expect_err("unknown artifact_id must be rejected");
    assert!(matches!(
        missing_artifact,
        EvidenceError::MissingReference {
            kind: "artifact",
            ..
        }
    ));

    // Downgrading a declared required check to required=false is rejected.
    let downgraded =
        EvidenceManifestBuilder::new(sample_build("rc-downgrade"), sample_configuration())
            .contract_revisions(sample_contract_pins())
            .fixture_revisions(sample_fixture_pins())
            .add_environment(synthetic_linux_env())
            .add_required_check(RequiredCheckSpec::new(
                "isolation-suite",
                ["R010"],
                "Isolation verification",
            ))
            .add_check(CheckEvidence::passed(
                "isolation-suite",
                ["R010"],
                false,
                "linux-ci-synthetic",
                "cargo test --locked -p terminalq-qualification --test isolation_tdd",
            ))
            .build()
            .expect_err("downgrading declared required check must fail closed");
    assert!(matches!(downgraded, EvidenceError::InvalidManifest(_)));

    // Manifest with zero required checks is rejected.
    let zero_required =
        EvidenceManifestBuilder::new(sample_build("rc-empty"), sample_configuration())
            .contract_revisions(sample_contract_pins())
            .fixture_revisions(sample_fixture_pins())
            .add_environment(synthetic_linux_env())
            .add_check(CheckEvidence::passed(
                "optional-only",
                ["R005"],
                false,
                "linux-ci-synthetic",
                "cargo test --locked",
            ))
            .build()
            .expect_err("manifest with zero required checks must fail closed");
    assert!(matches!(zero_required, EvidenceError::InvalidManifest(_)));

    // Omitting a declared requirement_id from a required check fails closed.
    let dropped_req =
        EvidenceManifestBuilder::new(sample_build("rc-drop-req"), sample_configuration())
            .contract_revisions(sample_contract_pins())
            .fixture_revisions(sample_fixture_pins())
            .add_environment(synthetic_linux_env())
            .add_required_check(RequiredCheckSpec::new(
                "contract-validation",
                ["R001", "R002"],
                "Contract validation",
            ))
            .add_check(CheckEvidence::passed(
                "contract-validation",
                ["R001"],
                true,
                "linux-ci-synthetic",
                "./scripts/validate-contracts",
            ))
            .build()
            .expect_err("dropping declared requirement_id must fail closed");
    assert!(matches!(dropped_req, EvidenceError::InvalidManifest(_)));

    // Duplicate check_id fails closed.
    let dup_check = EvidenceManifestBuilder::new(sample_build("rc-dup"), sample_configuration())
        .contract_revisions(sample_contract_pins())
        .fixture_revisions(sample_fixture_pins())
        .add_environment(synthetic_linux_env())
        .add_check(CheckEvidence::passed(
            "synthetic-harness",
            ["R005"],
            true,
            "linux-ci-synthetic",
            "cargo test --locked",
        ))
        .add_check(CheckEvidence::passed(
            "synthetic-harness",
            ["R005"],
            true,
            "linux-ci-synthetic",
            "cargo test --locked",
        ))
        .build()
        .expect_err("duplicate check_id must fail closed");
    assert!(matches!(
        dup_check,
        EvidenceError::DuplicateIdentifier { kind: "check", .. }
    ));

    // Secret key inside environment labels is rejected.
    let mut bad_env = synthetic_linux_env();
    bad_env
        .labels
        .insert("access_token".to_owned(), "redacted".to_owned());
    let env_secret_err =
        EvidenceManifestBuilder::new(sample_build("rc-env-secret"), sample_configuration())
            .contract_revisions(sample_contract_pins())
            .fixture_revisions(sample_fixture_pins())
            .add_environment(bad_env)
            .add_check(CheckEvidence::passed(
                "synthetic-harness",
                ["R005"],
                true,
                "linux-ci-synthetic",
                "cargo test --locked",
            ))
            .build()
            .expect_err("credential key inside environment labels must be rejected");
    assert!(matches!(env_secret_err, EvidenceError::ForbiddenContent(_)));

    // Symlink escaping root directory is rejected by RevisionPin::from_file.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let root_dir = TempDirGuard::new("symlink-root");
        let outside_dir = TempDirGuard::new("symlink-outside");
        let outside_file = outside_dir.path().join("outside.txt");
        fs::write(&outside_file, b"outside-secret").expect("write outside file");
        let link_path = root_dir.path().join("escaped.txt");
        symlink(&outside_file, &link_path).expect("create escaping symlink");
        let escape_err = RevisionPin::from_file("escaped", "escaped.txt", "1", root_dir.path())
            .expect_err("symlink escaping root_dir must be rejected");
        assert!(matches!(escape_err, EvidenceError::UnsafePath(_)));
    }
}
