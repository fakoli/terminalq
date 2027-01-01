use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use terminalq_api::auth::AuthState;
use terminalq_api::config::Mode;
use terminalq_api::market_ticker::{
    MarketTickerCache, MarketTickerRoutesState, TickerDirection, extract_cashtags,
    parse_yahoo_ticker_quote, router,
};
use tower::ServiceExt as _;

async fn setup_auth(mode: Mode) -> (AuthState, String) {
    let secret = "tq_test_ticker_bootstrap_secret_0123456789abcdef";
    let auth = AuthState::from_bootstrap_secret(secret, mode);
    let auth_app = terminalq_api::server::router_with_auth(
        terminalq_api::config::AppConfig::new(std::env::temp_dir(), mode),
        terminalq_api::health::LiveDependencies::default(),
        auth.clone(),
    );
    let req = Request::builder()
        .method("POST")
        .uri("/api/v1/session/bootstrap")
        .header(header::HOST, "127.0.0.1:7313")
        .header(header::ORIGIN, "http://127.0.0.1:7313")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "secret": secret }).to_string()))
        .expect("bootstrap request");
    let res = auth_app.oneshot(req).await.expect("bootstrap response");
    assert_eq!(res.status(), StatusCode::OK);
    let cookie = res
        .headers()
        .get(header::SET_COOKIE)
        .expect("set-cookie")
        .to_str()
        .expect("cookie utf8")
        .split(';')
        .next()
        .expect("cookie kv")
        .to_owned();
    (auth, cookie)
}

async fn synthetic_ticker_app(pool: Option<SqlitePool>) -> (Router, AuthState, String) {
    let (auth, cookie) = setup_auth(Mode::Synthetic).await;
    let app = router(MarketTickerRoutesState {
        auth: auth.clone(),
        mode: Mode::Synthetic,
        pool,
        live_portfolio: None,
        cache: Arc::new(MarketTickerCache::new()),
    });
    (app, auth, cookie)
}

#[tokio::test]
async fn ticker_requires_authentication_and_returns_no_store_synthetic_tape() {
    let (app, _auth, cookie) = synthetic_ticker_app(None).await;

    let unauth = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/market/ticker")
                .header(header::HOST, "127.0.0.1:7313")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/market/ticker")
                .header(header::HOST, "127.0.0.1:7313")
                .header(header::ORIGIN, "http://127.0.0.1:7313")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let body = resp.into_body().collect().await.expect("body").to_bytes();
    let json: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["mode"], "synthetic");
    assert_eq!(json["source_label"], "Synthetic tape");
    assert_eq!(json["delayed"], false);
    assert!(!json["quotes"].as_array().expect("quotes").is_empty());
    assert_eq!(json["quotes"][0]["origin"], "default");
}

#[tokio::test]
async fn ticker_accepts_custom_symbols_and_rejects_invalid_or_excess_symbols() {
    let (app, _auth, cookie) = synthetic_ticker_app(None).await;

    let custom = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/market/ticker?symbols=nvda,AMD,%5EVIX")
                .header(header::HOST, "127.0.0.1:7313")
                .header(header::ORIGIN, "http://127.0.0.1:7313")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(custom.status(), StatusCode::OK);
    let body = custom.into_body().collect().await.expect("body").to_bytes();
    let json: Value = serde_json::from_slice(&body).expect("json");
    let quotes = json["quotes"].as_array().expect("quotes");
    assert_eq!(quotes.len(), 3);
    assert_eq!(quotes[0]["symbol"], "NVDA");
    assert_eq!(quotes[0]["origin"], "custom");
    assert_eq!(quotes[1]["symbol"], "AMD");
    assert_eq!(quotes[2]["symbol"], "^VIX");

    let bad = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/market/ticker?symbols=BAD$SYM")
                .header(header::HOST, "127.0.0.1:7313")
                .header(header::ORIGIN, "http://127.0.0.1:7313")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    let many = (0..17)
        .map(|i| format!("S{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let too_many = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/v1/market/ticker?symbols={many}"))
                .header(header::HOST, "127.0.0.1:7313")
                .header(header::ORIGIN, "http://127.0.0.1:7313")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(too_many.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn ticker_room_aware_respects_membership_and_history_boundary() {
    let pool = SqlitePool::connect("sqlite::memory:")
        .await
        .expect("memory sqlite");
    sqlx::query(
        "CREATE TABLE room_member_details (
            room_id TEXT NOT NULL,
            principal_id TEXT NOT NULL,
            status TEXT NOT NULL,
            history_visible_from_seq INTEGER NOT NULL
        )",
    )
    .execute(&pool)
    .await
    .expect("create room_member_details");
    sqlx::query(
        "CREATE TABLE room_messages (
            room_id TEXT NOT NULL,
            room_seq INTEGER NOT NULL,
            message_order INTEGER NOT NULL,
            body TEXT NOT NULL,
            status TEXT NOT NULL
        )",
    )
    .execute(&pool)
    .await
    .expect("create room_messages");

    // Seed messages in an authorized room (visible from seq 2) and an unauthorized room.
    sqlx::query(
        "INSERT INTO room_member_details VALUES ('room_alpha', 'prn_owner_human', 'active', 2)",
    )
    .execute(&pool)
    .await
    .expect("insert membership");
    sqlx::query(
        "INSERT INTO room_messages VALUES
            ('room_alpha', 1, 1, 'Hidden history mention $HIDDEN', 'filed'),
            ('room_alpha', 2, 2, 'Check $AVGO and $PLTR earnings', 'filed'),
            ('room_secret', 1, 1, 'Unauthorized mention $SECRET', 'filed')",
    )
    .execute(&pool)
    .await
    .expect("insert messages");

    let (app, _auth, cookie) = synthetic_ticker_app(Some(pool)).await;

    // Authorized room with room_aware=true includes $AVGO/$PLTR but excludes pre-boundary $HIDDEN.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/market/ticker?symbols=NVDA&room_id=room_alpha&room_aware=true")
                .header(header::HOST, "127.0.0.1:7313")
                .header(header::ORIGIN, "http://127.0.0.1:7313")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.expect("body").to_bytes();
    let json: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["room_aware_applied"], true);
    let symbols: Vec<&str> = json["quotes"]
        .as_array()
        .expect("quotes")
        .iter()
        .map(|q| q["symbol"].as_str().expect("sym"))
        .collect();
    assert!(symbols.contains(&"NVDA"));
    assert!(symbols.contains(&"AVGO"));
    assert!(symbols.contains(&"PLTR"));
    assert!(!symbols.contains(&"HIDDEN"));
    assert!(!symbols.contains(&"SECRET"));

    // Unauthorized room silently skips room extraction without leaking $SECRET.
    let unauth_room = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/v1/market/ticker?symbols=NVDA&room_id=room_secret&room_aware=true")
                .header(header::HOST, "127.0.0.1:7313")
                .header(header::ORIGIN, "http://127.0.0.1:7313")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(unauth_room.status(), StatusCode::OK);
    let body2 = unauth_room
        .into_body()
        .collect()
        .await
        .expect("body2")
        .to_bytes();
    let json2: Value = serde_json::from_slice(&body2).expect("json2");
    assert_eq!(json2["room_aware_applied"], false);
    assert_eq!(json2["quotes"].as_array().expect("quotes").len(), 1);
}

