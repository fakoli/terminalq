mod access_requests;
#[cfg(unix)]
mod test_bed;
mod website;
use super::*;
use crate::config::{AppConfig, Mode};
use std::time::Duration;
use terminalq_store::preferences::PreferenceStore;
use tokio::sync::mpsc::UnboundedReceiver;

const ADDRESS: &str = "reader@example.test";

fn code(message: &Message) -> &str {
    // No assertion includes the message, address, password or verification code.
    let code = message.text.lines().nth(2).unwrap();
    assert!(code.len() == 10 && code.bytes().all(|ch| ch.is_ascii_hexdigit()));
    assert!(!message.text.lines().next().unwrap().contains(code));
    let url = message
        .text
        .split_whitespace()
        .find(|part| part.starts_with("http"))
        .unwrap();
    assert!(!url.contains(['?', '#']) && !url.contains(code));
    code
}

struct Workspace {
    _temporary: tempfile::TempDir,
    config: AppConfig,
    password: String,
    accounts: Accounts,
    inbox: UnboundedReceiver<Message>,
}

async fn workspace(port: u16) -> Workspace {
    test_directory(port, None).await
}

async fn test_directory(port: u16, cli: Option<std::ffi::OsString>) -> Workspace {
    let root = tempfile::tempdir().unwrap();
    let config = AppConfig::new(root.path(), Mode::Synthetic);
    if let Some(binary) = cli {
        let setup = std::process::Command::new(binary)
            .args(["setup", "--mode", "synthetic", "--home"])
            .arg(&config.home)
            .output()
            .unwrap();
        assert!(
            setup.status.success(),
            "Prepare the synthetic test workspace"
        );
    }
    std::fs::create_dir_all(config.active_root()).unwrap();
    let path = config.active_root().join("accounts.sqlite3");
    std::fs::File::create_new(&path).unwrap();
    let password = random_token(24).unwrap();
    Accounts::enroll(&path, "alex", "Alex Rivera", password.clone())
        .await
        .unwrap();
    let pool = terminalq_store::startup::open_local(&config.store_path(), true)
        .await
        .unwrap();
    let mut accounts = Accounts::open(&path, PreferenceStore::new(pool))
        .await
        .unwrap()
        .with_browser_access(Mode::Synthetic, true, port, None)
        .unwrap();
    assert!(!accounts.email_enabled());
    let (mailer, inbox) = Mailer::inbox(format!("http://localhost:{port}"));
    accounts.mailer = Some(mailer);
    Workspace {
        _temporary: root,
        config,
        password,
        accounts,
        inbox,
    }
}

#[test]
fn mailbox_input_is_a_single_address() {
    for address in [ADDRESS, "a+b@example.test", "x.y@foo.example.test"] {
        assert!(valid_email(address));
    }
    for address in [
        "",
        "user",
        "a@host",
        "a@b@c.test",
        "a@host.test:443",
        "x@y.test,b@z.test",
        "Alex <user@example.test>",
        "a..b@host.test",
        "a@host.test\r\nCc: a@other.test",
        "x@host.test/path",
        "é@host.test",
        "a@host.test ",
        "person@127.0.0.1",
    ] {
        assert!(!valid_email(address));
    }
}

