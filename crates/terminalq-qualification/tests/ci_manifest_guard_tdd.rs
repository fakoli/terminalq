#![forbid(unsafe_code)]

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use terminalq_api::health::APPLICATION_VERSION;
use terminalq_qualification::evidence::{
    ArtifactKind, ArtifactOrigin, ArtifactRecord, BuildIdentity, CheckEvidence,
    ConfigurationIdentity, EvidenceManifest, EvidenceManifestBuilder, ExecutionEnvironment,
    ExecutionMode, RequiredCheckSpec, RevisionPin,
};
use terminalq_qualification::fixtures::{QualificationFixture, canonical_json_bytes};
use terminalq_qualification::harness::HarnessConfig;
use terminalq_qualification::isolation::{
    IsolatedEnvSnapshot, IsolationEnforcementScope, IsolationSummary, ManifestGuardReason,
    ManifestProvenanceExpectation, QualificationManifestGuard, execute_isolated_qualification_run,
    is_fabricated_hex_digest, validate_isolation_summary,
};
use terminalq_qualification::promotion::{PromotionGate, PromotionPolicy};
use terminalq_qualification::scenario::{QualificationScenario, execute_scenario};
use terminalq_store::STORE_SCHEMA_VERSION;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn parse_ci_jobs(ci_text: &str) -> (Vec<String>, BTreeMap<String, Vec<String>>) {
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

    let mut jobs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut in_jobs = false;
    let mut current_job: Option<String> = None;

    for line in &active_lines {
        let indent = line.len() - line.trim_start().len();
        if indent == 0 {
            in_jobs = line == "jobs:";
            current_job = None;
            continue;
        }
        if !in_jobs {
            continue;
        }
        if indent == 2 && line.ends_with(':') {
            let job_name = line.trim().trim_end_matches(':').to_owned();
            jobs.insert(job_name.clone(), Vec::new());
            current_job = Some(job_name);
            continue;
        }
        if let Some(job_name) = &current_job {
            if let Some(lines) = jobs.get_mut(job_name) {
                lines.push(line.clone());
            }
        }
    }

    (active_lines, jobs)
}

fn extract_run_commands(job_lines: &[String]) -> Vec<String> {
    job_lines
        .iter()
        .filter_map(|line| {
            let trimmed = line.trim();
            trimmed
                .strip_prefix("- run:")
                .or_else(|| trimmed.strip_prefix("run:"))
                .map(|cmd| cmd.trim().to_owned())
        })
        .collect()
}

fn real_contract_pins() -> Vec<RevisionPin> {
    let root = repo_root();
    vec![
        RevisionPin::from_file("openapi", "contracts/openapi.yaml", "1.0.0", &root)
            .expect("pin openapi.yaml"),
        RevisionPin::from_file("events", "contracts/events.yaml", "1.0.0", &root)
            .expect("pin events.yaml"),
        RevisionPin::from_file("v1-baseline", "contracts/v1-baseline.json", "1.0.0", &root)
            .expect("pin v1-baseline.json"),
    ]
}

fn real_fixture_pin() -> RevisionPin {
    let root = repo_root();
    RevisionPin::from_file(
        "night-wire-standard",
        "scenarios/qualification/night-wire.json",
        "schema-v1",
        &root,
    )
    .expect("pin night-wire.json")
}

fn real_build_identity(git_commit: &str, clean_worktree: bool) -> BuildIdentity {
    let root = repo_root();
    let cargo_lock = RevisionPin::from_file("cargo-lock", "Cargo.lock", "workspace", &root)
        .expect("hash Cargo.lock");
    let web_lock =
        RevisionPin::from_file("web-lock", "apps/web/package-lock.json", "workspace", &root)
            .expect("hash apps/web/package-lock.json");

    BuildIdentity {
        release_id: "ci-2026.12.26".to_owned(),
        git_commit: git_commit.to_owned(),
        application_version: APPLICATION_VERSION.to_owned(),
        store_schema_version: STORE_SCHEMA_VERSION,
        rust_toolchain: "rustc 1.85.0 (4d91de4e4 2025-02-17)".to_owned(),
        dependency_lock_sha256: cargo_lock.sha256,
        web_lock_sha256: Some(web_lock.sha256),
        build_profile: "ci-locked".to_owned(),
        clean_worktree,
    }
}

fn real_configuration() -> ConfigurationIdentity {
    ConfigurationIdentity::new(
        "synthetic_isolated",
        "night-wire-standard-v1",
        [
            ("live_smoke", false),
            ("sse_framing_strict", true),
            ("synthetic_network_guard", true),
        ],
        [
            ("isolation_scope", json!("cooperative_harness_guard")),
            ("os_socket_sandbox_enforced", json!(false)),
        ],
    )
    .expect("valid configuration")
}

fn real_environment() -> ExecutionEnvironment {
    ExecutionEnvironment {
        environment_id: "linux-x86_64-ci".to_owned(),
        os: "linux".to_owned(),
        arch: "x86_64".to_owned(),
        execution_mode: ExecutionMode::SyntheticIsolated,
        browser: None,
        network_policy: "loopback-only-cooperative-guard".to_owned(),
        storage_mode: "isolated-sqlite-file".to_owned(),
        labels: BTreeMap::from([("runner".to_owned(), "ci-locked".to_owned())]),
    }
}

