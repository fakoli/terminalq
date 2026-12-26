use std::net::SocketAddr;
use std::time::{SystemTime, UNIX_EPOCH};
use terminalq_api::auth::{AuthState, BOOTSTRAP_LIFETIME};
use terminalq_api::config::{AppConfig, Mode};
use terminalq_api::health::LiveDependencies;
use terminalq_api::server::{bind, router_with_auth};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

struct TestServer {
    addr: SocketAddr,
    home: std::path::PathBuf,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

async fn start_server_with_auth(auth: AuthState) -> TestServer {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let home = std::env::temp_dir().join(format!("tq-auth-{}-{nonce}", std::process::id()));
    std::fs::create_dir_all(&home).expect("scratch home");
    let config = AppConfig::new(&home, Mode::Synthetic);
    let (listener, addr) = bind(0).await.expect("bind auth test server");
    let app = router_with_auth(config, LiveDependencies::default(), auth);
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve auth router");
    });
    TestServer { addr, home, task }
}

async fn start_server(secret: &str) -> TestServer {
    start_server_with_auth(AuthState::from_bootstrap_secret(secret, Mode::Synthetic)).await
}

async fn request(addr: SocketAddr, raw: String) -> String {
    let mut stream = TcpStream::connect(addr).await.expect("connect test server");
    stream
        .write_all(raw.as_bytes())
        .await
        .expect("write HTTP request");
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .await
        .expect("read HTTP response");
    String::from_utf8(response).expect("ASCII/UTF-8 HTTP response")
}

fn post(target: &str, host: &str, origin: Option<&str>, body: &str) -> String {
    let origin_header = origin
        .map(|value| format!("Origin: {value}\r\n"))
        .unwrap_or_default();
    format!(
        "POST {target} HTTP/1.1\r\nHost: {host}\r\n{origin_header}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn get(target: &str, host: &str, origin: Option<&str>, cookie: Option<&str>) -> String {
    let origin_header = origin
        .map(|value| format!("Origin: {value}\r\n"))
        .unwrap_or_default();
    let cookie_header = cookie
        .map(|value| format!("Cookie: {value}\r\n"))
        .unwrap_or_default();
    format!(
        "GET {target} HTTP/1.1\r\nHost: {host}\r\n{origin_header}{cookie_header}Connection: close\r\n\r\n"
    )
}

fn response_body(response: &str) -> &str {
    response.split_once("\r\n\r\n").map_or("", |(_, body)| body)
}

fn header_values<'a>(response: &'a str, name: &str) -> Vec<&'a str> {
    response
        .split("\r\n")
        .skip(1)
        .take_while(|line| !line.is_empty())
        .filter_map(|line| {
            let (header_name, value) = line.split_once(':')?;
            header_name
                .eq_ignore_ascii_case(name)
                .then_some(value.trim())
        })
        .collect()
}

fn assert_safe_validation_problem(response: &str) {
    assert!(response.starts_with("HTTP/1.1 400"), "{response}");
    let body = response_body(response);
    assert!(body.contains("\"code\":\"validation_error\""));
    assert!(body.contains("\"errors\":[{"), "{body}");
    assert!(body.contains("\"field\":"), "{body}");
    assert!(body.contains("\"message\":"), "{body}");
}