#[test]
fn newest_only_codes_have_attempt_time_and_recipient_limits() {
    let target = || Target {
        principal: "member".to_owned(),
        username: "reader".to_owned(),
        revision: 1,
        address: ADDRESS.to_owned(),
        purpose: Purpose::Setup,
        session: None,
    };
    let mut state = Challenges::default();
    let origin = "https://workspace.example.test";
    let now = Instant::now();
    let seconds = Duration::from_secs;
    let old = state
        .prepare(origin, target(), now - seconds(60))
        .unwrap()
        .unwrap();
    assert!(
        state
            .prepare(origin, target(), now - seconds(1))
            .unwrap()
            .is_none()
    );
    let latest = state.prepare(origin, target(), now).unwrap().unwrap();
    let attempt = |state: &mut Challenges, input: &str| {
        state.take("member", Purpose::Setup, None, input, RECOVERY)
    };
    assert!(attempt(&mut state, code(&old)).is_err());
    assert!(attempt(&mut state, code(&latest).to_uppercase().as_str()).is_ok());
    assert!(attempt(&mut state, code(&latest)).is_err());
    let mut state = Challenges::default();
    let expired = state
        .prepare(origin, target(), now - seconds(3600))
        .unwrap()
        .unwrap();
    assert!(attempt(&mut state, code(&expired)).is_err());
    let fresh = state.prepare(origin, target(), now).unwrap().unwrap();
    for _ in 0..5 {
        assert!(attempt(&mut state, "").is_err());
    }
    assert!(attempt(&mut state, code(&fresh)).is_err());
    for n in 1..8 {
        assert!(
            state
                .prepare(origin, target(), now + seconds(60 * n))
                .unwrap()
                .is_some()
        );
    }
    let mut another = target();
    another.principal = "different".to_owned();
    another.address = ADDRESS.to_uppercase();
    assert!(
        state
            .prepare(origin, another, now + seconds(480))
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn setup_recovery_and_forced_reset_do_not_create_rooms_or_reuse_codes() {
    let Workspace {
        _temporary,
        accounts,
        mut inbox,
        ..
    } = workspace(7313).await;
    let auth = AuthState::disabled(Mode::Synthetic);
    assert!(matches!(
        accounts
            .invite_account("reader", "Reader", ADDRESS.into())
            .await,
        Ok(Delivery::Accepted)
    ));
    let setup = inbox.try_recv().unwrap();
    assert!(setup.to[0] == ADDRESS);
    let id = accounts.mail_directory().await.unwrap()["setup"][0]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(matches!(
        accounts.resend_setup(&id).await,
        Ok(Delivery::Limited)
    ));
    assert!(accounts.send_recovery("unknown").await.is_err());
    assert!(inbox.try_recv().is_err());
    let password = random_token(20).unwrap();
    assert!(
        accounts
            .complete_recovery(&auth, "alex", code(&setup), password.clone())
            .await
            .is_err()
    );
    accounts
        .complete_recovery(&auth, "reader", code(&setup), password.clone())
        .await
        .unwrap();
    assert!(
        accounts
            .complete_recovery(&auth, "reader", code(&setup), password.clone())
            .await
            .is_err()
    );
    assert!(accounts.resend_setup(&id).await.is_err());
    let member = accounts
        .login(&auth, "reader", password.clone(), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(member.session.principal.role, "member");
    assert!(accounts.security(&member.session).await.unwrap()["email"] == ADDRESS);
    assert!(
        !accounts
            .mail_directory()
            .await
            .unwrap()
            .to_string()
            .contains(ADDRESS)
    );
    assert!(
        !serde_json::to_string(&accounts.list().await.unwrap())
            .unwrap()
            .contains(ADDRESS)
    );
    let memberships: i64 =
        sqlx::query_scalar("SELECT count(*) FROM room_invitations WHERE invitee_principal_id=?")
            .bind(&id)
            .fetch_one(accounts.preferences.pool())
            .await
            .unwrap();
    assert_eq!(memberships, 0);
    accounts.send_recovery(" READER ").await.unwrap();
    let reset = inbox.try_recv().unwrap();
    assert!(auth.session_active(&member.session));
    let replacement = random_token(20).unwrap();
    accounts
        .complete_recovery(&auth, "reader", code(&reset), replacement.clone())
        .await
        .unwrap();
    assert!(!auth.session_active(&member.session));
    assert!(
        accounts
            .login(&auth, "reader", password, None)
            .await
            .is_err()
    );
    assert!(
        accounts
            .login(&auth, "reader", replacement, None)
            .await
            .unwrap()
            .is_some()
    );
    accounts
        .update(&auth, &id, 3, None, Some(random_token(24).unwrap()))
        .await
        .unwrap();
    assert!(accounts.send_recovery("reader").await.is_err());
    assert!(accounts.resend_setup(&id).await.is_err());
    assert!(inbox.try_recv().is_err());
}

#[tokio::test]
async fn verification_and_elevation_are_session_specific_and_cannot_reset_passwords() {
    let Workspace {
        _temporary,
        accounts,
        password,
        mut inbox,
        ..
    } = workspace(7314).await;
    let auth = AuthState::disabled(Mode::Synthetic);
    let owner = accounts
        .login(&auth, "alex", password.clone(), None)
        .await
        .unwrap()
        .unwrap()
        .session;
    let other = accounts
        .login(&auth, "alex", password.clone(), None)
        .await
        .unwrap()
        .unwrap()
        .session;
    assert!(
        accounts
            .verify_address(&auth, &owner, None, ADDRESS.into())
            .await
            .is_err()
    );
    assert!(inbox.try_recv().is_err());
    accounts
        .verify_address(&auth, &owner, Some(password.clone()), ADDRESS.into())
        .await
        .unwrap();
    let verify = inbox.try_recv().unwrap();
    assert!(accounts.security(&owner).await.unwrap()["email"].is_null());
    assert!(
        accounts
            .confirm_code(&auth, &other, code(&verify), false)
            .await
            .is_err()
    );
    assert!(
        accounts
            .confirm_code(&auth, &owner, code(&verify), true)
            .await
            .is_err()
    );
    accounts
        .confirm_code(&auth, &owner, code(&verify), false)
        .await
        .unwrap();
    assert_eq!(
        accounts.security(&owner).await.unwrap()["verification"],
        "confirmed"
    );
    assert_eq!(
        accounts.security(&other).await.unwrap()["verification"],
        "email"
    );
    let site = accounts.relying_party.as_ref().unwrap();
    assert!(
        accounts
            .start_registration(&auth, &other, site, Some(password.clone()), "Phone".into())
            .await
            .is_err()
    );
    assert!(
        accounts
            .remove_email(&auth, &other, Some(password))
            .await
            .is_err()
    );
    accounts.request_elevation(&other).await.unwrap();
    let elevated = inbox.try_recv().unwrap();
    assert!(
        accounts
            .complete_recovery(&auth, "alex", code(&elevated), random_token(24).unwrap())
            .await
            .is_err()
    );
    assert!(
        accounts
            .confirm_code(&auth, &owner, code(&elevated), true)
            .await
            .is_err()
    );
    accounts
        .confirm_code(&auth, &other, code(&elevated), true)
        .await
        .unwrap();
    assert!(
        accounts
            .confirm_code(&auth, &other, code(&elevated), true)
            .await
            .is_err()
    );
    for confirmed in [&owner, &other] {
        assert_eq!(
            accounts.security(confirmed).await.unwrap()["verification"],
            "confirmed"
        );
    }
    accounts
        .start_registration(&auth, &other, site, None, "Phone".into())
        .await
        .unwrap();
    accounts.send_recovery("alex").await.unwrap();
    let recovery = inbox.try_recv().unwrap();
    accounts.remove_email(&auth, &other, None).await.unwrap();
    assert!(
        accounts
            .complete_recovery(&auth, "alex", code(&recovery), random_token(24).unwrap())
            .await
            .is_err()
    );
    assert_eq!(
        accounts.security(&owner).await.unwrap()["verification"],
        "password"
    );
}

#[tokio::test]
async fn failed_delivery_leaves_one_recoverable_pending_account() {
    let Workspace {
        _temporary,
        accounts,
        inbox,
        config,
        ..
    } = workspace(7315).await;
    drop(inbox);
    assert!(matches!(
        accounts
            .invite_account("reader", "Reader", ADDRESS.into())
            .await,
        Ok(Delivery::Failed)
    ));
    assert!(
        accounts
            .invite_account("reader", "Reader", ADDRESS.into())
            .await
            .is_err()
    );
    let state = accounts.mail_directory().await.unwrap();
    let id = state["setup"][0].as_str().unwrap();
    let path = config.active_root().join("accounts.sqlite3");
    let store = accounts.preferences.clone();
    drop(accounts);
    let mut reopened = Accounts::open(&path, store).await.unwrap();
    let (mailer, mut inbox) = Mailer::inbox("http://localhost:7315".into());
    reopened.mailer = Some(mailer);
    assert!(matches!(
        reopened.resend_setup(id).await,
        Ok(Delivery::Accepted)
    ));
    let setup = inbox.try_recv().unwrap();
    let auth = AuthState::disabled(Mode::Synthetic);
    reopened
        .update(&auth, id, 1, Some(false), None)
        .await
        .unwrap();
    assert!(reopened.resend_setup(id).await.is_err());
    assert!(reopened.send_recovery("reader").await.is_err());
    reopened
        .update(&auth, id, 2, Some(true), None)
        .await
        .unwrap();
    assert!(
        reopened
            .complete_recovery(&auth, "reader", code(&setup), random_token(24).unwrap())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn public_recovery_and_options_do_not_disclose_account_state_or_create_sessions() {
    use crate::health::LiveDependencies;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let Workspace {
        _temporary,
        config,
        accounts,
        mut inbox,
        ..
    } = workspace(7316).await;
    accounts
        .invite_account("reader", "Reader", ADDRESS.into())
        .await
        .unwrap();
    let setup = inbox.try_recv().unwrap();
    accounts
        .complete_recovery(
            &AuthState::disabled(Mode::Synthetic),
            "reader",
            code(&setup),
            random_token(24).unwrap(),
        )
        .await
        .unwrap();
    let auth = AuthState::for_accounts(Mode::Synthetic, accounts);
    let app = crate::server::router_with_auth(config, LiveDependencies::default(), auth);
    let request = |method: &str, path: &str, body: String| {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("Host", "localhost:7316")
            .header("Origin", "http://localhost:7316")
            .header("Content-Type", "application/json")
            .body(Body::from(body))
            .unwrap();
        app.clone().oneshot(request)
    };
    let path = "/api/v1/session/recovery/request";
    // Known, limited, no email and unknown users all get the same public reply.
    for name in ["reader", "reader", "alex", "missing"] {
        let response = request("POST", path, json!({"username":name}).to_string())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert!(!response.headers().contains_key("set-cookie"));
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert!(serde_json::from_slice::<Value>(&body).unwrap() == json!({"ok":true}));
    }
    let delivered = tokio::time::timeout(Duration::from_secs(3), inbox.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(delivered.to[0] == ADDRESS && delivered.subject.contains("Reset"));
    let response = request("GET", "/api/v1/session/options", String::new())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert!(
        serde_json::from_slice::<Value>(&body).unwrap()
            == json!({"email_enabled":true, "passkey_site":"localhost"})
    );
    for (uri, body) in [
        (path, r#"{"username":"alex","username":"reader"}"#),
        (path, r#"{"username":"alex","extra":true}"#),
        (
            "/api/v1/session/recovery/request?source=other",
            r#"{"username":"reader"}"#,
        ),
    ] {
        let response = request("POST", uri, body.into()).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            response.headers()["content-type"],
            "application/problem+json"
        );
        assert!(!response.headers().contains_key("set-cookie"));
    }
    for path in ["/api/v1/session/security", "/api/v1/accounts/mail"] {
        let response = request("GET", path, String::new()).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    assert!(inbox.try_recv().is_err());
}

/// Browser-only fixture. The test process is the sole recipient. There is no
/// development mail route, file outbox or inbox switch in the shipped binary.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "Run scripts/test-e2e --account-email after building the web client"]
async fn email_browser_journey() {
    use crate::health::LiveDependencies;
    use crate::server::{bind, serve_on_with_auth};
    use std::io::Write;
    use std::process::{Command, Stdio};

    let (listener, address) = bind(0).await.unwrap();
    let Workspace {
        _temporary,
        config,
        password,
        accounts,
        mut inbox,
    } = test_directory(
        address.port(),
        Some(std::env::var_os("TERMINALQ_TQ_BIN").expect("Run scripts/test-e2e --account-email")),
    )
    .await;
    let mut accounts = accounts;
    let website = website::start(&mut accounts, address.port()).await;
    #[cfg(unix)]
    let controller = test_bed::browser_controller(&config, &mut accounts);
    let preferences = accounts.preferences.clone();
    let auth = AuthState::for_accounts(Mode::Synthetic, accounts);
    let server = tokio::spawn(serve_on_with_auth(
        listener,
        config,
        LiveDependencies::default(),
        auth,
        preferences,
    ));
    let mut browser = Command::new("node")
        .current_dir(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/web"))
        .arg("e2e/account-email.mjs")
        .env_remove("DEBUG")
        .env_remove("PWDEBUG")
        .stdin(Stdio::piped())
        .spawn()
        .expect("start account browser verification");
    let mut pipe = browser.stdin.take().unwrap();
    writeln!(
        pipe,
        "{}",
        json!({"origin":format!("http://localhost:{}",address.port()),"website":website,"password":password,"testBed":cfg!(unix)})
    )
    .unwrap();
    let pump = tokio::spawn(async move {
        while let Some(message) = inbox.recv().await {
            if writeln!(pipe, "{}", serde_json::to_string(&message).unwrap()).is_err() {
                break;
            }
        }
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = browser.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() >= Duration::from_secs(210) {
            let _ = browser.kill();
            let _ = browser.wait();
            panic!("Browser verification timed out");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    pump.abort();
    server.abort();
    assert!(status.success(), "The account email journey failed");
    #[cfg(unix)]
    tokio::time::timeout(Duration::from_secs(5), controller)
        .await
        .unwrap()
        .unwrap();
}
