#![forbid(unsafe_code)]

use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use terminalq_api::health::APPLICATION_VERSION;
use terminalq_qualification::evidence::{
    ArtifactKind, ArtifactOrigin, ArtifactRecord, BuildIdentity, CheckEvidence,
    ConfigurationIdentity, EvidenceManifest, EvidenceManifestBuilder, ExecutionEnvironment,
    ExecutionMode, RequiredCheckSpec, RevisionPin,
};
use terminalq_qualification::fixtures::{QualificationFixture, canonical_json_bytes};
use terminalq_qualification::harness::HarnessConfig;
use terminalq_qualification::isolation::{
    IsolatedEnvSnapshot, ManifestProvenanceExpectation, QualificationManifestGuard,
    execute_isolated_qualification_run, validate_isolation_summary,
};
use terminalq_qualification::promotion::{PromotionGate, PromotionPolicy};
use terminalq_qualification::scenario::{QualificationScenario, execute_scenario};
use terminalq_store::STORE_SCHEMA_VERSION;

const USAGE: &str = "Usage: terminalq-promotion-gate \
  [--repo-root PATH] \
  [--expected-git-commit SHA] \
  [--manifest PATH] \
  [--require-clean-worktree] \
  [--output-manifest PATH] \
  [--output-decision PATH]";

#[derive(Default)]
struct Arguments {
    repo_root: Option<PathBuf>,
    expected_git_commit: Option<String>,
    manifest: Option<PathBuf>,
    require_clean_worktree: bool,
    output_manifest: Option<PathBuf>,
    output_decision: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw
        .iter()
        .any(|argument| argument == "--help" || argument == "-h")
    {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }

    match run(&raw).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::from(2)
        }
    }
}

async fn run(raw: &[String]) -> Result<(), String> {
    let args = parse_arguments(raw)?;
    let repo_root = args.repo_root.unwrap_or_else(|| PathBuf::from("."));
    let head_commit = read_git_head(&repo_root)?;
    let expected_commit = match args.expected_git_commit {
        Some(explicit) => {
            if explicit != head_commit {
                return Err(format!(
                    "expected git commit {explicit} does not match checked-out HEAD {head_commit}"
                ));
            }
            explicit
        }
        None => head_commit,
    };

    let expectation = ManifestProvenanceExpectation::from_repo_root(
        &repo_root,
        Some(expected_commit.clone()),
        args.require_clean_worktree,
    )
    .map_err(|error| error.to_string())?;
    let guard = QualificationManifestGuard::new(expectation);

    let (manifest, policy) = match args.manifest {
        Some(manifest_path) => {
            let loaded = EvidenceManifest::load_file(&manifest_path)
                .map_err(|error| format!("failed to load manifest: {error}"))?;
            let policy = build_ci_promotion_policy(
                &expected_commit,
                loaded.contracts_digest_sha256(),
                loaded.fixtures_digest_sha256(),
                args.require_clean_worktree,
            )?;
            (loaded, policy)
        }
        None => {
            let generated =
                generate_real_manifest(&repo_root, &expected_commit, args.require_clean_worktree)
                    .await?;
            let policy = build_ci_promotion_policy(
                &expected_commit,
                generated.contracts_digest_sha256(),
                generated.fixtures_digest_sha256(),
                args.require_clean_worktree,
            )?;
            (generated, policy)
        }
    };

    let gate = PromotionGate::new(policy).map_err(|error| error.to_string())?;
    let decision = guard
        .enforce_promotion(&gate, &manifest)
        .map_err(|error| error.to_string())?;

    if let Some(output_manifest) = &args.output_manifest {
        manifest
            .write_immutable(output_manifest)
            .map_err(|error| error.to_string())?;
    }
    if let Some(output_decision) = &args.output_decision {
        decision
            .write_immutable(output_decision)
            .map_err(|error| error.to_string())?;
    }

    println!("status=eligible");
    println!("git_commit={}", manifest.build().git_commit);
    println!("manifest_id={}", manifest.manifest_id());
    println!("manifest_sha256={}", manifest.manifest_sha256());
    println!("decision_id={}", decision.decision_id());
    println!("decision_sha256={}", decision.decision_sha256());
    println!("isolation_scope=cooperative_harness_guard");
    Ok(())
}

