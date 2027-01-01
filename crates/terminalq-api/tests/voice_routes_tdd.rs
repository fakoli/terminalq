use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use axum::routing::post;
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use terminalq_api::auth::AuthState;
use terminalq_api::config::Mode;
use terminalq_api::voice_routes::{
    VOICE_STATUS_PATH, VOICE_TRANSCRIBE_PATH, VoiceConfig, VoiceRoutesState, VoiceStatusResponse,
    VoiceTranscribeResponse, router,
};
use tower::ServiceExt as _;

#[derive(Clone)]
struct MockRouterState {
    expected_auth: String,
    stt_hits: Arc<AtomicUsize>,
    cleanup_hits: Arc<AtomicUsize>,
    fail_cleanup: Arc<AtomicUsize>,
}

async fn mock_stt(
    State(state): State<MockRouterState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    state.stt_hits.fetch_add(1, Ordering::SeqCst);
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if auth != state.expected_auth {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized" })),
        );
    }
    assert_eq!(body["purpose"], "stt");
    assert_eq!(body["format"], "wav");
    assert_eq!(body["route"], "test-stt-route");
    assert!(body["audio_b64"].as_str().is_some_and(|s| !s.is_empty()));
    (
        StatusCode::OK,
        Json(json!({
            "text": "um yeah so check nvda earnings like right now"
        })),
    )
}

async fn mock_cleanup(
    State(state): State<MockRouterState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    state.cleanup_hits.fetch_add(1, Ordering::SeqCst);
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if auth != state.expected_auth {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized" })),
        );
    }
    if state.fail_cleanup.load(Ordering::SeqCst) > 0 {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "boom" })),
        );
    }
    assert_eq!(body["model"], "llm.voice");
    (
        StatusCode::OK,
        Json(json!({
            "choices": [{
                "message": {
                    "content": "<think>clean filler words</think>Check NVDA earnings right now."
                }
            }]
        })),
    )
}

fn minimal_wav_bytes() -> Vec<u8> {
    let mut wav = vec![0u8; 64];
    wav[0..4].copy_from_slice(b"RIFF");
    wav[4..8].copy_from_slice(&56u32.to_le_bytes());
    wav[8..12].copy_from_slice(b"WAVE");
    wav[12..16].copy_from_slice(b"fmt ");
    wav[16..20].copy_from_slice(&16u32.to_le_bytes());
    wav[20..22].copy_from_slice(&1u16.to_le_bytes());
    wav[22..24].copy_from_slice(&1u16.to_le_bytes());
    wav[24..28].copy_from_slice(&16_000u32.to_le_bytes());
    wav[28..32].copy_from_slice(&32_000u32.to_le_bytes());
    wav[32..34].copy_from_slice(&2u16.to_le_bytes());
    wav[34..36].copy_from_slice(&16u16.to_le_bytes());
    wav[36..40].copy_from_slice(b"data");
    wav[40..44].copy_from_slice(&20u32.to_le_bytes());
    wav
}

fn write_private_key_file(dir: &std::path::Path, key: &str) -> std::path::PathBuf {
    use std::io::Write as _;
    let path = dir.join("voice.key");
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .expect("create 0600 key file");
        writeln!(file, "{key}").expect("write key");
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&path, format!("{key}\n")).expect("write key");
    }
    path
}

fn authenticated_request(
    method: &str,
    uri: &str,
    cookie_header: &str,
    body: Body,
    content_type: Option<&str>,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "127.0.0.1:7313")
        .header(header::ORIGIN, "http://127.0.0.1:7313")
        .header(header::COOKIE, cookie_header);
    if let Some(ct) = content_type {
        builder = builder.header(header::CONTENT_TYPE, HeaderValue::from_str(ct).unwrap());
    }
    builder.body(body).unwrap()
}