async fn build_real_qualification_manifest(
    git_commit: &str,
    clean_worktree: bool,
) -> (EvidenceManifest, IsolationSummary) {
    let root = repo_root();
    let scenario_path = root.join("scenarios/qualification/night-wire.json");
    let scenario = QualificationScenario::load_file(&scenario_path).expect("load scenario");

    let fixture = QualificationFixture::night_wire_default().expect("build night-wire fixture");
    let isolated = execute_isolated_qualification_run(
        fixture,
        HarnessConfig::default(),
        IsolatedEnvSnapshot::from_pairs([("PATH", "/usr/bin:/bin"), ("TZ", "UTC")]),
    )
    .await
    .expect("execute isolated qualification run");
    validate_isolation_summary(&isolated.isolation).expect("valid isolation summary");

    let scenario_result = execute_scenario(&scenario)
        .await
        .expect("execute Night Wire scenario");

    let outcome_artifact = ArtifactRecord::from_canonical_outcome(
        "night-wire-outcome",
        "artifacts/night-wire-outcome.json",
        &scenario_result.outcome,
    )
    .expect("create outcome artifact");
    let isolation_bytes =
        canonical_json_bytes(&isolated.isolation).expect("serialize isolation summary");
    let isolation_artifact = ArtifactRecord::from_bytes(
        "isolation-audit",
        ArtifactKind::TestReport,
        "artifacts/isolation-audit.json",
        "application/json",
        ArtifactOrigin::Synthetic,
        &isolation_bytes,
    )
    .expect("create isolation artifact");

    let required_specs = vec![
        RequiredCheckSpec::new(
            "isolated-qualification-run",
            ["R007", "R010"],
            "Isolated synthetic qualification run with verified loopback and live-store checks",
        ),
        RequiredCheckSpec::new(
            "scenario-night-wire",
            ["R005", "R006", "R007"],
            "Deterministic Night Wire synthetic scenario execution",
        ),
    ];

    let manifest = EvidenceManifestBuilder::new(
        real_build_identity(git_commit, clean_worktree),
        real_configuration(),
    )
    .contract_revisions(real_contract_pins())
    .add_fixture_revision(real_fixture_pin())
    .add_environment(real_environment())
    .add_artifact(outcome_artifact)
    .add_artifact(isolation_artifact.clone())
    .required_checks(required_specs)
    .add_check(CheckEvidence::from_scenario_result(
        "scenario-night-wire",
        ["R005", "R006", "R007"],
        true,
        "linux-x86_64-ci",
        "cargo run --locked -p terminalq-qualification --bin terminalq-promotion-gate",
        &scenario_result,
        Some("night-wire-outcome".to_owned()),
    ))
    .add_check(
        CheckEvidence::passed(
            "isolated-qualification-run",
            ["R007", "R010"],
            true,
            "linux-x86_64-ci",
            "cargo run --locked -p terminalq-qualification --bin terminalq-promotion-gate",
        )
        .with_outcome_sha256(isolation_artifact.sha256)
        .with_artifact_id("isolation-audit"),
    )
    .build()
    .expect("build real qualification manifest");

    (manifest, isolated.isolation)
}

