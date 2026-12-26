//! TDD verification for the versioned `ToolManifest` registry, uniform
//! `EvidenceEnvelope` contract and initial read-only tool suite
//! (`document_retrieve`, `portfolio_inspect`, `deterministic_calculate`).

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::sync::Arc;

use serde_json::{Value, json};
use terminalq_domain::bot::{ProcessingDestination, ToolId, ToolVersion};
use terminalq_domain::bot_run::BotRunId;
use terminalq_domain::identity::{Principal, PrincipalId, PrincipalKind};
use terminalq_domain::ids::Revision;
use terminalq_domain::policy::ServiceScope;
use terminalq_finance::{HoldingInput, demo_holdings};
use terminalq_runtime::tools::{
    CacheStatus, CalculationId, ConfidenceInfo, DocumentRecord, EvidenceEnvelope, EvidenceId,
    EvidenceSourceKind, EvidenceValidationError, EvidenceVisibility, ExecutionMode,
    INITIAL_READONLY_TOOL_VERSION, InMemoryDocumentProvider, MAX_FORMULA_SUMMARY_LEN,
    ManifestDispatchError, ManifestRegistryError, NetworkEgressPolicy, ReadOnlyToolSuite,
    SourceReference, StaticPortfolioProvider, TOOL_ID_DETERMINISTIC_CALCULATE,
    TOOL_ID_DOCUMENT_RETRIEVE, TOOL_ID_PORTFOLIO_INSPECT, ToolCallId, ToolEffectClass,
    ToolExecutionError, ToolHandler, ToolInvocationRequest, ToolManifest, ToolManifestKey,
    ToolManifestRegistry, ToolManifestSpec, ToolManifestStatus, ToolProviderError,
    ToolResourceLimits, deterministic_calculate_manifest_spec, document_retrieve_manifest_spec,
    portfolio_inspect_manifest_spec, register_initial_readonly_manifests,
};

const T0: &str = "2026-12-26T00:00:00Z";
const T1: &str = "2026-12-26T00:05:00Z";
const T2: &str = "2026-12-26T00:10:00Z";

fn human_operator() -> Principal {
    Principal::new(
        PrincipalId::parse("usr_operator_alpha").expect("valid human id"),
        PrincipalKind::Human,
        "Operator Alpha",
    )
    .expect("valid human principal")
}

fn bot_principal() -> Principal {
    Principal::new(
        PrincipalId::parse("bot_analyst_one").expect("valid bot id"),
        PrincipalKind::Bot,
        "Analyst Bot",
    )
    .expect("valid bot principal")
}

fn sample_documents() -> Arc<InMemoryDocumentProvider> {
    let q4_excerpt = "Apple revenue grew 6.1% YoY with services margin expanding to 74.2%.";
    let private_excerpt = "Owner private investment policy note: maintain 15% single-name cap.";
    let revoked_excerpt = "Revoked confidential draft that must never be returned.";

    Arc::new(InMemoryDocumentProvider::new(
        [
            DocumentRecord {
                document_id: "doc_filing_aapl_q4".to_owned(),
                title: "AAPL Q4 Filing Summary".to_owned(),
                source_name: "Synthetic filing index".to_owned(),
                source_kind: EvidenceSourceKind::Filing,
                locator: "synthetic://filings/doc_filing_aapl_q4".to_owned(),
                excerpt: q4_excerpt.to_owned(),
                content_digest: DocumentRecord::digest_excerpt(q4_excerpt),
                observation_time: "2026-12-25T21:00:00Z".to_owned(),
                visibility: EvidenceVisibility::Room,
                revoked: false,
            },
            DocumentRecord {
                document_id: "doc_private_ips".to_owned(),
                title: "Private Investment Policy Note (AAPL cap)".to_owned(),
                source_name: "Owner private notes".to_owned(),
                source_kind: EvidenceSourceKind::Document,
                locator: "synthetic://documents/doc_private_ips".to_owned(),
                excerpt: private_excerpt.to_owned(),
                content_digest: DocumentRecord::digest_excerpt(private_excerpt),
                observation_time: "2026-12-25T20:00:00Z".to_owned(),
                visibility: EvidenceVisibility::PrivateOwner,
                revoked: false,
            },
            DocumentRecord {
                document_id: "doc_revoked_note".to_owned(),
                title: "Revoked AAPL Memo".to_owned(),
                source_name: "Owner private notes".to_owned(),
                source_kind: EvidenceSourceKind::Document,
                locator: "synthetic://documents/doc_revoked_note".to_owned(),
                excerpt: revoked_excerpt.to_owned(),
                content_digest: DocumentRecord::digest_excerpt(revoked_excerpt),
                observation_time: "2026-12-25T19:00:00Z".to_owned(),
                visibility: EvidenceVisibility::PrivateOwner,
                revoked: true,
            },
        ],
        CacheStatus::CacheHit,
        EvidenceVisibility::PrivateOwner,
    ))
}

fn sample_portfolio() -> Arc<StaticPortfolioProvider> {
    Arc::new(StaticPortfolioProvider::demo(
        "book_demo_main",
        "2026-12-25T22:00:00Z",
    ))
}

fn setup_approved_suite() -> (
    ToolManifestRegistry,
    ReadOnlyToolSuite,
    Arc<InMemoryDocumentProvider>,
    Arc<StaticPortfolioProvider>,
) {
    let operator = human_operator();
    let mut registry = ToolManifestRegistry::new();
    register_initial_readonly_manifests(&mut registry, &operator, T0)
        .expect("initial read-only manifests must register");
    let docs = sample_documents();
    let portfolio = sample_portfolio();
    let suite = ReadOnlyToolSuite::with_initial_tools(docs.clone(), portfolio.clone());
    (registry, suite, docs, portfolio)
}

fn invocation(
    call_id: &str,
    evidence_id: &str,
    tool_id: &str,
    version: &str,
    mode: ExecutionMode,
    input: Value,
) -> ToolInvocationRequest {
    ToolInvocationRequest {
        call_id: ToolCallId::parse(call_id).expect("valid call_id"),
        evidence_id: EvidenceId::parse(evidence_id).expect("valid evidence_id"),
        run_id: BotRunId::parse("run_t307_001").expect("valid run_id"),
        tool_id: ToolId::parse(tool_id).expect("valid tool_id"),
        tool_version: ToolVersion::parse(version).expect("valid tool_version"),
        execution_mode: mode,
        retrieved_at: T1.to_owned(),
        input,
    }
}

// ---------------------------------------------------------------------------
// 1. Versioned ToolManifest Registry: approval, immutability & safe disablement
// ---------------------------------------------------------------------------

