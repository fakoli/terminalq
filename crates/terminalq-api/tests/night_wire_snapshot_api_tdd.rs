use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use terminalq_api::auth::{AuthState, SessionPrincipal};
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::health::LiveDependencies;
use terminalq_api::server::{initialize_services, router_with_auth, router_with_auth_and_services};
use terminalq_api::submission::NIGHT_WIRE_STARTER_PROMPT;
use terminalq_domain::room::RoomId;
use terminalq_store::startup::SEED_ROOM_ID;
use terminalq_store::tx::AtomicMutationStore;
use tower::ServiceExt;

const SECRET: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SYNTHETIC_HOST: &str = "127.0.0.1:7313";
const SYNTHETIC_ORIGIN: &str = "http://127.0.0.1:7313";
static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

struct SnapshotTestApp {
    app: Router,
    store: AtomicMutationStore,
    cookie: String,
    root: PathBuf,
}

impl Drop for SnapshotTestApp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn owner_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: "prn_owner_human",
        kind: "human",
        display_name: "Demo Owner",
        role: "owner",
        owner_principal_id: None,
    }
}

fn outsider_principal() -> SessionPrincipal {
    SessionPrincipal {
        principal_id: "prn_outsider_human",
        kind: "human",
        display_name: "Outsider",
        role: "member",
        owner_principal_id: None,
    }
}

async fn boot_production_app(label: &str) -> SnapshotTestApp {
    let nonce = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-api-nw-snap-{label}-{}-{nonce}",
        std::process::id()
    ));
    let config = AppConfig::new(&root, Mode::Synthetic);
    std::fs::create_dir_all(&config.synthetic_root).expect("create synthetic root");
    std::fs::create_dir_all(&config.live_root).expect("create live root");
    let services = initialize_services(&config)
        .await
        .expect("initialize services")
        .start_dispatcher();
    let store = services.mutations().clone();
    let auth = AuthState::from_bootstrap_secret(SECRET, Mode::Synthetic);
    let app = router_with_auth_and_services(config, LiveDependencies::default(), auth, services);
    let cookie = bootstrap_cookie(&app).await;
    SnapshotTestApp {
        app,
        store,
        cookie,
        root,
    }
}

async fn boot_app_for_principal(
    label: &str,
    principal: SessionPrincipal,
    mode: Mode,
) -> SnapshotTestApp {
    let nonce = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "terminalq-api-nw-snap-p-{label}-{}-{nonce}",
        std::process::id()
    ));
    let config = AppConfig::new(&root, mode);
    std::fs::create_dir_all(&config.synthetic_root).expect("create synthetic root");
    std::fs::create_dir_all(&config.live_root).expect("create live root");
    let pool =
        terminalq_store::startup::open_local(&config.store_path(), matches!(mode, Mode::Synthetic))
            .await
            .expect("open store");
    let store = AtomicMutationStore::new(pool.clone());
    store.initialize().await.expect("initialize store");
    sqlx::query(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) \
         VALUES ('prn_outsider_human', 'human', 'Outsider', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed outsider");
    sqlx::query(
        "INSERT OR IGNORE INTO principals (id, kind, display_name, created_at) \
         VALUES ('prn_owner_human', 'human', 'Demo Owner', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed owner");
    sqlx::query(
        "INSERT OR IGNORE INTO rooms (id, owner_principal_id, title, created_at) \
         VALUES ('room_other', 'prn_owner_human', 'Other Room', '2026-01-10T09:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed other room");
    let auth = AuthState::from_bootstrap_secret_for_principal(SECRET, mode, principal);
    let app = router_with_auth(config, LiveDependencies::default(), auth);
    let cookie = bootstrap_cookie(&app).await;
    SnapshotTestApp {
        app,
        store,
        cookie,
        root,
    }
}