async fn setup_auth(mode: Mode) -> (AuthState, String) {
    let secret = "tq_test_voice_bootstrap_secret_0123456789abcdef";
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

#[tokio::test]
async fn voice_routes_synthetic_fail_closed_and_live_preview_and_cleanup() {
    let temp = tempfile::tempdir().expect("tempdir");
    let key = "tq_test_voice_router_key_0123456789abcdef";
    let key_path = write_private_key_file(temp.path(), key);
    let expected_auth = format!("Bearer {key}");

    let stt_hits = Arc::new(AtomicUsize::new(0));
    let cleanup_hits = Arc::new(AtomicUsize::new(0));
    let fail_cleanup = Arc::new(AtomicUsize::new(0));

    let mock_app = Router::new()
        .route("/v1/audio/transcriptions", post(mock_stt))
        .route("/v1/chat/completions", post(mock_cleanup))
        .with_state(MockRouterState {
            expected_auth,
            stt_hits: Arc::clone(&stt_hits),
            cleanup_hits: Arc::clone(&cleanup_hits),
            fail_cleanup: Arc::clone(&fail_cleanup),
        });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let endpoint = format!("http://{addr}");
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let (synthetic_auth, synthetic_cookie) = setup_auth(Mode::Synthetic).await;
    let config = VoiceConfig {
        endpoint_url: Some(endpoint),
        stt_route: Some("test-stt-route".to_owned()),
        cleanup_model: "llm.voice".to_owned(),
        key_file: Some(key_path),
    };

    // 1. Synthetic mode reports unconfigured and fails closed with 403 + zero network calls.
    let synthetic_app = router(VoiceRoutesState {
        auth: synthetic_auth,
        mode: Mode::Synthetic,
        config: config.clone(),
    });
    let resp = synthetic_app
        .clone()
        .oneshot(authenticated_request(
            "GET",
            VOICE_STATUS_PATH,
            &synthetic_cookie,
            Body::empty(),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let status: VoiceStatusResponse = serde_json::from_slice(&bytes).unwrap();
    assert!(!status.configured);
    assert_eq!(status.mode, "synthetic");

    let resp = synthetic_app
        .oneshot(authenticated_request(
            "POST",
            VOICE_TRANSCRIBE_PATH,
            &synthetic_cookie,
            Body::from(minimal_wav_bytes()),
            Some("audio/wav"),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(stt_hits.load(Ordering::SeqCst), 0);

    // 2. Live mode: status configured, invalid audio rejected 400.
    let (auth, cookie) = setup_auth(Mode::Live).await;
    let live_app = router(VoiceRoutesState {
        auth,
        mode: Mode::Live,
        config,
    });
    let resp = live_app
        .clone()
        .oneshot(authenticated_request(
            "GET",
            VOICE_STATUS_PATH,
            &cookie,
            Body::empty(),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let status: VoiceStatusResponse = serde_json::from_slice(&bytes).unwrap();
    assert!(status.configured);
    assert!(status.cleanup_enabled);
    assert_eq!(status.mode, "live");

    let resp = live_app
        .clone()
        .oneshot(authenticated_request(
            "POST",
            VOICE_TRANSCRIBE_PATH,
            &cookie,
            Body::from(b"not-a-wav".to_vec()),
            Some("audio/wav"),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // 3. Preview mode: calls STT only, skips cleanup.
    let resp = live_app
        .clone()
        .oneshot(authenticated_request(
            "POST",
            "/api/v1/voice/transcribe?preview=1",
            &cookie,
            Body::from(minimal_wav_bytes()),
            Some("audio/wav"),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let out: VoiceTranscribeResponse = serde_json::from_slice(&bytes).unwrap();
    assert!(!out.cleaned);
    assert_eq!(out.text, "um yeah so check nvda earnings like right now");
    assert_eq!(stt_hits.load(Ordering::SeqCst), 1);
    assert_eq!(cleanup_hits.load(Ordering::SeqCst), 0);

    // 4. Cleanup mode: runs STT + llm.voice cleanup and strips <think>...</think>.
    let resp = live_app
        .clone()
        .oneshot(authenticated_request(
            "POST",
            "/api/v1/voice/transcribe?cleanup=1",
            &cookie,
            Body::from(minimal_wav_bytes()),
            Some("audio/wav"),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let out: VoiceTranscribeResponse = serde_json::from_slice(&bytes).unwrap();
    assert!(out.cleaned);
    assert_eq!(out.text, "Check NVDA earnings right now.");
    assert_eq!(
        out.raw_text,
        "um yeah so check nvda earnings like right now"
    );
    assert_eq!(stt_hits.load(Ordering::SeqCst), 2);
    assert_eq!(cleanup_hits.load(Ordering::SeqCst), 1);

    // 5. Fail-open fallback when cleanup errors: preserves raw transcript.
    fail_cleanup.store(1, Ordering::SeqCst);
    let resp = live_app
        .oneshot(authenticated_request(
            "POST",
            "/api/v1/voice/transcribe?cleanup=1",
            &cookie,
            Body::from(minimal_wav_bytes()),
            Some("audio/wav"),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let out: VoiceTranscribeResponse = serde_json::from_slice(&bytes).unwrap();
    assert!(!out.cleaned);
    assert_eq!(out.text, "um yeah so check nvda earnings like right now");
}