#[test]
fn extracts_cashtags_without_false_positives() {
    let text = "Check $NVDA, $MSFT. What about $100 or https://example.com/$FAKE or $aapl or $USD? Also $^VIX and $BRK.B!";
    let tags = extract_cashtags(text);
    assert_eq!(tags, vec!["NVDA", "MSFT", "^VIX", "BRK.B"]);
}

#[test]
fn parses_yahoo_chart_quote_directions() {
    let up_body = r#"{
      "chart": {
        "result": [{
          "meta": {
            "shortName": "NVIDIA Corp.",
            "currency": "USD",
            "regularMarketPrice": 140.0,
            "previousClose": 135.0,
            "regularMarketTime": 1700000000,
            "priceHint": 2
          }
        }]
      }
    }"#;
    let q = parse_yahoo_ticker_quote("NVDA", up_body, "Yahoo Finance · delayed").expect("parsed");
    assert_eq!(q.name.as_deref(), Some("NVIDIA Corp."));
    assert_eq!(q.currency.as_deref(), Some("USD"));
    assert_eq!(q.price_display, "140.00");
    assert_eq!(q.change_pct_display, "+3.70%");
    assert_eq!(q.direction, TickerDirection::Up);
    assert!(q.observed_at.is_some());

    let down_body = r#"{
      "chart": {
        "result": [{
          "meta": {
            "currency": "usd",
            "regularMarketPrice": 98.0,
            "previousClose": 100.0,
            "priceHint": 2
          }
        }]
      }
    }"#;
    let q2 =
        parse_yahoo_ticker_quote("TEST", down_body, "Yahoo Finance · delayed").expect("parsed");
    assert_eq!(q2.price_display, "98.00");
    assert_eq!(q2.change_pct_display, "-2.00%");
    assert_eq!(q2.direction, TickerDirection::Down);
}

#[tokio::test]
async fn ticker_returns_rfc9457_problem_on_malformed_query_params() {
    let (app, _auth, cookie) = synthetic_ticker_app(None).await;

    let long_symbols = "A,".repeat(270);
    let long_room = "r".repeat(130);
    for (uri, expected_field) in [
        ("/api/v1/market/ticker?room_aware=maybe", "room_aware"),
        (
            &format!("/api/v1/market/ticker?symbols={long_symbols}"),
            "symbols",
        ),
        (
            &format!("/api/v1/market/ticker?room_id={long_room}"),
            "room_id",
        ),
    ] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(uri)
                    .header(header::HOST, "127.0.0.1:7313")
                    .header(header::ORIGIN, "http://127.0.0.1:7313")
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "uri={uri}");
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/problem+json"),
            "uri={uri}"
        );
        let body = resp.into_body().collect().await.expect("body").to_bytes();
        let json: Value = serde_json::from_slice(&body).expect("problem json");
        assert_eq!(json["status"], 400, "uri={uri}");
        assert_eq!(
            json["errors"][0]["field"], expected_field,
            "uri={uri} body={json}"
        );
    }
}