async fn bootstrap_cookie(app: &Router) -> String {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/session/bootstrap")
                .header(HOST, SYNTHETIC_HOST)
                .header(ORIGIN, SYNTHETIC_ORIGIN)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(format!(r#"{{"secret":"{SECRET}"}}"#)))
                .unwrap(),
        )
        .await
        .expect("bootstrap response");
    assert_eq!(response.status(), StatusCode::OK);
    response
        .headers()
        .get(SET_COOKIE)
        .expect("session cookie")
        .to_str()
        .expect("cookie str")
        .split(';')
        .next()
        .expect("cookie pair")
        .to_string()
}

async fn post_submission(
    app: &Router,
    cookie: &str,
    room: &str,
    body: impl Into<Body>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/v1/rooms/{room}/submissions"))
                .header(HOST, SYNTHETIC_HOST)
                .header(ORIGIN, SYNTHETIC_ORIGIN)
                .header(COOKIE, cookie)
                .header(CONTENT_TYPE, "application/json")
                .body(body.into())
                .unwrap(),
        )
        .await
        .expect("submission response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 256 * 1024)
        .await
        .expect("submission body");
    (
        status,
        headers,
        serde_json::from_slice(&bytes).expect("JSON"),
    )
}

async fn get_snapshot(
    app: &Router,
    cookie: &str,
    room: &str,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/v1/rooms/{room}/snapshot"))
                .header(HOST, SYNTHETIC_HOST)
                .header(COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("snapshot response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 512 * 1024)
        .await
        .expect("snapshot body");
    (
        status,
        headers,
        serde_json::from_slice(&bytes).expect("JSON"),
    )
}

fn assert_problem_headers(headers: &axum::http::HeaderMap) {
    assert_eq!(
        headers.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert!(
        headers
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("application/problem+json"))
    );
}

#[tokio::test]
async fn starter_submissions_and_enriched_snapshot_expose_every_additive_night_wire_field() {
    let test = boot_production_app("enriched-snapshot").await;

    // 1. File starter_id = str_aapl_earnings.
    let (status, headers, res1) = post_submission(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        json!({
            "prompt": "How exposed am I to AAPL into the earnings print?",
            "idempotency_key": "nw-starter:aapl01",
            "starter_id": "str_aapl_earnings",
            "addressed_principal_ids": []
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "AAPL starter failed: {res1}");
    assert_eq!(
        headers.get(CACHE_CONTROL).and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(res1["status"], "filed");
    assert!(res1["scope_explanation"].is_null());
    assert!(res1["lede"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(res1["dispatches"].as_array().map(Vec::len), Some(5));
    assert_eq!(res1["filing"]["starter_id"], "str_aapl_earnings");
    assert!(res1["filing"]["convened_ms"].as_u64().is_some());

    // 2. Fetch GET /api/v1/rooms/room_night_wire/snapshot and verify every additive Night Wire field.
    let (snap_status, snap_headers, snap) =
        get_snapshot(&test.app, &test.cookie, SEED_ROOM_ID).await;
    assert_eq!(snap_status, StatusCode::OK);
    assert_eq!(
        snap_headers
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(snap["room"]["profile"], "night_wire");
    assert_eq!(snap["mode"], "synthetic");
    assert_eq!(snap["synthetic"], true);
    assert_eq!(snap["revision"], res1["revision"]);

    // Starters: all 3 authored scenario chips.
    let starters = snap["starters"].as_array().expect("snapshot starters");
    assert_eq!(starters.len(), 3);
    let starter_ids: Vec<&str> = starters
        .iter()
        .map(|s| s["starter_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        starter_ids,
        vec!["str_aapl_earnings", "str_portfolio_drift", "str_nvda_print"]
    );

    // Participants: owner + 5 Night Wire specialists with callsign, mark, activity, activity_status.
    let participants = snap["participants"].as_array().expect("participants");
    assert_eq!(participants.len(), 6);
    assert_eq!(snap["counts"]["participants"], 6);
    assert_eq!(snap["counts"]["human_participants"], 1);
    assert_eq!(snap["counts"]["bot_participants"], 5);
    let bot_callsigns: BTreeSet<&str> = participants
        .iter()
        .filter(|p| p["kind"] == "bot")
        .map(|p| {
            assert!(p["mark"].as_str().is_some_and(|m| m.chars().count() == 1));
            assert!(p["specialty"].as_str().is_some_and(|s| !s.is_empty()));
            assert!(p["handle"].as_str().is_some_and(|h| h.starts_with('@')));
            let activity = p["activity"].as_str().expect("bot activity");
            assert!(!activity.is_empty() && activity.chars().count() <= 40);
            assert!(matches!(
                p["activity_status"].as_str(),
                Some("ready" | "reading" | "dissent" | "watching")
            ));
            p["callsign"].as_str().expect("bot callsign")
        })
        .collect();
    assert_eq!(
        bot_callsigns,
        BTreeSet::from(["ATLAS", "LEDGER", "MARA", "QUILL", "VIGIL"])
    );

    // Artifacts: Mandate, Book, Briefing, Verdict, Ledger.
    let artifacts = snap["artifacts"].as_array().expect("artifacts");

    let mandate = artifacts
        .iter()
        .find(|a| a["kind"] == "mandate" && a["status"] == "current")
        .expect("current mandate");
    assert_eq!(mandate["risk_band"], "balanced");
    assert_eq!(mandate["horizon"], "10y");
    assert_eq!(mandate["coverage"], "usdm");
    assert_eq!(mandate["summary"], "Balanced · 15% cap · 10Y · US+DM");
    assert_eq!(
        mandate["options"]["risk_bands"].as_array().map(Vec::len),
        Some(3)
    );
    assert_eq!(
        mandate["options"]["horizons"].as_array().map(Vec::len),
        Some(3)
    );
    assert_eq!(
        mandate["options"]["coverages"].as_array().map(Vec::len),
        Some(3)
    );

    let book = artifacts
        .iter()
        .find(|a| a["kind"] == "book" && a["status"] == "current")
        .expect("current book");
    assert_eq!(book["cap_status"]["status"], "over");
    assert_eq!(book["cap_status"]["symbol"], "AAPL");
    assert_eq!(book["cap_status"]["cap_pct"], 15.0);
    assert!(
        book["target_mix_display"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    let positions = book["positions"].as_array().expect("positions");
    assert!(!positions.is_empty());
    for pos in positions {
        assert!(pos["last_display"].as_str().is_some());
        assert!(pos["change_display"].as_str().is_some());
        assert!(pos["cap_eligible"].is_boolean());
        assert!(pos["flags"].is_array());
        if pos["cap_eligible"] == false {
            assert!(
                !pos["flags"].as_array().unwrap().iter().any(|f| f == "cap"),
                "cap-ineligible holding {} must never carry cap flag",
                pos["symbol"]
            );
        }
    }
    let aapl = positions.iter().find(|p| p["symbol"] == "AAPL").unwrap();
    let vti = positions.iter().find(|p| p["symbol"] == "VTI").unwrap();
    assert_eq!(aapl["cap_eligible"], true);
    assert_eq!(aapl["flags"], json!(["cap"]));
    assert_eq!(vti["cap_eligible"], false);

    let verdict = artifacts
        .iter()
        .find(|a| a["kind"] == "verdict" && a["status"] == "current")
        .expect("current verdict");
    assert_eq!(verdict["stance_label"], "HOLD & TRIM");
    assert!(
        verdict["move_summary"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert!(
        verdict["window_label"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert!(verdict["foot_note"].as_str().is_some_and(|s| !s.is_empty()));

    let ledger = artifacts
        .iter()
        .find(|a| a["kind"] == "ledger" && a["status"] == "current")
        .expect("current ledger");
    assert_eq!(
        ledger["entries"].as_array().map(Vec::len),
        Some(0),
        "LedgerArtifact.entries must remain empty rather than fabricating amount:0 rows"
    );
    assert!(ledger["source_count"].as_u64().is_some_and(|c| c > 0));
    assert!(ledger["conflict_count"].as_u64().is_some());
    let prov = ledger["provenance_entries"]
        .as_array()
        .expect("provenance_entries");
    assert!(!prov.is_empty());
    for (idx, row) in prov.iter().enumerate() {
        if row["status"] == "flag" {
            assert!(
                idx < 3,
                "conflict-first invariant: flag row at index {idx} must be in first 3 rows"
            );
        }
    }
    assert!(ledger["note"].as_str().is_some_and(|s| !s.is_empty()));

    // Contributions include additive latency, dissent, and query fields.
    let contributions = snap["contributions"].as_array().expect("contributions");
    let dispatches: Vec<&Value> = contributions
        .iter()
        .filter(|c| c["kind"] == "dispatch")
        .collect();
    assert_eq!(dispatches.len(), 5);
    for dispatch in &dispatches {
        assert!(dispatch["latency_ms"].as_u64().is_some());
        assert!(
            dispatch["latency_display"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
        assert!(dispatch["dissent"].is_boolean());
        assert!(dispatch["query"].as_str().is_some_and(|s| !s.is_empty()));
    }

    // 3. File the other two scenarios (Portfolio Drift via starter_id, NVDA via free-form prompt).
    let (drift_status, _, drift_res) = post_submission(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        json!({
            "prompt": "Where has the book drifted from my target mix?",
            "idempotency_key": "nw-starter:drift01",
            "starter_id": "str_portfolio_drift"
        })
        .to_string(),
    )
    .await;
    assert_eq!(drift_status, StatusCode::OK, "drift failed: {drift_res}");
    assert_eq!(drift_res["status"], "filed");
    assert_eq!(drift_res["filing"]["starter_id"], "str_portfolio_drift");

    let (nvda_status, _, nvda_res) = post_submission(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        json!({
            "prompt": "What does the NVDA print mean for our book?",
            "idempotency_key": "nw-freeform:nvda01"
        })
        .to_string(),
    )
    .await;
    assert_eq!(
        nvda_status,
        StatusCode::OK,
        "nvda free-form failed: {nvda_res}"
    );
    assert_eq!(nvda_res["status"], "filed");
    assert_eq!(nvda_res["filing"]["starter_id"], "str_nvda_print");
}

#[tokio::test]
async fn addressed_principal_ids_scopes_execution_and_unsupported_prompt_names_scenarios_and_remits()
 {
    let test = boot_production_app("addressing-and-unsupported").await;

    // 1. Address only VIGIL and MARA explicitly via addressed_principal_ids.
    let (status, _, res) = post_submission(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        json!({
            "prompt": "@risk @macro How exposed am I to AAPL into the earnings print?",
            "idempotency_key": "nw-addressed:0001",
            "starter_id": "str_aapl_earnings",
            "addressed_principal_ids": ["prn_vigil_bot", "prn_mara_bot"]
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "addressed submit failed: {res}");
    assert_eq!(res["status"], "filed");
    let dispatches = res["dispatches"].as_array().expect("dispatches");
    assert_eq!(dispatches.len(), 2);
    let authors: BTreeSet<&str> = dispatches
        .iter()
        .map(|d| d["author"]["principal_id"].as_str().unwrap())
        .collect();
    assert_eq!(authors, BTreeSet::from(["prn_mara_bot", "prn_vigil_bot"]));

    // Changing addressed_principal_ids on the same idempotency_key conflicts (409).
    let (conflict_status, conflict_headers, conflict_body) = post_submission(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        json!({
            "prompt": "@risk @macro How exposed am I to AAPL into the earnings print?",
            "idempotency_key": "nw-addressed:0001",
            "starter_id": "str_aapl_earnings",
            "addressed_principal_ids": ["prn_vigil_bot"]
        })
        .to_string(),
    )
    .await;
    assert_eq!(conflict_status, StatusCode::CONFLICT);
    assert_problem_headers(&conflict_headers);
    assert_eq!(conflict_body["code"], "conflicting_idempotency_key");

    // Snapshot preserves unaddressed bots as watching while addressed bots reflect live activity.
    let (_, _, snap) = get_snapshot(&test.app, &test.cookie, SEED_ROOM_ID).await;
    let participants = snap["participants"].as_array().unwrap();
    let quill = participants
        .iter()
        .find(|p| p["principal_id"] == "prn_quill_bot")
        .unwrap();
    assert_eq!(quill["activity_status"], "watching");
    let vigil = participants
        .iter()
        .find(|p| p["principal_id"] == "prn_vigil_bot")
        .unwrap();
    assert_ne!(vigil["activity_status"], "watching");

    // 2. Unmatched free-form synthetic prompt with OMITTED starter_id returns honest
    // unsupported scope explanation naming all 3 scenarios and 5 specialist remits;
    // replaying with explicit `"starter_id": null` is 100% equivalent.
    let (unsup_status, unsup_headers, unsup) = post_submission(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        json!({
            "prompt": "Should I buy TSLA calls tomorrow morning?",
            "idempotency_key": "nw-unsup:0001"
        })
        .to_string(),
    )
    .await;
    assert_eq!(unsup_status, StatusCode::OK, "unsupported failed: {unsup}");
    assert_eq!(
        unsup_headers
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(unsup["status"], "unsupported");
    assert!(unsup["lede"].is_null());
    assert_eq!(unsup["dispatches"], json!([]));
    assert_eq!(unsup["artifact_ids"], json!([]));
    let explanation = unsup["scope_explanation"]
        .as_str()
        .expect("scope_explanation");
    for required_token in [
        "str_aapl_earnings",
        "str_portfolio_drift",
        "str_nvda_print",
        "ATLAS",
        "MARA",
        "VIGIL",
        "QUILL",
        "LEDGER",
    ] {
        assert!(
            explanation.contains(required_token),
            "scope_explanation missing {required_token}: {explanation}"
        );
    }

    let (unsup_null_status, _, unsup_null_replay) = post_submission(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        json!({
            "prompt": "Should I buy TSLA calls tomorrow morning?",
            "idempotency_key": "nw-unsup:0001",
            "starter_id": null,
            "addressed_principal_ids": []
        })
        .to_string(),
    )
    .await;
    assert_eq!(unsup_null_status, StatusCode::OK);
    assert_eq!(
        unsup_null_replay, unsup,
        "omitted starter_id/addressed_principal_ids and explicit null/[] must be equivalent"
    );
}

#[tokio::test]
async fn submission_validates_starter_and_addressed_identifiers_without_echoing_or_mutating() {
    let test = boot_production_app("validate-enriched").await;
    let room = RoomId::parse(SEED_ROOM_ID).unwrap();
    let secret_sentinel = "SECRET_SENTINEL_XYZ_888";

    let invalid_cases: [(&str, &str); 9] = [
        (
            r#"{"prompt":"Check AAPL","idempotency_key":"nw-bad:0001","starter_id":123}"#,
            "starter_id",
        ),
        (
            r#"{"prompt":"Check AAPL","idempotency_key":"nw-bad:0002","starter_id":"BAD-SECRET_SENTINEL_XYZ_888"}"#,
            "starter_id",
        ),
        (
            r#"{"prompt":"Check AAPL","idempotency_key":"nw-bad:0003","starter_id":"str_unknown_case"}"#,
            "starter_id",
        ),
        (
            r#"{"prompt":"Check AAPL","idempotency_key":"nw-bad:0004","addressed_principal_ids":null}"#,
            "addressed_principal_ids",
        ),
        (
            r#"{"prompt":"Check AAPL","idempotency_key":"nw-bad:0005","addressed_principal_ids":["prn_vigil_bot",123]}"#,
            "addressed_principal_ids",
        ),
        (
            r#"{"prompt":"Check AAPL","idempotency_key":"nw-bad:0006","addressed_principal_ids":["BAD-ID"]}"#,
            "addressed_principal_ids",
        ),
        (
            r#"{"prompt":"Check AAPL","idempotency_key":"nw-bad:0007","addressed_principal_ids":["prn_vigil_bot","prn_vigil_bot"]}"#,
            "addressed_principal_ids",
        ),
        (
            r#"{"prompt":"Check AAPL","idempotency_key":"nw-bad:0008","addressed_principal_ids":["prn_unknown_bot"]}"#,
            "addressed_principal_ids",
        ),
        (
            r#"{"prompt":"Check AAPL","idempotency_key":"nw-bad:0009","extra_secret_field":"SECRET_SENTINEL_XYZ_888"}"#,
            "$body",
        ),
    ];

    for (raw, expected_field) in invalid_cases {
        let (status, headers, body) =
            post_submission(&test.app, &test.cookie, SEED_ROOM_ID, raw).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "payload {raw} must return 400 (never 422), got {status}: {body}"
        );
        assert_problem_headers(&headers);
        assert_eq!(body["code"], "validation_error");
        assert_eq!(
            body["errors"][0]["field"].as_str(),
            Some(expected_field),
            "payload={raw}: {body}"
        );
        assert!(!body.to_string().contains(secret_sentinel));
    }

    assert_eq!(test.store.room_revision(&room).await.unwrap().get(), 0);
    assert!(
        test.store
            .committed_events(&room, 0)
            .await
            .unwrap()
            .is_empty()
    );

    // Outsider fails closed with 403 on starter submission.
    let outsider = boot_app_for_principal("outsider", outsider_principal(), Mode::Synthetic).await;
    let (forbid_status, forbid_headers, forbid_body) = post_submission(
        &outsider.app,
        &outsider.cookie,
        SEED_ROOM_ID,
        json!({
            "prompt": "How exposed am I to AAPL into the earnings print?",
            "idempotency_key": "nw-outsider:0001",
            "starter_id": "str_aapl_earnings"
        })
        .to_string(),
    )
    .await;
    assert_eq!(forbid_status, StatusCode::FORBIDDEN);
    assert_problem_headers(&forbid_headers);
    assert_eq!(forbid_body["code"], "forbidden");

    // Non-Night-Wire room returns 404 room_not_found.
    let owner = boot_app_for_principal("other-room", owner_principal(), Mode::Synthetic).await;
    let (other_status, other_headers, other_body) = post_submission(
        &owner.app,
        &owner.cookie,
        "room_other",
        json!({
            "prompt": "How exposed am I to AAPL into the earnings print?",
            "idempotency_key": "nw-other:0001",
            "starter_id": "str_aapl_earnings"
        })
        .to_string(),
    )
    .await;
    assert_eq!(other_status, StatusCode::NOT_FOUND);
    assert_problem_headers(&other_headers);
    assert_eq!(other_body["code"], "room_not_found");
}

#[tokio::test]
async fn legacy_starter_replay_and_cross_operation_idempotency_remain_consistent_after_mandate_update()
 {
    let test = boot_production_app("legacy-after-mandate").await;
    let room = RoomId::parse(SEED_ROOM_ID).unwrap();

    // 1. Commit a legacy NIGHT_WIRE_STARTER_PROMPT submission before any desk/mandate writes.
    let (legacy_status, _, legacy_first) = post_submission(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        json!({
            "prompt": NIGHT_WIRE_STARTER_PROMPT,
            "idempotency_key": "legacy-key:0001",
            "expected_revision": 0
        })
        .to_string(),
    )
    .await;
    assert_eq!(
        legacy_status,
        StatusCode::OK,
        "legacy submit failed: {legacy_first}"
    );
    assert_eq!(legacy_first["status"], "filed");

    // 2. Activate Night Wire mandate/desk state via PATCH /mandate (`snapshot.starters.is_some()`).
    let mandate_resp = test
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri("/api/v1/rooms/room_night_wire/mandate")
                .header(HOST, SYNTHETIC_HOST)
                .header(ORIGIN, SYNTHETIC_ORIGIN)
                .header(COOKIE, &test.cookie)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "risk_band": "conservative",
                        "idempotency_key": "mandate-activate:0001"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .expect("mandate PATCH response");
    assert_eq!(mandate_resp.status(), StatusCode::OK);
    let rev_after_mandate = test.store.room_revision(&room).await.unwrap().get();
    let events_after_mandate = test.store.committed_events(&room, 0).await.unwrap().len();

    // 3. Replaying the original legacy (NIGHT_WIRE_STARTER_PROMPT, key) returns the EXACT
    // original filed result with zero new revisions or events.
    let (replay_status, _, legacy_replay) = post_submission(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        json!({
            "prompt": NIGHT_WIRE_STARTER_PROMPT,
            "idempotency_key": "legacy-key:0001",
            "expected_revision": 0
        })
        .to_string(),
    )
    .await;
    assert_eq!(replay_status, StatusCode::OK);
    assert_eq!(legacy_replay, legacy_first);
    assert_eq!(
        test.store.room_revision(&room).await.unwrap().get(),
        rev_after_mandate
    );
    assert_eq!(
        test.store.committed_events(&room, 0).await.unwrap().len(),
        events_after_mandate
    );

    // 4. Reusing the legacy idempotency key for a desk starter fails closed with 409 conflict.
    let (cross1_status, cross1_headers, cross1_body) = post_submission(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        json!({
            "prompt": "How exposed am I to AAPL into the earnings print?",
            "idempotency_key": "legacy-key:0001",
            "starter_id": "str_aapl_earnings"
        })
        .to_string(),
    )
    .await;
    assert_eq!(cross1_status, StatusCode::CONFLICT);
    assert_problem_headers(&cross1_headers);
    assert_eq!(cross1_body["code"], "conflicting_idempotency_key");
    assert_eq!(
        test.store.room_revision(&room).await.unwrap().get(),
        rev_after_mandate
    );

    // 5. A fresh legacy NIGHT_WIRE_STARTER_PROMPT with explicit `"starter_id": null` and
    // `"addressed_principal_ids": []` after mandate activation behaves identically to omitting
    // both fields: it still files AND replays cleanly when omitted.
    let (fresh_legacy_status, _, fresh_legacy) = post_submission(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        json!({
            "prompt": NIGHT_WIRE_STARTER_PROMPT,
            "idempotency_key": "legacy-key:0002",
            "starter_id": null,
            "addressed_principal_ids": []
        })
        .to_string(),
    )
    .await;
    assert_eq!(fresh_legacy_status, StatusCode::OK);
    assert_eq!(fresh_legacy["status"], "filed");

    let (fresh_replay_status, _, fresh_replay) = post_submission(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        json!({
            "prompt": NIGHT_WIRE_STARTER_PROMPT,
            "idempotency_key": "legacy-key:0002"
        })
        .to_string(),
    )
    .await;
    assert_eq!(fresh_replay_status, StatusCode::OK);
    assert_eq!(
        fresh_replay, fresh_legacy,
        "omitted addressed_principal_ids and [] must replay identically"
    );

    // 5b. Unmatched free-form prompt after PATCH /mandate (conservative) reflects the
    // room's active conservative mandate summary rather than stale Balanced default.
    let (unsup_after_status, _, unsup_after) = post_submission(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        json!({
            "prompt": "Should I buy TSLA options today?",
            "idempotency_key": "unsup-after-mandate:0001"
        })
        .to_string(),
    )
    .await;
    assert_eq!(unsup_after_status, StatusCode::OK);
    assert_eq!(unsup_after["status"], "unsupported");
    let after_explanation = unsup_after["scope_explanation"]
        .as_str()
        .expect("scope_explanation after mandate update");
    assert!(
        after_explanation.contains("Conservative · 10% cap · 10Y · US+DM"),
        "expected updated conservative mandate summary in scope_explanation, got: {after_explanation}"
    );
    assert!(!after_explanation.contains("Balanced · 15% cap"));

    // 6. Conversely, committing a desk key and reusing it with a legacy prompt also conflicts (409).
    let (desk_status, _, desk_res) = post_submission(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        json!({
            "prompt": "How exposed am I to AAPL into the earnings print?",
            "idempotency_key": "desk-cross:0001",
            "starter_id": "str_aapl_earnings"
        })
        .to_string(),
    )
    .await;
    assert_eq!(desk_status, StatusCode::OK);
    assert_eq!(desk_res["status"], "filed");
    let rev_after_desk = test.store.room_revision(&room).await.unwrap().get();

    let (cross2_status, cross2_headers, cross2_body) = post_submission(
        &test.app,
        &test.cookie,
        SEED_ROOM_ID,
        json!({
            "prompt": NIGHT_WIRE_STARTER_PROMPT,
            "idempotency_key": "desk-cross:0001"
        })
        .to_string(),
    )
    .await;
    assert_eq!(cross2_status, StatusCode::CONFLICT);
    assert_problem_headers(&cross2_headers);
    assert_eq!(cross2_body["code"], "conflicting_idempotency_key");
    assert_eq!(
        test.store.room_revision(&room).await.unwrap().get(),
        rev_after_desk
    );
}

#[tokio::test]
async fn concurrent_desk_and_legacy_submissions_sharing_idempotency_key_commit_atomically_once() {
    let test = boot_production_app("concurrent-cross-op").await;

    for round in 0..8 {
        let key = format!("race-key:{round:04}");
        let desk_body = json!({
            "prompt": "How exposed am I to AAPL into the earnings print?",
            "idempotency_key": key,
            "starter_id": "str_aapl_earnings"
        })
        .to_string();
        let legacy_body = json!({
            "prompt": NIGHT_WIRE_STARTER_PROMPT,
            "idempotency_key": key
        })
        .to_string();

        let (desk_res, legacy_res) = tokio::join!(
            post_submission(&test.app, &test.cookie, SEED_ROOM_ID, desk_body.clone()),
            post_submission(&test.app, &test.cookie, SEED_ROOM_ID, legacy_body.clone()),
        );

        let statuses = [desk_res.0, legacy_res.0];
        assert_eq!(
            statuses.iter().filter(|&&s| s == StatusCode::OK).count(),
            1,
            "round {round}: exactly one concurrent request must succeed, got desk={:?} legacy={:?}",
            desk_res,
            legacy_res
        );
        assert_eq!(
            statuses
                .iter()
                .filter(|&&s| s == StatusCode::CONFLICT)
                .count(),
            1,
            "round {round}: the losing concurrent request must fail with 409 conflict"
        );

        let (winner_body, winner_payload, loser_headers, loser_payload) =
            if desk_res.0 == StatusCode::OK {
                (desk_body, desk_res.2, legacy_res.1, legacy_res.2)
            } else {
                (legacy_body, legacy_res.2, desk_res.1, desk_res.2)
            };
        assert_problem_headers(&loser_headers);
        assert_eq!(loser_payload["code"], "conflicting_idempotency_key");

        // Winning request remains cleanly replayable without poisoned idempotency state.
        let (replay_status, _, replay_payload) =
            post_submission(&test.app, &test.cookie, SEED_ROOM_ID, winner_body).await;
        assert_eq!(replay_status, StatusCode::OK);
        assert_eq!(replay_payload, winner_payload);
    }
}