#[test]
fn ci_workflow_enforces_msrv_fmt_clippy_embedded_web_diff_and_real_manifest_gate() {
    let ci_path = repo_root().join(".github/workflows/ci.yml");
    let ci_text = fs::read_to_string(&ci_path).expect("read .github/workflows/ci.yml");
    let (active_lines, jobs) = parse_ci_jobs(&ci_text);
    let active_text = active_lines.join("\n");

    // 1. Fail closed globally: zero suppression or bypass directives anywhere in CI.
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
            "ci.yml must not contain fail-open directive {forbidden:?}"
        );
    }

    // 2. Dedicated MSRV 1.85 job (D001).
    let msrv_lines = jobs
        .get("rust-msrv")
        .expect("ci.yml must define a dedicated `rust-msrv` job alongside `rust`");
    let msrv_text = msrv_lines.join("\n");
    let msrv_runs = extract_run_commands(msrv_lines);
    assert!(
        msrv_text.contains("dtolnay/rust-toolchain@1.85.0"),
        "rust-msrv job must pin dtolnay/rust-toolchain@1.85.0"
    );
    assert!(
        msrv_runs
            .iter()
            .any(|cmd| cmd == "cargo check --locked --workspace --all-targets"),
        "rust-msrv job must execute `cargo check --locked --workspace --all-targets`, got {msrv_runs:?}"
    );

    // 3. Stable Rust job enforces fmt, clippy (-D warnings), and workspace tests.
    let rust_lines = jobs.get("rust").expect("ci.yml must define a `rust` job");
    let rust_text = rust_lines.join("\n");
    let rust_runs = extract_run_commands(rust_lines);
    assert!(
        rust_text.contains("dtolnay/rust-toolchain@stable"),
        "rust job must run on dtolnay/rust-toolchain@stable alongside rust-msrv"
    );
    assert!(
        rust_text.contains("rustfmt") && rust_text.contains("clippy"),
        "rust job must install rustfmt and clippy components"
    );
    assert!(
        rust_runs
            .iter()
            .any(|cmd| cmd == "cargo fmt --all -- --check"),
        "rust job must run `cargo fmt --all -- --check`, got {rust_runs:?}"
    );
    assert!(
        rust_runs
            .iter()
            .any(|cmd| cmd == "cargo clippy --locked --workspace --all-targets -- -D warnings"),
        "rust job must run `cargo clippy --locked --workspace --all-targets -- -D warnings`, got {rust_runs:?}"
    );
    assert!(
        rust_runs
            .iter()
            .any(|cmd| cmd == "cargo test --locked --workspace"),
        "rust job must run `cargo test --locked --workspace`, got {rust_runs:?}"
    );

    // 4. Web job enforces `git diff --exit-code crates/terminalq-api/assets/web/`
    //    and untracked-file verification immediately after `npm --prefix apps/web run build` (D004, TQ-103).
    let web_lines = jobs.get("web").expect("ci.yml must define a `web` job");
    let web_runs = extract_run_commands(web_lines);
    let build_index = web_runs
        .iter()
        .position(|cmd| cmd == "npm --prefix apps/web run build")
        .expect("web job must run `npm --prefix apps/web run build`");
    let diff_index = web_runs
        .iter()
        .position(|cmd| cmd == "git diff --exit-code crates/terminalq-api/assets/web/")
        .expect("web job must run `git diff --exit-code crates/terminalq-api/assets/web/`");
    assert_eq!(
        diff_index,
        build_index + 1,
        "embedded web freshness check must execute immediately after `npm --prefix apps/web run build`"
    );
    let untracked_index = web_runs
        .iter()
        .position(|cmd| {
            cmd == r#"test -z "$(git status --porcelain --untracked-files=all -- crates/terminalq-api/assets/web/)""#
        })
        .expect("web job must reject newly emitted untracked files under crates/terminalq-api/assets/web/");
    assert_eq!(
        untracked_index,
        diff_index + 1,
        "untracked embedded web asset check must execute immediately after `git diff --exit-code`"
    );

    // 5. Promotion gate depends on all upstream jobs and runs real qualification
    //    manifest verification bound to GITHUB_SHA without fabricated stubs (TQ-123).
    let promo_lines = jobs
        .get("promotion-gate")
        .expect("ci.yml must define a `promotion-gate` job");
    let promo_text = promo_lines.join("\n");
    let promo_runs = extract_run_commands(promo_lines);
    assert!(
        promo_text.contains("needs: [contracts, rust, rust-msrv, web]"),
        "promotion-gate must depend on contracts, rust, rust-msrv, and web"
    );
    assert!(
        promo_runs.iter().any(|cmd| cmd
            == "cargo test --locked -p terminalq-qualification --test ci_manifest_guard_tdd"),
        "promotion-gate must run ci_manifest_guard_tdd, got {promo_runs:?}"
    );
    assert!(
        promo_runs.iter().any(|cmd| {
            cmd.contains(
                "cargo run --locked -p terminalq-qualification --bin terminalq-promotion-gate",
            ) && cmd.contains("${GITHUB_SHA}")
                && cmd.contains("--require-clean-worktree")
        }),
        "promotion-gate must run real terminalq-promotion-gate bound to GITHUB_SHA with --require-clean-worktree, got {promo_runs:?}"
    );
    for forbidden_stub in [
        "promotion_gate_tdd",
        "--stub",
        "--fake",
        "stub-pass",
        "fake-manifest",
    ] {
        assert!(
            !promo_text.contains(forbidden_stub),
            "promotion-gate must not rely on fabricated manifest stub {forbidden_stub:?}"
        );
    }
}

#[tokio::test]
async fn manifest_guard_accepts_valid_real_manifest_and_enforces_promotion_gate() {
    let commit = "8746494a813cadfecd71fdd812de90dc3137a8e6";
    let (manifest, isolation) = build_real_qualification_manifest(commit, true).await;

    assert_eq!(
        isolation.enforcement_scope,
        IsolationEnforcementScope::CooperativeHarnessGuard
    );
    assert!(!isolation.os_socket_sandbox_enforced);
    assert!(isolation.live_store_absent);

    let expectation =
        ManifestProvenanceExpectation::from_repo_root(&repo_root(), Some(commit.to_owned()), true)
            .expect("build repo provenance expectation");
    let guard = QualificationManifestGuard::new(expectation);

    guard
        .validate_manifest(&manifest)
        .expect("valid real qualification manifest must pass guard");

    let json_text = manifest.to_pretty_json().expect("serialize valid manifest");
    let reparsed = guard
        .validate_json(&json_text)
        .expect("serialized real manifest must pass strict JSON guard");
    assert_eq!(reparsed.manifest_sha256(), manifest.manifest_sha256());

    let policy = PromotionPolicy::new([
        RequiredCheckSpec::new(
            "isolated-qualification-run",
            ["R007", "R010"],
            "Isolated synthetic qualification run",
        ),
        RequiredCheckSpec::new(
            "scenario-night-wire",
            ["R005", "R006", "R007"],
            "Deterministic Night Wire synthetic scenario execution",
        ),
    ])
    .expect("valid policy")
    .with_expected_git_commit(commit)
    .expect("pin commit")
    .with_expected_contracts_digest_sha256(manifest.contracts_digest_sha256())
    .expect("pin contracts digest")
    .with_expected_fixtures_digest_sha256(manifest.fixtures_digest_sha256())
    .expect("pin fixtures digest");
    let gate = PromotionGate::new(policy).expect("construct promotion gate");

    let decision = guard
        .enforce_promotion(&gate, &manifest)
        .expect("valid real manifest must be promotion eligible");
    assert!(decision.is_eligible());
}