async fn generate_real_manifest(
    repo_root: &Path,
    git_commit: &str,
    require_clean_worktree: bool,
) -> Result<EvidenceManifest, String> {
    let clean_worktree = is_git_worktree_clean(repo_root)?;
    if require_clean_worktree && !clean_worktree {
        return Err(
            "repository worktree is dirty while --require-clean-worktree is enabled".to_owned(),
        );
    }

    let rust_toolchain = read_rustc_version()?;
    let cargo_lock_pin = RevisionPin::from_file("cargo-lock", "Cargo.lock", "workspace", repo_root)
        .map_err(|error| error.to_string())?;
    let web_lock_pin = RevisionPin::from_file(
        "web-lock",
        "apps/web/package-lock.json",
        "workspace",
        repo_root,
    )
    .map_err(|error| error.to_string())?;

    let contract_pins = vec![
        RevisionPin::from_file("openapi", "contracts/openapi.yaml", "1.0.0", repo_root)
            .map_err(|error| error.to_string())?,
        RevisionPin::from_file("events", "contracts/events.yaml", "1.0.0", repo_root)
            .map_err(|error| error.to_string())?,
        RevisionPin::from_file(
            "v1-baseline",
            "contracts/v1-baseline.json",
            "1.0.0",
            repo_root,
        )
        .map_err(|error| error.to_string())?,
    ];
    let fixture_pin = RevisionPin::from_file(
        "night-wire-standard",
        "scenarios/qualification/night-wire.json",
        "schema-v1",
        repo_root,
    )
    .map_err(|error| error.to_string())?;

    let scenario_path = repo_root.join("scenarios/qualification/night-wire.json");
    let scenario = QualificationScenario::load_file(&scenario_path)
        .map_err(|error| format!("failed to load qualification scenario: {error}"))?;

    let fixture = QualificationFixture::night_wire_default()
        .map_err(|error| format!("failed to build isolated qualification fixture: {error}"))?;
    let isolated_outcome = execute_isolated_qualification_run(
        fixture,
        HarnessConfig::default(),
        IsolatedEnvSnapshot::from_current_process(),
    )
    .await
    .map_err(|error| format!("isolated qualification run failed: {error}"))?;
    validate_isolation_summary(&isolated_outcome.isolation).map_err(|error| error.to_string())?;

    let scenario_result = execute_scenario(&scenario)
        .await
        .map_err(|error| format!("deterministic Night Wire scenario failed: {error}"))?;

    let outcome_artifact = ArtifactRecord::from_canonical_outcome(
        "night-wire-outcome",
        "artifacts/night-wire-outcome.json",
        &scenario_result.outcome,
    )
    .map_err(|error| error.to_string())?;
    let isolation_bytes =
        canonical_json_bytes(&isolated_outcome.isolation).map_err(|error| error.to_string())?;
    let isolation_artifact = ArtifactRecord::from_bytes(
        "isolation-audit",
        ArtifactKind::TestReport,
        "artifacts/isolation-audit.json",
        "application/json",
        ArtifactOrigin::Synthetic,
        &isolation_bytes,
    )
    .map_err(|error| error.to_string())?;

    let short_sha = &git_commit[..12.min(git_commit.len())];
    let build = BuildIdentity {
        release_id: format!("ci-{short_sha}"),
        git_commit: git_commit.to_owned(),
        application_version: APPLICATION_VERSION.to_owned(),
        store_schema_version: STORE_SCHEMA_VERSION,
        rust_toolchain,
        dependency_lock_sha256: cargo_lock_pin.sha256,
        web_lock_sha256: Some(web_lock_pin.sha256),
        build_profile: "ci-locked".to_owned(),
        clean_worktree,
    };

    let configuration = ConfigurationIdentity::new(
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
    .map_err(|error| error.to_string())?;

    let environment = ExecutionEnvironment {
        environment_id: format!("{}-{}-ci", std::env::consts::OS, std::env::consts::ARCH),
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        execution_mode: ExecutionMode::SyntheticIsolated,
        browser: None,
        network_policy: "loopback-only-cooperative-guard".to_owned(),
        storage_mode: "isolated-sqlite-file".to_owned(),
        labels: BTreeMap::from([("runner".to_owned(), "ci-locked".to_owned())]),
    };

    let required_specs = ci_required_check_specs();
    let scenario_check = CheckEvidence::from_scenario_result(
        "scenario-night-wire",
        ["R005", "R006", "R007"],
        true,
        &environment.environment_id,
        "cargo run --locked -p terminalq-qualification --bin terminalq-promotion-gate",
        &scenario_result,
        Some("night-wire-outcome".to_owned()),
    );
    let isolation_check = CheckEvidence::passed(
        "isolated-qualification-run",
        ["R007", "R010"],
        true,
        &environment.environment_id,
        "cargo run --locked -p terminalq-qualification --bin terminalq-promotion-gate",
    )
    .with_outcome_sha256(isolation_artifact.sha256.clone())
    .with_artifact_id("isolation-audit");

    EvidenceManifestBuilder::new(build, configuration)
        .contract_revisions(contract_pins)
        .add_fixture_revision(fixture_pin)
        .add_environment(environment)
        .add_artifact(outcome_artifact)
        .add_artifact(isolation_artifact)
        .required_checks(required_specs)
        .add_check(scenario_check)
        .add_check(isolation_check)
        .build()
        .map_err(|error| error.to_string())
}

fn ci_required_check_specs() -> Vec<RequiredCheckSpec> {
    vec![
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
    ]
}

fn build_ci_promotion_policy(
    expected_git_commit: &str,
    expected_contracts_digest: &str,
    expected_fixtures_digest: &str,
    require_clean_worktree: bool,
) -> Result<PromotionPolicy, String> {
    PromotionPolicy::new(ci_required_check_specs())
        .map_err(|error| error.to_string())?
        .with_require_clean_worktree(require_clean_worktree)
        .with_expected_git_commit(expected_git_commit)
        .map_err(|error| error.to_string())?
        .with_expected_contracts_digest_sha256(expected_contracts_digest)
        .map_err(|error| error.to_string())?
        .with_expected_fixtures_digest_sha256(expected_fixtures_digest)
        .map_err(|error| error.to_string())
}

fn read_git_head(repo_root: &Path) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "HEAD"])
        .output()
        .map_err(|error| format!("failed to execute git rev-parse HEAD: {error}"))?;
    if !output.status.success() {
        return Err("git rev-parse HEAD exited non-zero".to_owned());
    }
    let commit = String::from_utf8(output.stdout)
        .map_err(|error| format!("git rev-parse HEAD output was not UTF-8: {error}"))?
        .trim()
        .to_owned();
    if commit.is_empty() {
        return Err("git rev-parse HEAD returned empty commit".to_owned());
    }
    Ok(commit)
}