#[test]
fn registry_allows_only_operator_approved_enabled_manifests_and_preserves_disabled_history() {
    let operator = human_operator();
    let bot = bot_principal();
    let mut registry = ToolManifestRegistry::new();
    let docs = sample_documents();
    let portfolio = sample_portfolio();
    let suite = ReadOnlyToolSuite::with_initial_tools(docs, portfolio);

    let key = ToolManifestKey::parse(TOOL_ID_DOCUMENT_RETRIEVE, INITIAL_READONLY_TOOL_VERSION)
        .expect("valid key");

    // 1. Unknown version fails closed.
    let req = invocation(
        "tc_001",
        "ev_001",
        TOOL_ID_DOCUMENT_RETRIEVE,
        INITIAL_READONLY_TOOL_VERSION,
        ExecutionMode::Synthetic,
        json!({ "document_id": "doc_filing_aapl_q4" }),
    );
    let err = suite
        .execute(&registry, &req)
        .expect_err("unknown manifest version must fail closed");
    assert_eq!(
        err,
        ToolExecutionError::ManifestDenied(ManifestDispatchError::UnknownToolVersion {
            key: key.clone()
        })
    );

    // 2. Bots cannot register-approved manifests.
    let bot_err = registry
        .register_approved(&bot, document_retrieve_manifest_spec(), T0)
        .expect_err("bots must not approve tool manifests");
    assert_eq!(
        bot_err,
        ManifestRegistryError::OperatorMustBeHuman {
            principal: bot.id().clone()
        }
    );

    // 3. Staged unapproved manifest is inspectable, cannot be enabled without approval,
    //    and fails closed on dispatch.
    let staged = registry
        .register_unapproved(&bot, document_retrieve_manifest_spec(), T0)
        .expect("unapproved candidate may be staged");
    assert_eq!(staged.status(), ToolManifestStatus::PendingApproval);
    assert!(staged.approved_by().is_none());
    assert!(!staged.is_dispatchable());
    assert!(registry.inspect(&key).is_some());
    assert!(registry.list_dispatchable().is_empty());

    let enable_bypass = registry
        .enable(&operator, &key, staged.revision(), T1)
        .expect_err("enable() must not bypass human approval");
    assert_eq!(
        enable_bypass,
        ManifestRegistryError::ManifestNotApproved { key: key.clone() }
    );

    let unapproved_err = suite
        .execute(&registry, &req)
        .expect_err("unapproved manifest must fail closed on dispatch");
    assert_eq!(
        unapproved_err,
        ToolExecutionError::ManifestDenied(ManifestDispatchError::UnapprovedToolVersion {
            key: key.clone()
        })
    );

    // Bots cannot approve staged manifests either.
    assert_eq!(
        registry.approve(&bot, &key, staged.revision(), T1),
        Err(ManifestRegistryError::OperatorMustBeHuman {
            principal: bot.id().clone()
        })
    );

    // 4. Human operator approves -> dispatch succeeds and produces a receipt/envelope.
    let approved = registry
        .approve(&operator, &key, staged.revision(), T1)
        .expect("human operator approval succeeds");
    assert_eq!(approved.status(), ToolManifestStatus::Enabled);
    assert_eq!(approved.approved_by(), Some(operator.id()));
    assert_eq!(approved.revision(), Revision::new(2).unwrap());
    assert!(approved.is_dispatchable());

    let prior_envelope = suite
        .execute(&registry, &req)
        .expect("approved enabled manifest dispatches");
    assert_eq!(prior_envelope.tool_id.as_str(), TOOL_ID_DOCUMENT_RETRIEVE);
    assert_eq!(
        prior_envelope.tool_version.as_str(),
        INITIAL_READONLY_TOOL_VERSION
    );

    // 5. Duplicate registration of the same (tool_id, version) fails (immutable contract).
    assert_eq!(
        registry.register_approved(&operator, document_retrieve_manifest_spec(), T2),
        Err(ManifestRegistryError::DuplicateToolVersion { key: key.clone() })
    );

    // 6. Human operator disables manifest safely -> dispatch fails closed, while
    //    historical manifest remains intact and inspectable for prior receipts.
    let stale_rev = Revision::new(1).unwrap();
    assert!(matches!(
        registry.disable(&operator, &key, stale_rev, "retiring v1", T2),
        Err(ManifestRegistryError::RevisionMismatch { .. })
    ));

    let disabled = registry
        .disable(
            &operator,
            &key,
            approved.revision(),
            "superseded by reviewed maintenance",
            T2,
        )
        .expect("operator disable succeeds");
    assert_eq!(disabled.status(), ToolManifestStatus::Disabled);
    assert_eq!(disabled.disabled_at(), Some(T2));
    assert_eq!(disabled.disabled_by(), Some(operator.id()));
    assert!(!disabled.is_dispatchable());

    let disabled_err = suite
        .execute(&registry, &req)
        .expect_err("disabled manifest must fail closed on dispatch");
    assert!(matches!(
        disabled_err,
        ToolExecutionError::ManifestDenied(ManifestDispatchError::DisabledToolVersion { .. })
    ));

    // Historical receipt inspection still resolves exact immutable schemas & digests.
    let historical = registry
        .inspect_for_receipt(&prior_envelope.tool_id, &prior_envelope.tool_version)
        .expect("disabled historical manifest must remain inspectable for prior receipts");
    assert_eq!(historical.status(), ToolManifestStatus::Disabled);
    assert_eq!(
        historical.input_schema_digest(),
        approved.input_schema_digest()
    );
    assert_eq!(
        historical.output_schema_digest(),
        approved.output_schema_digest()
    );
    assert_eq!(historical.approved_by(), Some(operator.id()));
    let openapi_doc = historical
        .to_openapi_json()
        .expect("disabled approved manifest serializes to OpenAPI shape");
    assert_eq!(openapi_doc["status"], "disabled");
    assert_eq!(openapi_doc["disabled_at"], T2);
    assert_eq!(openapi_doc["container_isolation_required"], true);

    // 7. Registering a new semantic version 1.1.0 coexists cleanly with disabled 1.0.0.
    let mut v11_spec = document_retrieve_manifest_spec();
    v11_spec.version = ToolVersion::parse("1.1.0").expect("valid semver 1.1.0");
    let v11 = registry
        .register_approved(&operator, v11_spec, T2)
        .expect("1.1.0 registers alongside disabled 1.0.0");
    assert_eq!(
        registry
            .list_versions(&ToolId::parse(TOOL_ID_DOCUMENT_RETRIEVE).unwrap())
            .len(),
        2
    );
    assert_eq!(registry.list_dispatchable().len(), 1);
    assert_eq!(registry.list_dispatchable()[0].version(), v11.version());

    // 8. Re-enabling previously approved disabled 1.0.0 succeeds and restores dispatch.
    let reenabled = registry
        .enable(&operator, &key, disabled.revision(), T2)
        .expect("re-enabling approved manifest succeeds");
    assert_eq!(reenabled.status(), ToolManifestStatus::Enabled);
    assert!(reenabled.disabled_at().is_none());
    assert!(suite.execute(&registry, &req).is_ok());
}