#[tokio::test]
async fn manifest_guard_rejects_missing_provenance_fields_and_stale_sha_fail_closed() {
    let commit = "8746494a813cadfecd71fdd812de90dc3137a8e6";
    let stale_commit = "215bd6a90123456789abcdef0123456789abcdef";
    let (valid_manifest, _) = build_real_qualification_manifest(commit, true).await;

    let expectation =
        ManifestProvenanceExpectation::from_repo_root(&repo_root(), Some(commit.to_owned()), true)
            .expect("repo provenance expectation");
    let guard = QualificationManifestGuard::new(expectation);

    // 1. Raw JSON omitting required top-level or nested provenance fields fails closed.
    let raw_json = valid_manifest.to_pretty_json().expect("serialize manifest");
    for omitted_path in [
        &["manifest_sha256"][..],
        &["contract_revisions"][..],
        &["fixture_revisions"][..],
        &["build", "git_commit"][..],
        &["build", "dependency_lock_sha256"][..],
    ] {
        let mut mutated: Value = serde_json::from_str(&raw_json).expect("parse JSON");
        match omitted_path {
            [top] => {
                mutated.as_object_mut().expect("root object").remove(*top);
            }
            [parent, child] => {
                mutated[*parent]
                    .as_object_mut()
                    .expect("nested object")
                    .remove(*child);
            }
            _ => unreachable!(),
        }
        let mutated_str = serde_json::to_string(&mutated).expect("re-serialize mutated JSON");
        let err = guard
            .validate_json(&mutated_str)
            .expect_err("omitted provenance field must fail closed");
        assert!(
            err.has_reason(ManifestGuardReason::InvalidManifestStructure),
            "expected InvalidManifestStructure for omitted {omitted_path:?}, got {err}"
        );
    }

    // 2. Missing `build.web_lock_sha256` fails closed.
    let mut build_no_web_lock = real_build_identity(commit, true);
    build_no_web_lock.web_lock_sha256 = None;
    let artifact = ArtifactRecord::from_bytes(
        "proof",
        ArtifactKind::TestReport,
        "artifacts/proof.json",
        "application/json",
        ArtifactOrigin::Synthetic,
        br#"{"verified":true}"#,
    )
    .expect("create artifact");
    let no_web_lock_manifest =
        EvidenceManifestBuilder::new(build_no_web_lock, real_configuration())
            .contract_revisions(real_contract_pins())
            .add_fixture_revision(real_fixture_pin())
            .add_environment(real_environment())
            .add_artifact(artifact.clone())
            .add_check(
                CheckEvidence::passed(
                    "scenario-night-wire",
                    ["R005"],
                    true,
                    "linux-x86_64-ci",
                    "cargo run --locked -p terminalq-qualification --bin terminalq-promotion-gate",
                )
                .with_outcome_sha256(artifact.sha256.clone())
                .with_artifact_id("proof"),
            )
            .build()
            .expect("build manifest without web_lock_sha256");
    let err = guard
        .validate_manifest(&no_web_lock_manifest)
        .expect_err("missing web_lock_sha256 must fail closed");
    assert!(err.has_reason(ManifestGuardReason::MissingRequiredProvenance));

    // 3. Missing required contract pin (`contracts/v1-baseline.json`) fails closed.
    let incomplete_contracts: Vec<RevisionPin> = real_contract_pins()
        .into_iter()
        .filter(|pin| pin.path != "contracts/v1-baseline.json")
        .collect();
    let missing_contract_manifest =
        EvidenceManifestBuilder::new(real_build_identity(commit, true), real_configuration())
            .contract_revisions(incomplete_contracts)
            .add_fixture_revision(real_fixture_pin())
            .add_environment(real_environment())
            .add_artifact(artifact.clone())
            .add_check(
                CheckEvidence::passed(
                    "scenario-night-wire",
                    ["R005"],
                    true,
                    "linux-x86_64-ci",
                    "cargo run --locked -p terminalq-qualification --bin terminalq-promotion-gate",
                )
                .with_outcome_sha256(artifact.sha256.clone())
                .with_artifact_id("proof"),
            )
            .build()
            .expect("build manifest missing baseline pin");
    let err = guard
        .validate_manifest(&missing_contract_manifest)
        .expect_err("missing v1-baseline.json pin must fail closed");
    assert!(err.has_reason(ManifestGuardReason::MissingRequiredProvenance));

    // 4. Passed required check omitting outcome_sha256 and artifact_ids fails closed.
    let unanchored_check_manifest =
        EvidenceManifestBuilder::new(real_build_identity(commit, true), real_configuration())
            .contract_revisions(real_contract_pins())
            .add_fixture_revision(real_fixture_pin())
            .add_environment(real_environment())
            .add_artifact(artifact.clone())
            .add_check(CheckEvidence::passed(
                "scenario-night-wire",
                ["R005"],
                true,
                "linux-x86_64-ci",
                "cargo test --locked -p terminalq-qualification --test synthetic_harness_tdd",
            ))
            .build()
            .expect("build manifest with unanchored passed check");
    let err = guard
        .validate_manifest(&unanchored_check_manifest)
        .expect_err("passed required check without outcome_sha256 or artifacts must fail closed");
    assert!(err.has_reason(ManifestGuardReason::MissingRequiredProvenance));

    // 5. Stale git_commit SHA fails closed with ProvenanceMismatch.
    let (stale_manifest, _) = build_real_qualification_manifest(stale_commit, true).await;
    let err = guard
        .validate_manifest(&stale_manifest)
        .expect_err("stale git_commit SHA must fail closed");
    assert!(err.has_reason(ManifestGuardReason::ProvenanceMismatch));

    // 6. Dirty worktree fails closed when clean worktree is required.
    let (dirty_manifest, _) = build_real_qualification_manifest(commit, false).await;
    let err = guard
        .validate_manifest(&dirty_manifest)
        .expect_err("dirty worktree must fail closed");
    assert!(err.has_reason(ManifestGuardReason::ProvenanceMismatch));
}