async fn exchange(server: &TestServer, secret: &str) -> String {
    let authority = server.addr.to_string();
    let origin = format!("http://{authority}");
    let body = format!(r#"{{"secret":"{secret}"}}"#);
    request(
        server.addr,
        post(
            "/api/v1/session/bootstrap",
            &authority,
            Some(&origin),
            &body,
        ),
    )
    .await
}

#[test]
fn bootstrap_lifetime_matches_the_launcher_handoff_contract() {
    assert_eq!(BOOTSTRAP_LIFETIME, std::time::Duration::from_secs(60));
}

#[tokio::test]
async fn cleanup_invalidation_rejects_bootstrap_exchange() {
    let secret = "cleanup-invalidation-test-secret";
    let auth = AuthState::from_bootstrap_secret(secret, Mode::Synthetic);
    auth.expire_bootstrap();
    let server = start_server_with_auth(auth).await;

    let rejected = exchange(&server, secret).await;
    assert!(rejected.starts_with("HTTP/1.1 401"), "{rejected}");
    assert!(response_body(&rejected).contains("\"code\":\"invalid_bootstrap_secret\""));
    assert!(header_values(&rejected, "set-cookie").is_empty());
    assert!(!rejected.contains(secret));
}

#[tokio::test]
async fn generic_local_client_cannot_obtain_or_exchange_bootstrap() {
    let (auth, launcher_secret) =
        AuthState::generate_for_launcher(Mode::Synthetic).expect("secure entropy");
    let server = start_server_with_auth(auth).await;
    let authority = server.addr.to_string();
    let origin = format!("http://{authority}");

    for target in ["/", "/api/v1/health"] {
        let response = request(server.addr, get(target, &authority, None, None)).await;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(header_values(&response, "set-cookie").is_empty());
        assert!(!response.contains("tq_bootstrap"));
        assert!(!response.contains(launcher_secret.expose_for_launcher()));
    }
    for target in ["/api/v1/diagnostics", "/api/v1/mode"] {
        let response = request(server.addr, get(target, &authority, None, None)).await;
        assert!(response.starts_with("HTTP/1.1 401"), "{response}");
        assert!(header_values(&response, "set-cookie").is_empty());
        assert!(!response.contains("tq_bootstrap"));
        assert!(!response.contains(launcher_secret.expose_for_launcher()));
    }

    let bodyless_cookie_attempt = request(
        server.addr,
        format!(
            "POST /api/v1/session/bootstrap HTTP/1.1\r\nHost: {authority}\r\nOrigin: {origin}\r\nCookie: tq_bootstrap={}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            launcher_secret.expose_for_launcher()
        ),
    )
    .await;
    assert_safe_validation_problem(&bodyless_cookie_attempt);
    assert!(!bodyless_cookie_attempt.contains(launcher_secret.expose_for_launcher()));
    assert!(header_values(&bodyless_cookie_attempt, "set-cookie").is_empty());

    let guessed = request(
        server.addr,
        post(
            "/api/v1/session/bootstrap",
            &authority,
            Some(&origin),
            &format!(r#"{{"secret":"{}"}}"#, "a".repeat(64)),
        ),
    )
    .await;
    assert!(guessed.starts_with("HTTP/1.1 401"), "{guessed}");
    assert!(header_values(&guessed, "set-cookie").is_empty());
}

#[tokio::test]
async fn bootstrap_is_one_time_and_issues_only_the_canonical_cookie() {
    let secret = "one-time-bootstrap-test-secret";
    let server = start_server(secret).await;

    let established = exchange(&server, secret).await;
    assert!(established.starts_with("HTTP/1.1 200"), "{established}");
    let set_cookie = header_values(&established, "set-cookie");
    assert_eq!(set_cookie.len(), 1, "bootstrap issues one cookie header");
    let cookie = set_cookie[0];
    let credential = cookie
        .strip_prefix("tq_session=")
        .and_then(|value| value.strip_suffix("; HttpOnly; SameSite=Strict; Path=/api/v1"))
        .expect("canonical cookie name, flags and exact API path");
    assert_eq!(credential.len(), 64);
    assert!(credential.chars().all(|ch| ch.is_ascii_hexdigit()));
    assert_eq!(header_values(&established, "cache-control"), ["no-store"]);
    let body = response_body(&established);
    assert!(body.contains("\"session_id\":\"ses_"));
    assert!(body.contains("\"principal_id\":\"prn_owner_human\""));
    assert!(!body.contains(secret));
    assert!(!body.contains(credential));

    let reused = exchange(&server, secret).await;
    assert!(reused.starts_with("HTTP/1.1 401"), "{reused}");
    assert!(response_body(&reused).contains("\"code\":\"invalid_bootstrap_secret\""));
    assert!(!reused.contains(secret));
    assert!(!reused.contains(credential));
    assert!(header_values(&reused, "set-cookie").is_empty());

    let authority = server.addr.to_string();
    let cookie_pair = format!("tq_session={credential}");
    let current = request(
        server.addr,
        get("/api/v1/session", &authority, None, Some(&cookie_pair)),
    )
    .await;
    assert!(current.starts_with("HTTP/1.1 200"), "{current}");
    assert!(!current.contains(credential));
    assert!(header_values(&current, "set-cookie").is_empty());
}

#[tokio::test]
async fn problem_instances_never_echo_untrusted_request_paths() {
    let server = start_server("problem-instance-test-secret").await;

    let long_path = format!("/{}", "a".repeat(241));
    for target in ["/unsafe@credential-marker", long_path.as_str()] {
        let response = request(
            server.addr,
            get(target, "terminalq.attacker.invalid", None, None),
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 403"), "{response}");
        let body = response_body(&response);
        assert!(body.contains("\"instance\":\"/unknown\""), "{body}");
        assert!(
            !body.contains(target),
            "untrusted path echoed by problem: {body}"
        );
    }
}

#[tokio::test]
async fn session_cookie_parser_ignores_unrelated_valueless_segments_but_fails_closed() {
    let server = start_server("cookie-parser-test-secret").await;
    let established = exchange(&server, "cookie-parser-test-secret").await;
    let credential = header_values(&established, "set-cookie")[0]
        .split(';')
        .next()
        .and_then(|pair| pair.strip_prefix("tq_session="))
        .expect("session credential");
    let authority = server.addr.to_string();

    let accepted = request(
        server.addr,
        get(
            "/api/v1/session",
            &authority,
            None,
            Some(&format!("unrelated; tq_session={credential};")),
        ),
    )
    .await;
    assert!(accepted.starts_with("HTTP/1.1 200"), "{accepted}");

    for cookie in [
        format!("tq_session={credential}; tq_session={credential}"),
        "tq_session=".to_owned(),
        "tq_session; unrelated=ok".to_owned(),
    ] {
        let rejected = request(
            server.addr,
            get("/api/v1/session", &authority, None, Some(&cookie)),
        )
        .await;
        assert!(rejected.starts_with("HTTP/1.1 401"), "{rejected}");
    }
}

#[tokio::test]
async fn disallowed_host_origin_and_session_fail_closed_without_consuming_secret() {
    let secret = "host-origin-guard-test-secret";
    let server = start_server(secret).await;
    let authority = server.addr.to_string();
    let origin = format!("http://{authority}");
    let body = format!(r#"{{"secret":"{secret}"}}"#);

    let bad_host = request(
        server.addr,
        post(
            "/api/v1/session/bootstrap",
            "terminalq.attacker.invalid",
            Some("http://terminalq.attacker.invalid"),
            &body,
        ),
    )
    .await;
    assert!(bad_host.starts_with("HTTP/1.1 403"), "{bad_host}");
    assert!(bad_host.contains("\"code\":\"forbidden_host\""));
    assert!(!bad_host.contains(secret));

    let bad_origin = request(
        server.addr,
        post(
            "/api/v1/session/bootstrap",
            &authority,
            Some("http://localhost:9"),
            &body,
        ),
    )
    .await;
    assert!(bad_origin.starts_with("HTTP/1.1 403"), "{bad_origin}");
    assert!(bad_origin.contains("\"code\":\"forbidden_origin\""));
    assert!(!bad_origin.contains(secret));

    let missing_origin = request(
        server.addr,
        post("/api/v1/session/bootstrap", &authority, None, &body),
    )
    .await;
    assert!(
        missing_origin.starts_with("HTTP/1.1 403"),
        "{missing_origin}"
    );
    assert!(missing_origin.contains("\"code\":\"forbidden_origin\""));

    let established = exchange(&server, secret).await;
    assert!(established.starts_with("HTTP/1.1 200"), "{established}");
    let cookie = header_values(&established, "set-cookie")[0];
    let cookie_pair = cookie.split(';').next().expect("cookie pair");

    let unsigned = request(server.addr, get("/api/v1/session", &authority, None, None)).await;
    assert!(unsigned.starts_with("HTTP/1.1 401"), "{unsigned}");
    assert!(unsigned.contains("\"code\":\"unauthorized\""));

    let unknown_session = request(
        server.addr,
        get(
            "/api/v1/session",
            &authority,
            None,
            Some("tq_session=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        ),
    )
    .await;
    assert!(
        unknown_session.starts_with("HTTP/1.1 401"),
        "{unknown_session}"
    );

    let protected_bad_origin = request(
        server.addr,
        get(
            "/api/v1/session",
            &authority,
            Some("http://localhost:9"),
            Some(cookie_pair),
        ),
    )
    .await;
    assert!(
        protected_bad_origin.starts_with("HTTP/1.1 403"),
        "{protected_bad_origin}"
    );
    assert!(protected_bad_origin.contains("\"code\":\"forbidden_origin\""));

    let protected_bad_host = request(
        server.addr,
        get(
            "/api/v1/session",
            "example.invalid",
            Some(&origin),
            Some(cookie_pair),
        ),
    )
    .await;
    assert!(
        protected_bad_host.starts_with("HTTP/1.1 403"),
        "{protected_bad_host}"
    );
    assert!(protected_bad_host.contains("\"code\":\"forbidden_host\""));
}

#[tokio::test]
async fn credentials_are_not_accepted_in_urls_or_exposed_by_public_surfaces() {
    let secret = "credential-hygiene-test-secret";
    let server = start_server(secret).await;
    let authority = server.addr.to_string();
    let origin = format!("http://{authority}");

    let query_attempt = request(
        server.addr,
        post(
            &format!("/api/v1/session/bootstrap?secret={secret}"),
            &authority,
            Some(&origin),
            "{}",
        ),
    )
    .await;
    assert_safe_validation_problem(&query_attempt);
    assert!(!query_attempt.contains(secret));
    assert!(header_values(&query_attempt, "set-cookie").is_empty());

    let malformed = request(
        server.addr,
        post("/api/v1/session/bootstrap", &authority, Some(&origin), "{"),
    )
    .await;
    assert_safe_validation_problem(&malformed);

    let private_marker = "PRIVATE-UNKNOWN-FIELD-VALUE";
    let unknown_field = request(
        server.addr,
        post(
            "/api/v1/session/bootstrap",
            &authority,
            Some(&origin),
            &format!(r#"{{"secret":"{secret}","unexpected":"{private_marker}"}}"#),
        ),
    )
    .await;
    assert_safe_validation_problem(&unknown_field);
    assert!(!unknown_field.contains(private_marker));
    assert!(!unknown_field.contains(secret));

    let established = exchange(&server, secret).await;
    assert!(established.starts_with("HTTP/1.1 200"), "{established}");
    let cookie = header_values(&established, "set-cookie")[0];
    let credential = cookie
        .split(';')
        .next()
        .and_then(|pair| pair.strip_prefix("tq_session="))
        .expect("session credential");

    for target in ["/", "/api/v1/health", "/api/v1/diagnostics", "/api/v1/mode"] {
        let response = request(server.addr, get(target, &authority, None, None)).await;
        assert!(!response.contains(secret), "secret leaked by {target}");
        assert!(
            !response.contains(credential),
            "session credential leaked by {target}"
        );
        assert!(header_values(&response, "set-cookie").is_empty());
    }
}