#[test]
fn registry_rejects_invalid_semver_write_scopes_open_schemas_and_weak_isolation() {
    let operator = human_operator();
    let mut registry = ToolManifestRegistry::new();

    // Non-semver version rejected.
    let mut bad_ver = document_retrieve_manifest_spec();
    bad_ver.version = ToolVersion::parse("latest").expect("ToolVersion allows token");
    assert!(matches!(
        registry.register_approved(&operator, bad_ver, T0),
        Err(ManifestRegistryError::InvalidSemanticVersion { .. })
    ));

    // Forbidden trade/write scope rejected fail-closed.
    let mut write_scope = portfolio_inspect_manifest_spec();
    write_scope
        .required_scopes
        .insert(ServiceScope::parse("trade.execute").expect("valid scope syntax"));
    assert!(matches!(
        registry.register_approved(&operator, write_scope, T0),
        Err(ManifestRegistryError::ForbiddenWriteScope { .. })
    ));

    // Missing container isolation rejected.
    let mut no_isolation = document_retrieve_manifest_spec();
    no_isolation.container_isolation_required = false;
    assert!(matches!(
        registry.register_approved(&operator, no_isolation, T0),
        Err(ManifestRegistryError::ContainerIsolationRequired { .. })
    ));

    // Writable root filesystem rejected.
    let mut writable_fs = document_retrieve_manifest_spec();
    writable_fs.resource_limits.read_only_root_fs = false;
    assert!(matches!(
        registry.register_approved(&operator, writable_fs, T0),
        Err(ManifestRegistryError::InvalidResourceLimits { .. })
    ));

    // Open JSON schema (`additionalProperties: true`) rejected per D009.
    let mut open_schema = document_retrieve_manifest_spec();
    open_schema.input_schema = json!({
        "type": "object",
        "additionalProperties": true
    });
    assert!(matches!(
        registry.register_approved(&operator, open_schema, T0),
        Err(ManifestRegistryError::InvalidSchema {
            schema_kind: "input_schema",
            ..
        })
    ));

    // Destination check allows local_anvil, denies external and paid APIs in v1.
    let approved = registry
        .register_approved(&operator, document_retrieve_manifest_spec(), T0)
        .expect("valid manifest registers");
    assert!(approved.allows_destination(&ProcessingDestination::local_default()));
    assert!(!approved.allows_destination(
        &ProcessingDestination::external("external_cloud").expect("valid external destination")
    ));
    assert!(!approved.allows_destination(
        &ProcessingDestination::paid_api("vendor", "vendor_prod").expect("valid paid destination")
    ));
}

// ---------------------------------------------------------------------------
// 2. Initial read-only tool: document_retrieve
// ---------------------------------------------------------------------------