#[test]
fn manifest_guard_rejects_fabricated_stub_results_and_dishonest_isolation_claims() {
    let commit = "8746494a813cadfecd71fdd812de90dc3137a8e6";
    let guard = QualificationManifestGuard::new(ManifestProvenanceExpectation {
        expected_git_commit: Some(commit.to_owned()),
        require_clean_worktree: true,
        require_web_lock_sha256: true,
        require_check_outcome_and_artifacts: true,
        ..ManifestProvenanceExpectation::default()
    });

    // Direct entropy/pattern checks on fabricated hex digests.
    assert!(is_fabricated_hex_digest(&"0".repeat(40)));
    assert!(is_fabricated_hex_digest(&"a".repeat(64)));
    assert!(is_fabricated_hex_digest(&"deadbeef".repeat(8)));
    assert!(is_fabricated_hex_digest(&"01234567".repeat(8)));
    assert!(!is_fabricated_hex_digest(commit));

    let valid_artifact = ArtifactRecord::from_bytes(
        "proof",
        ArtifactKind::TestReport,
        "artifacts/proof.json",
        "application/json",
        ArtifactOrigin::Synthetic,
        br#"{"scenario":"night-wire","passed":true}"#,
    )
    .expect("valid artifact");

    // 1. Placeholder repeated lockfile SHA-256 ("a".repeat(64) as in TQ-123) fails closed.
    let mut stub_lock_build = real_build_identity(commit, true);
    stub_lock_build.dependency_lock_sha256 = "a".repeat(64);
    stub_lock_build.web_lock_sha256 = Some("b".repeat(64));
    let stub_lock_manifest = EvidenceManifestBuilder::new(stub_lock_build, real_configuration())
        .contract_revisions(real_contract_pins())
        .add_fixture_revision(real_fixture_pin())
        .add_environment(real_environment())
        .add_artifact(valid_artifact.clone())
        .add_check(
            CheckEvidence::passed(
                "scenario-night-wire",
                ["R005"],
                true,
                "linux-x86_64-ci",
                "cargo run --locked -p terminalq-qualification --bin terminalq-promotion-gate",
            )
            .with_outcome_sha256(valid_artifact.sha256.clone())
            .with_artifact_id("proof"),
        )
        .build()
        .expect("build manifest with placeholder lock digests");
    let err = guard
        .validate_manifest(&stub_lock_manifest)
        .expect_err("placeholder lock digests must fail closed");
    assert!(err.has_reason(ManifestGuardReason::FabricatedStubResult));

    // 2. Fabricated stub or fail-open commands (including whitespace-free shell forms) fail closed.
    for stub_command in [
        "true",
        "echo pass",
        "cargo test --locked -p terminalq-qualification --test promotion_gate_tdd",
        "./scripts/validate-contracts || true",
        "./scripts/validate-contracts||true",
        "./scripts/validate-contracts||:",
        "./scripts/validate-contracts;true",
        "./scripts/validate-contracts;:",
        "./scripts/validate-contracts && exit 0",
        "./scripts/validate-contracts&&exit 0",
        "terminalq-check --stub-pass",
    ] {
        let manifest =
            EvidenceManifestBuilder::new(real_build_identity(commit, true), real_configuration())
                .contract_revisions(real_contract_pins())
                .add_fixture_revision(real_fixture_pin())
                .add_environment(real_environment())
                .add_artifact(valid_artifact.clone())
                .add_check(
                    CheckEvidence::passed(
                        "scenario-night-wire",
                        ["R005"],
                        true,
                        "linux-x86_64-ci",
                        stub_command,
                    )
                    .with_outcome_sha256(valid_artifact.sha256.clone())
                    .with_artifact_id("proof"),
                )
                .build()
                .expect("build manifest with stub command");
        let err = guard
            .validate_manifest(&manifest)
            .expect_err("fabricated stub command must fail closed");
        assert!(
            err.has_reason(ManifestGuardReason::FabricatedStubResult),
            "expected FabricatedStubResult for command {stub_command:?}, got {err}"
        );
    }

    // 3. Fabricated periodic outcome_sha256 and empty zero-byte artifact fail closed.
    let empty_artifact = ArtifactRecord::from_bytes(
        "empty-stub",
        ArtifactKind::TestReport,
        "artifacts/empty.json",
        "application/json",
        ArtifactOrigin::Synthetic,
        b"",
    )
    .expect("create empty artifact");
    let fabricated_outcome_manifest =
        EvidenceManifestBuilder::new(real_build_identity(commit, true), real_configuration())
            .contract_revisions(real_contract_pins())
            .add_fixture_revision(real_fixture_pin())
            .add_environment(real_environment())
            .add_artifact(empty_artifact)
            .add_check(
                CheckEvidence::passed(
                    "scenario-night-wire",
                    ["R005"],
                    true,
                    "linux-x86_64-ci",
                    "cargo run --locked -p terminalq-qualification --bin terminalq-promotion-gate",
                )
                .with_outcome_sha256("deadbeef".repeat(8))
                .with_artifact_id("empty-stub"),
            )
            .build()
            .expect("build manifest with empty artifact and stub outcome");
    let err = guard
        .validate_manifest(&fabricated_outcome_manifest)
        .expect_err("empty artifact and periodic stub outcome_sha256 must fail closed");
    assert!(err.has_reason(ManifestGuardReason::FabricatedStubResult));

    // 4. Dishonest IsolationSummary claiming OS socket sandboxing under cooperative guard
    //    or reporting live store presence fails closed (TQ-136).
    let dishonest_summary = IsolationSummary {
        enforcement_scope: IsolationEnforcementScope::CooperativeHarnessGuard,
        os_socket_sandbox_enforced: true,
        allowed_count: 2,
        blocked_network_count: 0,
        blocked_credential_count: 0,
        blocked_missing_script_count: 0,
        blocked_adapter_payload_count: 0,
        registered_local_endpoint_count: 1,
        live_store_absent: true,
        ambient_blocked_env_counts: BTreeMap::new(),
        events: Vec::new(),
    };
    let err = validate_isolation_summary(&dishonest_summary)
        .expect_err("dishonest OS sandbox claim must fail closed");
    assert!(err.has_reason(ManifestGuardReason::IsolationAuditFailed));

    let live_store_leaked_summary = IsolationSummary {
        enforcement_scope: IsolationEnforcementScope::CooperativeHarnessGuard,
        os_socket_sandbox_enforced: false,
        allowed_count: 2,
        blocked_network_count: 0,
        blocked_credential_count: 0,
        blocked_missing_script_count: 0,
        blocked_adapter_payload_count: 0,
        registered_local_endpoint_count: 1,
        live_store_absent: false,
        ambient_blocked_env_counts: BTreeMap::new(),
        events: Vec::new(),
    };
    let err = validate_isolation_summary(&live_store_leaked_summary)
        .expect_err("live_store_absent=false must fail closed");
    assert!(err.has_reason(ManifestGuardReason::IsolationAuditFailed));

    // 5. Passed required check linking a TestReport artifact with mismatched outcome_sha256
    //    must fail closed (F004).
    let other_artifact = ArtifactRecord::from_bytes(
        "other-proof",
        ArtifactKind::TestReport,
        "artifacts/other-proof.json",
        "application/json",
        ArtifactOrigin::Synthetic,
        br#"{"different":"payload"}"#,
    )
    .expect("create other artifact");
    let mismatched_test_report_manifest =
        EvidenceManifestBuilder::new(real_build_identity(commit, true), real_configuration())
            .contract_revisions(real_contract_pins())
            .add_fixture_revision(real_fixture_pin())
            .add_environment(real_environment())
            .add_artifact(valid_artifact.clone())
            .add_check(
                CheckEvidence::passed(
                    "isolated-qualification-run",
                    ["R007", "R010"],
                    true,
                    "linux-x86_64-ci",
                    "cargo run --locked -p terminalq-qualification --bin terminalq-promotion-gate",
                )
                .with_outcome_sha256(other_artifact.sha256)
                .with_artifact_id("proof"),
            )
            .build()
            .expect("build manifest with unbound TestReport outcome_sha256");
    let err = guard
        .validate_manifest(&mismatched_test_report_manifest)
        .expect_err("TestReport artifact with mismatched outcome_sha256 must fail closed");
    assert!(err.has_reason(ManifestGuardReason::ProvenanceMismatch));

    // 6. Manifest configuration.settings claiming os_socket_sandbox_enforced=true or invalid
    //    isolation_scope must fail closed with IsolationAuditFailed (F005).
    for bad_settings in [
        vec![
            ("isolation_scope", json!("cooperative_harness_guard")),
            ("os_socket_sandbox_enforced", json!(true)),
        ],
        vec![("os_socket_sandbox_enforced", json!(true))],
        vec![
            ("isolation_scope", json!("os_seccomp_unimplemented")),
            ("os_socket_sandbox_enforced", json!(false)),
        ],
    ] {
        let bad_config = ConfigurationIdentity::new(
            "synthetic_isolated",
            "night-wire-standard-v1",
            [("live_smoke", false)],
            bad_settings,
        )
        .expect("build config with dishonest isolation settings");
        let dishonest_manifest = EvidenceManifestBuilder::new(
            real_build_identity(commit, true),
            bad_config,
        )
        .contract_revisions(real_contract_pins())
        .add_fixture_revision(real_fixture_pin())
        .add_environment(real_environment())
        .add_artifact(valid_artifact.clone())
        .add_check(
            CheckEvidence::passed(
                "scenario-night-wire",
                ["R005"],
                true,
                "linux-x86_64-ci",
                "cargo run --locked -p terminalq-qualification --bin terminalq-promotion-gate",
            )
            .with_outcome_sha256(valid_artifact.sha256.clone())
            .with_artifact_id("proof"),
        )
        .build()
        .expect("build dishonest isolation manifest");
        let err = guard
            .validate_manifest(&dishonest_manifest)
            .expect_err("dishonest configuration.settings isolation claim must fail closed");
        assert!(err.has_reason(ManifestGuardReason::IsolationAuditFailed));
    }

    // 7. Explicit expected_web_lock_sha256 rejects None even when require_web_lock_sha256=false (F008).
    let explicit_web_lock_guard = QualificationManifestGuard::new(ManifestProvenanceExpectation {
        expected_git_commit: Some(commit.to_owned()),
        expected_web_lock_sha256: real_build_identity(commit, true).web_lock_sha256,
        require_web_lock_sha256: false,
        require_clean_worktree: true,
        require_check_outcome_and_artifacts: true,
        ..ManifestProvenanceExpectation::default()
    });
    let mut no_web_lock_build = real_build_identity(commit, true);
    no_web_lock_build.web_lock_sha256 = None;
    let no_web_lock_manifest =
        EvidenceManifestBuilder::new(no_web_lock_build, real_configuration())
            .contract_revisions(real_contract_pins())
            .add_fixture_revision(real_fixture_pin())
            .add_environment(real_environment())
            .add_artifact(valid_artifact.clone())
            .add_check(
                CheckEvidence::passed(
                    "scenario-night-wire",
                    ["R005"],
                    true,
                    "linux-x86_64-ci",
                    "cargo run --locked -p terminalq-qualification --bin terminalq-promotion-gate",
                )
                .with_outcome_sha256(valid_artifact.sha256)
                .with_artifact_id("proof"),
            )
            .build()
            .expect("build manifest with missing web_lock_sha256");
    let err = explicit_web_lock_guard
        .validate_manifest(&no_web_lock_manifest)
        .expect_err("explicit expected_web_lock_sha256 must reject missing web_lock_sha256");
    assert!(err.has_reason(ManifestGuardReason::ProvenanceMismatch));
}

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let mut random = [0u8; 8];
        getrandom::getrandom(&mut random).expect("generate random suffix");
        let suffix: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let dir = std::env::temp_dir().join(format!("terminalq-ci-guard-{label}-{suffix}"));
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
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