fn is_git_worktree_clean(repo_root: &Path) -> Result<bool, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["status", "--porcelain"])
        .output()
        .map_err(|error| format!("failed to execute git status --porcelain: {error}"))?;
    if !output.status.success() {
        return Err("git status --porcelain exited non-zero".to_owned());
    }
    Ok(output.stdout.is_empty())
}

fn read_rustc_version() -> Result<String, String> {
    let output = Command::new("rustc")
        .arg("--version")
        .output()
        .map_err(|error| format!("failed to execute rustc --version: {error}"))?;
    if !output.status.success() {
        return Err("rustc --version exited non-zero".to_owned());
    }
    let version = String::from_utf8(output.stdout)
        .map_err(|error| format!("rustc --version output was not UTF-8: {error}"))?
        .trim()
        .to_owned();
    if version.is_empty() {
        return Err("rustc --version returned empty output".to_owned());
    }
    Ok(version)
}

fn parse_arguments(raw: &[String]) -> Result<Arguments, String> {
    let mut parsed = Arguments::default();
    let mut index = 0;
    while index < raw.len() {
        let flag = raw[index].as_str();
        index += 1;
        match flag {
            "--require-clean-worktree" => {
                parsed.require_clean_worktree = true;
            }
            "--repo-root"
            | "--expected-git-commit"
            | "--manifest"
            | "--output-manifest"
            | "--output-decision" => {
                let value = raw
                    .get(index)
                    .ok_or_else(|| format!("option {flag} requires a value"))?
                    .clone();
                index += 1;
                match flag {
                    "--repo-root" if parsed.repo_root.is_none() => {
                        parsed.repo_root = Some(PathBuf::from(value));
                    }
                    "--expected-git-commit" if parsed.expected_git_commit.is_none() => {
                        parsed.expected_git_commit = Some(value);
                    }
                    "--manifest" if parsed.manifest.is_none() => {
                        parsed.manifest = Some(PathBuf::from(value));
                    }
                    "--output-manifest" if parsed.output_manifest.is_none() => {
                        parsed.output_manifest = Some(PathBuf::from(value));
                    }
                    "--output-decision" if parsed.output_decision.is_none() => {
                        parsed.output_decision = Some(PathBuf::from(value));
                    }
                    _ => return Err(format!("option {flag} was repeated")),
                }
            }
            _ => return Err(format!("unknown option {flag:?}")),
        }
    }
    Ok(parsed)
}