#[test]
fn document_retrieve_validates_schemas_enforces_strictest_visibility_and_withholds_revoked() {
    let (registry, suite, docs, _) = setup_approved_suite();
    let initial_count = docs.record_count();

    // Query matching a Room doc, a PrivateOwner doc, and a revoked doc:
    // - revoked doc must be excluded
    // - envelope visibility must be PrivateOwner (strictest across returned docs)
    // - observation_time must be the earliest returned document timestamp
    let req = invocation(
        "tc_doc_query_1",
        "ev_doc_query_1",
        TOOL_ID_DOCUMENT_RETRIEVE,
        INITIAL_READONLY_TOOL_VERSION,
        ExecutionMode::Synthetic,
        json!({ "query": "AAPL", "max_results": 5 }),
    );
    let env = suite
        .execute(&registry, &req)
        .expect("document_retrieve query succeeds");

    assert_eq!(env.call_id.as_str(), "tc_doc_query_1");
    assert_eq!(env.tool_id.as_str(), TOOL_ID_DOCUMENT_RETRIEVE);
    assert_eq!(env.tool_version.as_str(), INITIAL_READONLY_TOOL_VERSION);
    assert_eq!(env.effect_class, ToolEffectClass::ReadOnly);
    assert_eq!(env.execution_mode, ExecutionMode::Synthetic);
    assert_eq!(env.cache_status, CacheStatus::CacheHit);
    assert_eq!(env.visibility, EvidenceVisibility::PrivateOwner);
    assert_eq!(env.observation_time, "2026-12-25T20:00:00Z");
    assert_eq!(env.retrieved_at, T1);
    assert!(env.calculation_lineage.is_none());
    assert_eq!(env.source_refs.len(), 2);

    let returned_docs = env.output["documents"].as_array().expect("documents array");
    assert_eq!(returned_docs.len(), 2);
    assert!(
        returned_docs
            .iter()
            .all(|d| d["document_id"] != "doc_revoked_note"),
        "revoked documents must never appear in results"
    );

    // Direct lookup of a revoked document returns 0 docs with a safe warning and never leaks excerpt.
    let revoked_req = invocation(
        "tc_doc_revoked",
        "ev_doc_revoked",
        TOOL_ID_DOCUMENT_RETRIEVE,
        INITIAL_READONLY_TOOL_VERSION,
        ExecutionMode::Synthetic,
        json!({ "document_id": "doc_revoked_note" }),
    );
    let revoked_env = suite
        .execute(&registry, &revoked_req)
        .expect("revoked lookup returns empty sanitized envelope");
    assert_eq!(revoked_env.output["total_matched"], 0);
    assert!(
        revoked_env.output["documents"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(revoked_env.warnings.iter().any(|w| w.contains("revoked")));

    // Invalid inputs fail closed against manifest input schema:
    // neither document_id nor query provided.
    let bad_empty = invocation(
        "tc_doc_bad_1",
        "ev_doc_bad_1",
        TOOL_ID_DOCUMENT_RETRIEVE,
        INITIAL_READONLY_TOOL_VERSION,
        ExecutionMode::Synthetic,
        json!({ "max_results": 3 }),
    );
    assert!(matches!(
        suite.execute(&registry, &bad_empty),
        Err(ToolExecutionError::InputSchemaViolation { .. })
    ));

    // Unknown property rejected by additionalProperties: false.
    let bad_extra = invocation(
        "tc_doc_bad_2",
        "ev_doc_bad_2",
        TOOL_ID_DOCUMENT_RETRIEVE,
        INITIAL_READONLY_TOOL_VERSION,
        ExecutionMode::Synthetic,
        json!({ "document_id": "doc_filing_aapl_q4", "write_back": true }),
    );
    assert!(matches!(
        suite.execute(&registry, &bad_extra),
        Err(ToolExecutionError::InputSchemaViolation { .. })
    ));

    // Zero writes performed on the injected read-only store.
    assert_eq!(docs.record_count(), initial_count);
}

// ---------------------------------------------------------------------------
// 3. Initial read-only tool: portfolio_inspect via injected provider seam
// ---------------------------------------------------------------------------

#[test]
fn portfolio_inspect_uses_injected_readonly_provider_and_returns_complete_envelope() {
    let (registry, suite, _, portfolio) = setup_approved_suite();
    let initial_snapshots = portfolio.snapshot_count();

    // Manifest declares read-only scope `portfolio.read`, local_portfolio dependency and approval_required.
    let manifest = registry
        .inspect_for_receipt(
            &ToolId::parse(TOOL_ID_PORTFOLIO_INSPECT).unwrap(),
            &ToolVersion::parse(INITIAL_READONLY_TOOL_VERSION).unwrap(),
        )
        .expect("portfolio_inspect manifest present");
    assert_eq!(manifest.effect_class(), ToolEffectClass::ReadOnly);
    assert!(manifest.approval_required());
    assert!(
        manifest
            .required_scopes()
            .contains(&ServiceScope::parse("portfolio.read").unwrap())
    );
    assert!(manifest.service_dependencies().contains("local_portfolio"));

    // Filtered inspection preserves authoritative full-book total_value_cents.
    let req = invocation(
        "tc_port_1",
        "ev_port_1",
        TOOL_ID_PORTFOLIO_INSPECT,
        INITIAL_READONLY_TOOL_VERSION,
        ExecutionMode::Live,
        json!({
            "portfolio_id": "book_demo_main",
            "symbols": ["AAPL", "VTI"],
            "include_cash": false
        }),
    );
    let env = suite
        .execute(&registry, &req)
        .expect("portfolio_inspect succeeds");

    assert_eq!(env.call_id.as_str(), "tc_port_1");
    assert_eq!(env.tool_id.as_str(), TOOL_ID_PORTFOLIO_INSPECT);
    assert_eq!(env.tool_version.as_str(), INITIAL_READONLY_TOOL_VERSION);
    assert_eq!(env.execution_mode, ExecutionMode::Live);
    assert_eq!(env.cache_status, CacheStatus::CacheHit);
    assert_eq!(env.visibility, EvidenceVisibility::PrivateOwner);
    assert_eq!(env.observation_time, "2026-12-25T22:00:00Z");
    assert_eq!(env.retrieved_at, T1);
    assert_eq!(env.source_refs.len(), 1);
    assert_eq!(
        env.source_refs[0].locator,
        "synthetic://portfolio/book_demo_main"
    );
    assert_eq!(env.confidence.as_ref().and_then(|c| c.score), Some(1.0));

    assert_eq!(env.output["portfolio_id"], "book_demo_main");
    assert_eq!(env.output["currency"], "USD");
    assert_eq!(env.output["total_value_cents"], 12_189_005);
    assert_eq!(env.output["total_value_display"], "$121,890.05");
    assert_eq!(env.output["filtered"], true);
    assert_eq!(env.output["holding_count"], 2);

    let holdings = env.output["holdings"].as_array().unwrap();
    let aapl = holdings.iter().find(|h| h["symbol"] == "AAPL").unwrap();
    let vti = holdings.iter().find(|h| h["symbol"] == "VTI").unwrap();
    assert_eq!(aapl["cap_eligible"], true);
    assert_eq!(aapl["weight_tenths_pct"], 221);
    assert_eq!(vti["cap_eligible"], false);
    assert_eq!(vti["weight_tenths_pct"], 424);

    // OpenAPI EvidenceEnvelopeMetadata projection carries every required field.
    let meta = env.to_metadata();
    assert_eq!(meta.tool_call_id.as_str(), "tc_port_1");
    assert_eq!(meta.tool_id, TOOL_ID_PORTFOLIO_INSPECT);
    assert_eq!(meta.tool_version, INITIAL_READONLY_TOOL_VERSION);
    assert_eq!(meta.execution_mode, ExecutionMode::Live);
    assert_eq!(meta.cache_status, CacheStatus::CacheHit);
    assert_eq!(meta.visibility, EvidenceVisibility::PrivateOwner);
    assert!(!meta.revoked);

    // Duplicate symbols violate uniqueItems: true in input schema.
    let dup_symbols = invocation(
        "tc_port_bad",
        "ev_port_bad",
        TOOL_ID_PORTFOLIO_INSPECT,
        INITIAL_READONLY_TOOL_VERSION,
        ExecutionMode::Synthetic,
        json!({
            "portfolio_id": "book_demo_main",
            "symbols": ["AAPL", "AAPL"]
        }),
    );
    assert!(matches!(
        suite.execute(&registry, &dup_symbols),
        Err(ToolExecutionError::InputSchemaViolation { .. })
    ));

    // Zero writes performed on the injected read-only portfolio provider.
    assert_eq!(portfolio.snapshot_count(), initial_snapshots);
}

// ---------------------------------------------------------------------------
// 4. Initial read-only tool: deterministic_calculate with full lineage
// ---------------------------------------------------------------------------

#[test]
fn deterministic_calculate_wraps_terminalq_finance_with_complete_lineage_and_input_refs() {
    let (registry, suite, _, _) = setup_approved_suite();
    let holdings_json =
        serde_json::to_value(demo_holdings()).expect("demo holdings serialize cleanly");

    // 4a. Cap policy check (Balanced 15% cap): AAPL breaches (22.1%), VTI (42.4%) is excluded.
    let cap_req = invocation(
        "tc_calc_cap_1",
        "ev_calc_cap_1",
        TOOL_ID_DETERMINISTIC_CALCULATE,
        INITIAL_READONLY_TOOL_VERSION,
        ExecutionMode::Synthetic,
        json!({
            "operation": "cap_policy_check",
            "input_evidence_ids": ["ev_port_1", "ev_mandate_1"],
            "as_of": "2026-12-25T22:00:00Z",
            "currency": "USD",
            "holdings": holdings_json,
            "risk_band": "balanced"
        }),
    );
    let cap_env = suite
        .execute(&registry, &cap_req)
        .expect("cap_policy_check succeeds");

    assert_eq!(cap_env.effect_class, ToolEffectClass::DerivedCalculation);
    assert_eq!(cap_env.execution_mode, ExecutionMode::Synthetic);
    assert_eq!(cap_env.cache_status, CacheStatus::NotApplicable);
    assert_eq!(cap_env.observation_time, "2026-12-25T22:00:00Z");
    assert_eq!(cap_env.retrieved_at, T1);
    assert_eq!(cap_env.visibility, EvidenceVisibility::PrivateOwner);

    // Lineage identifies EVERY input evidence ref and the exact calculation version.
    let lineage = cap_env
        .calculation_lineage
        .as_ref()
        .expect("derived calculation must include CalculationLineage");
    assert_eq!(
        lineage.calculation_name,
        "terminalq_finance.cap_policy_check"
    );
    assert_eq!(
        lineage.calculation_version.as_str(),
        INITIAL_READONLY_TOOL_VERSION
    );
    let lineage_ids: Vec<&str> = lineage
        .input_evidence_ids
        .iter()
        .map(EvidenceId::as_str)
        .collect();
    assert_eq!(lineage_ids, vec!["ev_port_1", "ev_mandate_1"]);
    assert_eq!(lineage.computed_at, T1);
    assert_eq!(lineage.inputs_digest.as_str().len(), 64);

    // Envelope source_refs also reference every input evidence ID plus the calculation engine.
    let ref_locators: Vec<&str> = cap_env
        .source_refs
        .iter()
        .map(|r| r.locator.as_str())
        .collect();
    assert!(ref_locators.contains(&"evidence://ev_port_1"));
    assert!(ref_locators.contains(&"evidence://ev_mandate_1"));
    assert!(ref_locators.contains(&"calc://terminalq-finance/cap_policy_check@1.0.0"));

    // Exact terminalq-finance math parity.
    assert_eq!(cap_env.output["calculation_version"], "1.0.0");
    assert_eq!(cap_env.output["result"]["primary_breach"]["symbol"], "AAPL");
    assert_eq!(
        cap_env.output["result"]["primary_breach"]["approx_trim_dollars"],
        8650
    );
    assert_eq!(
        cap_env.output["result"]["breaching_symbols"],
        json!(["AAPL"])
    );

    // OpenAPI lineage projection matches contract.
    let lineage_json = lineage.to_openapi_json();
    assert_eq!(lineage_json["calculation_version"], "1.0.0");
    assert_eq!(
        lineage_json["input_evidence_ids"],
        json!(["ev_port_1", "ev_mandate_1"])
    );

    // 4b. Portfolio drift against 84/15/1 target mix.
    let drift_req = invocation(
        "tc_calc_drift_1",
        "ev_calc_drift_1",
        TOOL_ID_DETERMINISTIC_CALCULATE,
        INITIAL_READONLY_TOOL_VERSION,
        ExecutionMode::Live,
        json!({
            "operation": "portfolio_drift",
            "input_evidence_ids": ["ev_port_1"],
            "as_of": "2026-12-25T22:00:00Z",
            "currency": "USD",
            "holdings": holdings_json,
            "target_mix": { "equity_pct": 84, "fixed_income_pct": 15, "cash_pct": 1 }
        }),
    );
    let drift_env = suite
        .execute(&registry, &drift_req)
        .expect("portfolio_drift succeeds");
    assert_eq!(drift_env.execution_mode, ExecutionMode::Live);
    assert_eq!(drift_env.output["result"]["equity_drift_tenths_pct"], 92);
    assert_eq!(drift_env.output["result"]["approx_transfer_dollars"], 11200);

    // 4c. Megacap cluster (AAPL + MSFT + NVDA = 45.0% in demo book).
    let cluster_req = invocation(
        "tc_calc_cluster_1",
        "ev_calc_cluster_1",
        TOOL_ID_DETERMINISTIC_CALCULATE,
        INITIAL_READONLY_TOOL_VERSION,
        ExecutionMode::Synthetic,
        json!({
            "operation": "megacap_cluster",
            "input_evidence_ids": ["ev_port_1"],
            "as_of": "2026-12-25T22:00:00Z",
            "currency": "USD",
            "holdings": holdings_json
        }),
    );
    let cluster_env = suite
        .execute(&registry, &cluster_req)
        .expect("megacap_cluster succeeds");
    assert_eq!(cluster_env.output["result"]["total_weight_tenths_pct"], 450);

    // 4c-bis. Portfolio valuation operation produces exact server-valued book.
    let val_req = invocation(
        "tc_calc_val_1",
        "ev_calc_val_1",
        TOOL_ID_DETERMINISTIC_CALCULATE,
        INITIAL_READONLY_TOOL_VERSION,
        ExecutionMode::Synthetic,
        json!({
            "operation": "portfolio_valuation",
            "input_evidence_ids": ["ev_port_1"],
            "as_of": "2026-12-25T22:00:00Z",
            "currency": "USD",
            "holdings": holdings_json
        }),
    );
    let val_env = suite
        .execute(&registry, &val_req)
        .expect("portfolio_valuation succeeds");
    assert_eq!(val_env.output["result"]["total_value_cents"], 12_189_005);
    assert_eq!(
        deterministic_calculate_manifest_spec().effect_class,
        ToolEffectClass::DerivedCalculation
    );

    // 4d. Move approximation ($50-rounded).
    let move_req = invocation(
        "tc_calc_move_1",
        "ev_calc_move_1",
        TOOL_ID_DETERMINISTIC_CALCULATE,
        INITIAL_READONLY_TOOL_VERSION,
        ExecutionMode::Synthetic,
        json!({
            "operation": "move_approximation",
            "input_evidence_ids": ["ev_port_1"],
            "as_of": "2026-12-25T22:00:00Z",
            "pts_tenths": 71,
            "total_value_cents": 12_189_005
        }),
    );
    let move_env = suite
        .execute(&registry, &move_req)
        .expect("move_approximation succeeds");
    assert_eq!(move_env.output["result"]["approx_move_dollars"], 8650);
    assert_eq!(
        move_env.output["result"]["approx_move_display"],
        "≈\u{00A0}$8,650"
    );

    // 4e. Missing/empty input_evidence_ids or invalid target_mix fail closed.
    let no_refs = invocation(
        "tc_calc_bad_1",
        "ev_calc_bad_1",
        TOOL_ID_DETERMINISTIC_CALCULATE,
        INITIAL_READONLY_TOOL_VERSION,
        ExecutionMode::Synthetic,
        json!({
            "operation": "move_approximation",
            "input_evidence_ids": [],
            "as_of": "2026-12-25T22:00:00Z",
            "pts_tenths": 71,
            "total_value_cents": 12_189_005
        }),
    );
    assert!(matches!(
        suite.execute(&registry, &no_refs),
        Err(ToolExecutionError::InputSchemaViolation { .. })
    ));

    let bad_mix = invocation(
        "tc_calc_bad_2",
        "ev_calc_bad_2",
        TOOL_ID_DETERMINISTIC_CALCULATE,
        INITIAL_READONLY_TOOL_VERSION,
        ExecutionMode::Synthetic,
        json!({
            "operation": "portfolio_drift",
            "input_evidence_ids": ["ev_port_1"],
            "as_of": "2026-12-25T22:00:00Z",
            "currency": "USD",
            "holdings": [serde_json::to_value(HoldingInput::cash(10_000)).unwrap()],
            "target_mix": { "equity_pct": 80, "fixed_income_pct": 15, "cash_pct": 10 }
        }),
    );
    assert!(matches!(
        suite.execute(&registry, &bad_mix),
        Err(ToolExecutionError::CalculationFailed { .. })
    ));
}

// ---------------------------------------------------------------------------
// 5. Fail-closed output schema, byte ceiling and EvidenceEnvelope integrity
// ---------------------------------------------------------------------------

struct FaultyOutputTool {
    output: Value,
    warning: Option<String>,
}

impl ToolHandler for FaultyOutputTool {
    fn execute(
        &self,
        manifest: &ToolManifest,
        request: &ToolInvocationRequest,
    ) -> Result<EvidenceEnvelope, ToolExecutionError> {
        Ok(EvidenceEnvelope {
            call_id: request.call_id.clone(),
            evidence_id: request.evidence_id.clone(),
            run_id: request.run_id.clone(),
            tool_id: manifest.tool_id().clone(),
            tool_version: manifest.version().clone(),
            effect_class: manifest.effect_class(),
            source_refs: vec![
                SourceReference::new(
                    "synthetic://probe/test",
                    "Probe source",
                    EvidenceSourceKind::Document,
                    None,
                )
                .unwrap(),
            ],
            observation_time: T0.to_owned(),
            retrieved_at: request.retrieved_at.clone(),
            execution_mode: request.execution_mode,
            cache_status: CacheStatus::NotApplicable,
            warnings: self.warning.clone().into_iter().collect(),
            visibility: EvidenceVisibility::PrivateOwner,
            confidence: None,
            revoked: false,
            redacted_reason: None,
            calculation_lineage: None,
            output: self.output.clone(),
        })
    }
}

fn custom_probe_manifest(
    tool_id: &str,
    version: &str,
    effect_class: ToolEffectClass,
    max_output_bytes: usize,
) -> ToolManifestSpec {
    let mut allowed = BTreeSet::new();
    allowed.insert("synthetic".to_owned());
    ToolManifestSpec {
        tool_id: ToolId::parse(tool_id).unwrap(),
        version: ToolVersion::parse(version).unwrap(),
        display_name: "Probe Tool".to_owned(),
        description: "Test probe verifying fail-closed output and envelope checks.".to_owned(),
        effect_class,
        required_scopes: BTreeSet::new(),
        service_dependencies: BTreeSet::new(),
        allowed_destinations: allowed,
        approval_required: false,
        input_schema: json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["ping"],
            "properties": {
                "ping": { "type": "string", "minLength": 1 }
            }
        }),
        output_schema: json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["pong"],
            "properties": {
                "pong": { "type": "string", "minLength": 1 }
            }
        }),
        input_schema_summary: "Closed ping object.".to_owned(),
        output_schema_summary: "Closed pong object.".to_owned(),
        resource_limits: ToolResourceLimits {
            max_cpu_millis: 500,
            max_memory_mib: 64,
            max_pids: 4,
            timeout_ms: 1_000,
            max_output_bytes,
            network_egress: NetworkEgressPolicy::None,
            read_only_root_fs: true,
        },
        container_isolation_required: true,
    }
}