fn init_temp_provenance_repo(temp_repo: &Path) -> String {
    let source_root = repo_root();
    for rel in [
        "Cargo.lock",
        "apps/web/package-lock.json",
        "contracts/openapi.yaml",
        "contracts/events.yaml",
        "contracts/v1-baseline.json",
        "scenarios/qualification/night-wire.json",
    ] {
        let dest = temp_repo.join(rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::copy(source_root.join(rel), dest).expect("copy provenance file");
    }

    for args in [
        &["init", "-q"][..],
        &["config", "user.name", "TerminalQ Test"][..],
        &["config", "user.email", "test@example.test"][..],
        &["add", "."][..],
        &["commit", "-q", "-m", "init provenance fixture"][..],
    ] {
        let status = Command::new("git")
            .arg("-C")
            .arg(temp_repo)
            .args(args)
            .status()
            .expect("run git in temp repo");
        assert!(status.success(), "git {args:?} must succeed in temp repo");
    }

    let head = Command::new("git")
        .arg("-C")
        .arg(temp_repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .expect("read temp repo HEAD");
    assert!(head.status.success());
    String::from_utf8(head.stdout)
        .expect("utf8 HEAD")
        .trim()
        .to_owned()
}

fn promotion_gate_binary() -> OsString {
    if let Some(path) = option_env!("CARGO_BIN_EXE_terminalq-promotion-gate") {
        return OsString::from(path);
    }
    std::env::var_os("CARGO_BIN_EXE_terminalq-promotion-gate")
        .expect("Cargo must expose CARGO_BIN_EXE_terminalq-promotion-gate")
}

#[tokio::test]
async fn promotion_gate_cli_rejects_dirty_worktree_extra_pins_missing_scope_and_flag_value_help() {
    let temp_dir = TempDirGuard::new("promo-cli");
    let temp_repo = temp_dir.path().join("repo");
    fs::create_dir_all(&temp_repo).expect("create temp repo");
    let commit = init_temp_provenance_repo(&temp_repo);

    let bin = promotion_gate_binary();

    // 1. Valid manifest accepted against clean temp repo and echoes verified isolation_scope.
    let (valid_manifest, _) = build_real_qualification_manifest(&commit, true).await;
    let valid_path = temp_dir.path().join("valid-manifest.json");
    valid_manifest
        .write_immutable(&valid_path)
        .expect("write valid manifest");

    let ok_output = Command::new(&bin)
        .args([
            "--repo-root",
            temp_repo.to_str().expect("utf8 path"),
            "--expected-git-commit",
            &commit,
            "--manifest",
            valid_path.to_str().expect("utf8 path"),
            "--require-clean-worktree",
        ])
        .output()
        .expect("run terminalq-promotion-gate");
    assert!(
        ok_output.status.success(),
        "valid manifest on clean repo must pass: stderr={}",
        String::from_utf8_lossy(&ok_output.stderr)
    );
    let stdout = String::from_utf8_lossy(&ok_output.stdout);
    assert!(stdout.contains("status=eligible"));
    assert!(stdout.contains("isolation_scope=cooperative_harness_guard"));

    // 2. Manifest carrying an extra unverified contract pin alters aggregate contracts_digest_sha256
    //    and MUST be rejected instead of circularly echoing loaded.contracts_digest_sha256() (F002).
    let mut extra_pins = real_contract_pins();
    extra_pins.push(
        RevisionPin::from_bytes(
            "extra-unverified",
            "contracts/extra.yaml",
            "1.0.0",
            b"extra: true\n",
        )
        .expect("extra pin"),
    );
    let proof_artifact = ArtifactRecord::from_bytes(
        "proof",
        ArtifactKind::TestReport,
        "artifacts/proof.json",
        "application/json",
        ArtifactOrigin::Synthetic,
        br#"{"verified":true}"#,
    )
    .expect("proof artifact");
    let extra_pin_manifest =
        EvidenceManifestBuilder::new(real_build_identity(&commit, true), real_configuration())
            .contract_revisions(extra_pins)
            .add_fixture_revision(real_fixture_pin())
            .add_environment(real_environment())
            .add_artifact(proof_artifact.clone())
            .add_check(
                CheckEvidence::passed(
                    "isolated-qualification-run",
                    ["R007", "R010"],
                    true,
                    "linux-x86_64-ci",
                    "cargo run --locked -p terminalq-qualification --bin terminalq-promotion-gate",
                )
                .with_outcome_sha256(proof_artifact.sha256.clone())
                .with_artifact_id("proof"),
            )
            .add_check(
                CheckEvidence::passed(
                    "scenario-night-wire",
                    ["R005", "R006", "R007"],
                    true,
                    "linux-x86_64-ci",
                    "cargo run --locked -p terminalq-qualification --bin terminalq-promotion-gate",
                )
                .with_outcome_sha256(proof_artifact.sha256.clone())
                .with_artifact_id("proof"),
            )
            .build()
            .expect("build extra-pin manifest");
    let extra_pin_path = temp_dir.path().join("extra-pin-manifest.json");
    extra_pin_manifest
        .write_immutable(&extra_pin_path)
        .expect("write extra-pin manifest");
    let extra_pin_output = Command::new(&bin)
        .args([
            "--repo-root",
            temp_repo.to_str().expect("utf8 path"),
            "--expected-git-commit",
            &commit,
            "--manifest",
            extra_pin_path.to_str().expect("utf8 path"),
            "--require-clean-worktree",
        ])
        .output()
        .expect("run terminalq-promotion-gate on extra-pin manifest");
    assert!(
        !extra_pin_output.status.success(),
        "manifest with extra unverified contract pin must be rejected fail-closed"
    );

    // 3. Manifest omitting isolation_scope from configuration.settings must be rejected (F003).
    let no_scope_config = ConfigurationIdentity::new(
        "synthetic_isolated",
        "night-wire-standard-v1",
        [("live_smoke", false)],
        [("heartbeat_interval_ms", json!(50))],
    )
    .expect("config without isolation_scope");
    let no_scope_manifest =
        EvidenceManifestBuilder::new(real_build_identity(&commit, true), no_scope_config)
            .contract_revisions(real_contract_pins())
            .add_fixture_revision(real_fixture_pin())
            .add_environment(real_environment())
            .add_artifact(proof_artifact.clone())
            .add_check(
                CheckEvidence::passed(
                    "isolated-qualification-run",
                    ["R007", "R010"],
                    true,
                    "linux-x86_64-ci",
                    "cargo run --locked -p terminalq-qualification --bin terminalq-promotion-gate",
                )
                .with_outcome_sha256(proof_artifact.sha256.clone())
                .with_artifact_id("proof"),
            )
            .add_check(
                CheckEvidence::passed(
                    "scenario-night-wire",
                    ["R005", "R006", "R007"],
                    true,
                    "linux-x86_64-ci",
                    "cargo run --locked -p terminalq-qualification --bin terminalq-promotion-gate",
                )
                .with_outcome_sha256(proof_artifact.sha256)
                .with_artifact_id("proof"),
            )
            .build()
            .expect("build manifest without isolation_scope");
    let no_scope_path = temp_dir.path().join("no-scope-manifest.json");
    no_scope_manifest
        .write_immutable(&no_scope_path)
        .expect("write no-scope manifest");
    let no_scope_output = Command::new(&bin)
        .args([
            "--repo-root",
            temp_repo.to_str().expect("utf8 path"),
            "--expected-git-commit",
            &commit,
            "--manifest",
            no_scope_path.to_str().expect("utf8 path"),
            "--require-clean-worktree",
        ])
        .output()
        .expect("run terminalq-promotion-gate on no-scope manifest");
    assert!(
        !no_scope_output.status.success(),
        "manifest missing configuration.settings.isolation_scope must fail closed"
    );

    // 4. --manifest with --require-clean-worktree rejects a dirty repository worktree (F002).
    fs::write(temp_repo.join("untracked-dirty.txt"), "dirty\n").expect("create dirty file");
    let dirty_output = Command::new(&bin)
        .args([
            "--repo-root",
            temp_repo.to_str().expect("utf8 path"),
            "--expected-git-commit",
            &commit,
            "--manifest",
            valid_path.to_str().expect("utf8 path"),
            "--require-clean-worktree",
        ])
        .output()
        .expect("run terminalq-promotion-gate on dirty repo");
    assert!(
        !dirty_output.status.success(),
        "--manifest with --require-clean-worktree must fail closed on dirty repo"
    );
    assert!(
        String::from_utf8_lossy(&dirty_output.stderr).contains("dirty"),
        "expected dirty worktree error, got: {}",
        String::from_utf8_lossy(&dirty_output.stderr)
    );

    // 5. `-h` in option-value position is treated as a value, not as `--help` (F010).
    let help_as_value = Command::new(&bin)
        .args([
            "--repo-root",
            temp_repo.to_str().expect("utf8 path"),
            "--manifest",
            "-h",
        ])
        .output()
        .expect("run terminalq-promotion-gate with --manifest -h");
    assert!(
        !help_as_value.status.success(),
        "--manifest -h must treat -h as a manifest path and fail rather than printing help"
    );
}