#[test]
fn dispatcher_fails_closed_on_output_schema_violation_oversize_and_missing_lineage() {
    let operator = human_operator();
    let mut registry = ToolManifestRegistry::new();
    let mut suite = ReadOnlyToolSuite::default();

    // 5a. Output violating output_schema fails closed.
    let key_schema = ToolManifestKey::parse("probe_bad_output", "1.0.0").unwrap();
    registry
        .register_approved(
            &operator,
            custom_probe_manifest("probe_bad_output", "1.0.0", ToolEffectClass::ReadOnly, 1024),
            T0,
        )
        .unwrap();
    suite.register_handler(
        key_schema,
        Arc::new(FaultyOutputTool {
            output: json!({ "pong": "ok", "unexpected": 123 }),
            warning: None,
        }),
    );
    let err = suite
        .execute(
            &registry,
            &invocation(
                "tc_probe_1",
                "ev_probe_1",
                "probe_bad_output",
                "1.0.0",
                ExecutionMode::Synthetic,
                json!({ "ping": "hi" }),
            ),
        )
        .expect_err("output violating manifest output_schema must fail closed");
    assert!(matches!(
        err,
        ToolExecutionError::OutputSchemaViolation { .. }
    ));

    // 5b. Output exceeding resource_limits.max_output_bytes fails closed.
    let key_size = ToolManifestKey::parse("probe_oversize", "1.0.0").unwrap();
    registry
        .register_approved(
            &operator,
            custom_probe_manifest("probe_oversize", "1.0.0", ToolEffectClass::ReadOnly, 256),
            T0,
        )
        .unwrap();
    suite.register_handler(
        key_size,
        Arc::new(FaultyOutputTool {
            output: json!({ "pong": "x".repeat(400) }),
            warning: None,
        }),
    );
    let size_err = suite
        .execute(
            &registry,
            &invocation(
                "tc_probe_2",
                "ev_probe_2",
                "probe_oversize",
                "1.0.0",
                ExecutionMode::Synthetic,
                json!({ "ping": "hi" }),
            ),
        )
        .expect_err("oversized tool output must fail closed");
    assert!(matches!(
        size_err,
        ToolExecutionError::OutputLimitExceeded { max_bytes: 256, .. }
    ));

    // 5c. DerivedCalculation omitting calculation_lineage fails closed.
    let key_lineage = ToolManifestKey::parse("probe_no_lineage", "1.0.0").unwrap();
    registry
        .register_approved(
            &operator,
            custom_probe_manifest(
                "probe_no_lineage",
                "1.0.0",
                ToolEffectClass::DerivedCalculation,
                1024,
            ),
            T0,
        )
        .unwrap();
    suite.register_handler(
        key_lineage,
        Arc::new(FaultyOutputTool {
            output: json!({ "pong": "derived" }),
            warning: None,
        }),
    );
    let lineage_err = suite
        .execute(
            &registry,
            &invocation(
                "tc_probe_3",
                "ev_probe_3",
                "probe_no_lineage",
                "1.0.0",
                ExecutionMode::Synthetic,
                json!({ "ping": "hi" }),
            ),
        )
        .expect_err("derived calculation without calculation_lineage must fail closed");
    match lineage_err {
        ToolExecutionError::EnvelopeInvalid { reason, .. } => {
            assert!(
                reason.contains("calculation_lineage"),
                "expected missing calculation_lineage error, got: {reason}"
            );
        }
        other => panic!("expected EnvelopeInvalid for missing lineage, got: {other:?}"),
    }

    // 5d. Sensitive marker in warning fails closed.
    let key_secret = ToolManifestKey::parse("probe_secret_warn", "1.0.0").unwrap();
    registry
        .register_approved(
            &operator,
            custom_probe_manifest(
                "probe_secret_warn",
                "1.0.0",
                ToolEffectClass::ReadOnly,
                1024,
            ),
            T0,
        )
        .unwrap();
    suite.register_handler(
        key_secret,
        Arc::new(FaultyOutputTool {
            output: json!({ "pong": "ok" }),
            warning: Some("upstream bearer token rejected".to_owned()),
        }),
    );
    let secret_err = suite
        .execute(
            &registry,
            &invocation(
                "tc_probe_4",
                "ev_probe_4",
                "probe_secret_warn",
                "1.0.0",
                ExecutionMode::Synthetic,
                json!({ "ping": "hi" }),
            ),
        )
        .expect_err("sensitive warning text must fail closed");
    match secret_err {
        ToolExecutionError::EnvelopeInvalid { reason, .. } => {
            assert!(
                reason.contains("credential or secret marker"),
                "expected sensitive warning error, got: {reason}"
            );
        }
        other => panic!("expected EnvelopeInvalid for sensitive warning, got: {other:?}"),
    }
}

#[test]
fn evidence_envelope_enforces_causality_confidence_bounds_safe_locators_and_redaction() {
    // Out-of-bounds or NaN confidence rejected.
    assert!(matches!(
        ConfidenceInfo::new(Some("high".to_owned()), Some(1.5)),
        Err(EvidenceValidationError::InvalidConfidenceScore { .. })
    ));
    assert!(matches!(
        ConfidenceInfo::new(Some("nan".to_owned()), Some(f64::NAN)),
        Err(EvidenceValidationError::InvalidConfidenceScore { .. })
    ));

    // Personal paths and URL userinfo rejected in source locators.
    assert!(matches!(
        SourceReference::new(
            "/Users/alice/private.pdf",
            "Local file",
            EvidenceSourceKind::Document,
            None,
        ),
        Err(EvidenceValidationError::UnsafeOrInvalidText { .. })
    ));
    assert!(matches!(
        SourceReference::new(
            "https://user:pass@example.test/doc",
            "Remote doc",
            EvidenceSourceKind::Document,
            None,
        ),
        Err(EvidenceValidationError::UnsafeOrInvalidText { .. })
    ));

    // Observation timestamp after retrieval timestamp rejected.
    let (registry, suite, _, _) = setup_approved_suite();
    let mut env = suite
        .execute(
            &registry,
            &invocation(
                "tc_redact_1",
                "ev_redact_1",
                TOOL_ID_DOCUMENT_RETRIEVE,
                INITIAL_READONLY_TOOL_VERSION,
                ExecutionMode::Synthetic,
                json!({ "document_id": "doc_filing_aapl_q4" }),
            ),
        )
        .expect("document_retrieve succeeds");

    let mut future_env = env.clone();
    future_env.observation_time = "2026-12-26T00:09:00Z".to_owned();
    assert!(matches!(
        future_env.validate(),
        Err(EvidenceValidationError::ObservationAfterRetrieval { .. })
    ));

    // Post-revocation redaction preserves audit provenance while scrubbing payload.
    env.redact_after_revocation("source document revoked by owner")
        .expect("redaction succeeds");
    assert!(env.revoked);
    assert_eq!(env.visibility, EvidenceVisibility::RedactedAfterRevocation);
    assert_eq!(env.output, json!({ "redacted": true }));
    assert_eq!(env.call_id.as_str(), "tc_redact_1");
    assert_eq!(env.tool_version.as_str(), INITIAL_READONLY_TOOL_VERSION);
    assert!(env.to_metadata().revoked);

    // Failed redaction leaves envelope completely unchanged (F9).
    let mut invalid_env = suite
        .execute(
            &registry,
            &invocation(
                "tc_redact_2",
                "ev_redact_2",
                TOOL_ID_DOCUMENT_RETRIEVE,
                INITIAL_READONLY_TOOL_VERSION,
                ExecutionMode::Synthetic,
                json!({ "document_id": "doc_filing_aapl_q4" }),
            ),
        )
        .expect("document_retrieve succeeds");
    let snapshot_before = invalid_env.clone();
    invalid_env
        .redact_after_revocation("   ")
        .expect_err("blank redaction reason must fail");
    assert_eq!(invalid_env, snapshot_before);
}

// ---------------------------------------------------------------------------
// 6. Round 1 hardening regressions (F1-F8, F14)
// ---------------------------------------------------------------------------

#[test]
fn multi_document_causality_rejects_mixed_past_and_future_documents() {
    let operator = human_operator();
    let mut registry = ToolManifestRegistry::new();
    register_initial_readonly_manifests(&mut registry, &operator, T0).unwrap();

    let past_excerpt = "Past AAPL note observed before retrieval.";
    let future_excerpt = "Future AAPL note observed after retrieval.";
    let mixed_docs = Arc::new(InMemoryDocumentProvider::new(
        [
            DocumentRecord {
                document_id: "doc_past".to_owned(),
                title: "AAPL Past Note".to_owned(),
                source_name: "Synthetic index".to_owned(),
                source_kind: EvidenceSourceKind::Document,
                locator: "synthetic://documents/doc_past".to_owned(),
                excerpt: past_excerpt.to_owned(),
                content_digest: DocumentRecord::digest_excerpt(past_excerpt),
                observation_time: "2026-12-25T20:00:00Z".to_owned(),
                visibility: EvidenceVisibility::Room,
                revoked: false,
            },
            DocumentRecord {
                document_id: "doc_future".to_owned(),
                title: "AAPL Future Note".to_owned(),
                source_name: "Synthetic index".to_owned(),
                source_kind: EvidenceSourceKind::Document,
                locator: "synthetic://documents/doc_future".to_owned(),
                excerpt: future_excerpt.to_owned(),
                content_digest: DocumentRecord::digest_excerpt(future_excerpt),
                observation_time: "2026-12-26T00:09:00Z".to_owned(),
                visibility: EvidenceVisibility::Room,
                revoked: false,
            },
        ],
        CacheStatus::LiveFetch,
        EvidenceVisibility::PrivateOwner,
    ));
    let suite = ReadOnlyToolSuite::with_initial_tools(mixed_docs, sample_portfolio());

    let req = invocation(
        "tc_mixed_future",
        "ev_mixed_future",
        TOOL_ID_DOCUMENT_RETRIEVE,
        INITIAL_READONLY_TOOL_VERSION,
        ExecutionMode::Synthetic,
        json!({ "query": "AAPL", "max_results": 5 }),
    );
    let err = suite
        .execute(&registry, &req)
        .expect_err("any future-dated document must fail causality check");
    assert!(matches!(
        err,
        ToolExecutionError::ProviderFailed {
            error: ToolProviderError::InvalidData { .. },
            ..
        }
    ));
}

#[test]
fn megacap_cluster_bounds_formula_summary_and_long_call_ids_never_collide() {
    let (registry, suite, _, _) = setup_approved_suite();
    let holdings_json = serde_json::to_value(demo_holdings()).unwrap();

    // 30 distinct 16-char symbols (F2): schema-valid and must stay <= MAX_FORMULA_SUMMARY_LEN.
    let many_symbols: Vec<String> = (1..=30).map(|i| format!("SYM{:013}", i)).collect();
    let req = invocation(
        "tc_many_syms_1",
        "ev_many_syms_1",
        TOOL_ID_DETERMINISTIC_CALCULATE,
        INITIAL_READONLY_TOOL_VERSION,
        ExecutionMode::Synthetic,
        json!({
            "operation": "megacap_cluster",
            "input_evidence_ids": ["ev_port_1"],
            "as_of": "2026-12-25T22:00:00Z",
            "currency": "USD",
            "holdings": holdings_json,
            "cluster_symbols": many_symbols
        }),
    );
    let env = suite
        .execute(&registry, &req)
        .expect("30-symbol megacap_cluster must succeed within formula_summary cap");
    let lineage = env.calculation_lineage.as_ref().unwrap();
    assert!(lineage.formula_summary.chars().count() <= MAX_FORMULA_SUMMARY_LEN);
    assert!(lineage.formula_summary.contains("(30 total)"));

    // Two distinct 126-byte ToolCallIds with identical inputs must produce distinct CalculationIds (F14).
    let long_id_a = format!("tc_{}a", "x".repeat(122));
    let long_id_b = format!("tc_{}b", "x".repeat(122));
    assert_eq!(long_id_a.len(), 126);
    assert_eq!(long_id_b.len(), 126);

    let input = json!({
        "operation": "move_approximation",
        "input_evidence_ids": ["ev_port_1"],
        "as_of": "2026-12-25T22:00:00Z",
        "pts_tenths": 71,
        "total_value_cents": 12_189_005
    });
    let env_a = suite
        .execute(
            &registry,
            &invocation(
                &long_id_a,
                "ev_long_a",
                TOOL_ID_DETERMINISTIC_CALCULATE,
                INITIAL_READONLY_TOOL_VERSION,
                ExecutionMode::Synthetic,
                input.clone(),
            ),
        )
        .expect("long call id A succeeds");
    let env_b = suite
        .execute(
            &registry,
            &invocation(
                &long_id_b,
                "ev_long_b",
                TOOL_ID_DETERMINISTIC_CALCULATE,
                INITIAL_READONLY_TOOL_VERSION,
                ExecutionMode::Synthetic,
                input,
            ),
        )
        .expect("long call id B succeeds");
    assert_ne!(
        env_a.calculation_lineage.as_ref().unwrap().calculation_id,
        env_b.calculation_lineage.as_ref().unwrap().calculation_id
    );

    // Out-of-i64-range integer fails schema validation at exact field path (F7).
    let overflow_val: u64 = (i64::MAX as u64) + 1;
    let overflow_req = invocation(
        "tc_overflow_i64",
        "ev_overflow_i64",
        TOOL_ID_DETERMINISTIC_CALCULATE,
        INITIAL_READONLY_TOOL_VERSION,
        ExecutionMode::Synthetic,
        json!({
            "operation": "move_approximation",
            "input_evidence_ids": ["ev_port_1"],
            "as_of": "2026-12-25T22:00:00Z",
            "pts_tenths": overflow_val,
            "total_value_cents": 12_189_005
        }),
    );
    match suite.execute(&registry, &overflow_req) {
        Err(ToolExecutionError::InputSchemaViolation { error, .. }) => {
            assert_eq!(error.path, "$.pts_tenths");
        }
        other => panic!("expected localized InputSchemaViolation at $.pts_tenths, got: {other:?}"),
    }
}

#[test]
fn sanitization_state_machine_openapi_ids_and_schema_keyword_allowlist_fail_closed() {
    let operator = human_operator();
    let bot = bot_principal();
    let mut registry = ToolManifestRegistry::new();

    // F3: Second URL with embedded userinfo rejected in source locators & manifest text.
    assert!(matches!(
        SourceReference::new(
            "https://example.test/ok https://alice:pw@evil.test/secret",
            "Multi-URL ref",
            EvidenceSourceKind::Document,
            None,
        ),
        Err(EvidenceValidationError::UnsafeOrInvalidText { .. })
    ));

    // F6: OpenAPI Identifier grammar enforced on ToolCallId, EvidenceId, CalculationId.
    for bad in ["abc", "tc_", "a_.", "_abc", "TC_1", "a-b_1"] {
        assert!(
            ToolCallId::parse(bad).is_err(),
            "ToolCallId should reject {bad}"
        );
        assert!(
            EvidenceId::parse(bad).is_err(),
            "EvidenceId should reject {bad}"
        );
        assert!(
            CalculationId::parse(bad).is_err(),
            "CalculationId should reject {bad}"
        );
    }
    assert!(ToolCallId::parse("tc_001").is_ok());
    assert!(EvidenceId::parse("ev_doc.1-a").is_ok());
    assert!(CalculationId::parse("calc_01").is_ok());

    // F8: Unsupported JSON Schema keywords (`pattern`, `$ref`) fail closed at registration.
    let mut unsupported_kw = document_retrieve_manifest_spec();
    unsupported_kw.input_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "document_id": { "type": "string", "pattern": "^doc_" }
        }
    });
    assert!(matches!(
        registry.register_approved(&operator, unsupported_kw, T0),
        Err(ManifestRegistryError::InvalidSchema {
            schema_kind: "input_schema",
            ..
        })
    ));

    // F5: Disabling a PendingApproval manifest fails closed without bricking approval.
    let key =
        ToolManifestKey::parse(TOOL_ID_DOCUMENT_RETRIEVE, INITIAL_READONLY_TOOL_VERSION).unwrap();
    let staged = registry
        .register_unapproved(&bot, document_retrieve_manifest_spec(), T0)
        .unwrap();
    assert_eq!(
        registry.disable(&operator, &key, staged.revision(), "rejecting staged", T1),
        Err(ManifestRegistryError::InvalidStatusTransition {
            key: key.clone(),
            from: ToolManifestStatus::PendingApproval,
            to: ToolManifestStatus::Disabled,
        })
    );
    // Staged manifest can still be cleanly approved afterward.
    let approved = registry
        .approve(&operator, &key, staged.revision(), T1)
        .expect("staged manifest remains approvable");

    // F4: disable() rejects personal paths, URL userinfo and control chars in disabled_reason.
    assert!(matches!(
        registry.disable(
            &operator,
            &key,
            approved.revision(),
            "see /home/alice/notes.txt",
            T2,
        ),
        Err(ManifestRegistryError::InvalidField {
            field: "disabled_reason",
            ..
        })
    ));
    assert!(matches!(
        registry.disable(
            &operator,
            &key,
            approved.revision(),
            "https://example.test/ok https://u:p@example.test/bad",
            T2,
        ),
        Err(ManifestRegistryError::InvalidField {
            field: "disabled_reason",
            ..
        })
    ));
    assert!(matches!(
        registry.disable(&operator, &key, approved.revision(), "line1\nline2", T2),
        Err(ManifestRegistryError::InvalidField {
            field: "disabled_reason",
            ..
        })
    ));
}
