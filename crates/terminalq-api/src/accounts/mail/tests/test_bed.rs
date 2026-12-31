use super::*;
use crate::accounts::test_bed::PATH;
use crate::health::LiveDependencies;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use std::os::unix::fs::PermissionsExt;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixListener,
};
use tower::ServiceExt;

const REV: &str = "aabbccddeeff00112233445566778899";

fn enable(test: &mut Workspace) -> UnixListener {
    let root = &test.config.home;
    std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = root.join("test-bed.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
    test.accounts.test_bed = Some(socket);
    listener
}

async fn exchange(listener: &UnixListener, expected: &str, reply: &[u8]) {
    let (mut peer, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let mut command = Vec::new();
    peer.read_to_end(&mut command).await.unwrap();
    assert!(
        command == expected.as_bytes(),
        "Only a fixed command with scope and revision leaves the app"
    );
    peer.write_all(reply).await.unwrap();
}

async fn visit(app: &Router, credential: &str, body: Option<Value>, status: StatusCode) -> Value {
    let mut request = Request::builder()
        .method(if body.is_some() { "POST" } else { "GET" })
        .uri(PATH)
        .header("Host", "localhost:7316")
        .header("Origin", "http://localhost:7316")
        .header("Content-Type", "application/json");
    if !credential.is_empty() {
        request = request.header("cookie", format!("tq_session={credential}"));
    }
    let request = request
        .body(body.map_or_else(Body::empty, |v| Body::from(v.to_string())))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), status);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

fn reset(scope: &str) -> Value {
    json!({"scope":scope,"revision":REV,"confirmation":"RESET"})
}

#[tokio::test]
async fn test_bed_is_absent_by_default_and_rejects_missing_or_member_sessions() {
    let mut test = workspace(7316).await;
    let auth = AuthState::disabled(Mode::Synthetic);
    let account = test
        .accounts
        .login(&auth, "alex", test.password.clone(), None)
        .await
        .unwrap()
        .unwrap();
    assert!(
        test.accounts
            .security(&account.session)
            .await
            .unwrap()
            .get("test_bed")
            .is_none()
    );
    assert!(
        test.accounts
            .preview_reset(&auth, &account.session)
            .await
            .is_err()
    );
    let _listener = enable(&mut test);
    let auth = AuthState::for_accounts(Mode::Synthetic, test.accounts);
    let accounts = auth.accounts.as_ref().unwrap();
    let member = accounts
        .create_member("reader", "Reader", random_token(24).unwrap(), None)
        .await
        .unwrap()
        .sign_in(&auth)
        .unwrap();
    assert!(
        accounts
            .security(&member.session)
            .await
            .unwrap()
            .get("test_bed")
            .is_none()
    );
    assert!(
        accounts
            .preview_reset(&auth, &member.session)
            .await
            .is_err()
    );
    let app = crate::server::router_with_auth(test.config, LiveDependencies::default(), auth);
    for body in [None, Some(reset("owner_only"))] {
        visit(&app, "", body.clone(), StatusCode::UNAUTHORIZED).await;
        visit(&app, &member.credential, body, StatusCode::FORBIDDEN).await;
    }
}

#[tokio::test]
async fn test_bed_private_protocol_preview_and_guarded_reset() {
    let mut test = workspace(7316).await;
    let listener = enable(&mut test);
    let auth = AuthState::for_accounts(Mode::Synthetic, test.accounts);
    let accounts = auth.accounts.as_ref().unwrap();
    let owner = accounts
        .login(&auth, "alex", test.password.clone(), None)
        .await
        .unwrap()
        .unwrap();
    assert!(accounts.security(&owner.session).await.unwrap()["test_bed"] == true);
    let app =
        crate::server::router_with_auth(test.config, LiveDependencies::default(), auth.clone());
    let credential = &owner.credential;
    for (field, value) in [
        ("scope", json!("all")),
        ("revision", json!("old")),
        ("confirmation", json!("reset")),
        ("password", Value::Null),
        ("command", json!("preview")),
    ] {
        let mut wrong = reset("owner_only");
        wrong[field] = value;
        visit(&app, credential, Some(wrong), StatusCode::BAD_REQUEST).await;
    }
    visit(
        &app,
        credential,
        Some(reset("owner_only")),
        StatusCode::BAD_REQUEST,
    )
    .await;
    let raw = include_bytes!("../../../../../../contracts/examples/test-bed-preview.json");
    let agent = tokio::spawn(async move {
        exchange(&listener, "preview\n", raw).await;
        exchange(&listener, &format!("reset desk {REV}\n"), b"changed\n").await;
        exchange(
            &listener,
            &format!("reset owner_only {REV}\n"),
            b"scheduled\n",
        )
        .await;
    });
    let preview = visit(&app, credential, None, StatusCode::OK).await;
    assert_eq!(preview, serde_json::from_slice::<Value>(raw).unwrap());
    let mut command = reset("desk");
    command["password"] = json!(test.password);
    visit(&app, credential, Some(command), StatusCode::CONFLICT).await;

    // Once the owner has verified an address, even the correct password in
    // another session cannot authorize a reset in place of a confirmation.
    let other = accounts
        .login(&auth, "alex", test.password.clone(), None)
        .await
        .unwrap()
        .unwrap();
    accounts
        .verify_address(
            &auth,
            &owner.session,
            Some(test.password.clone()),
            ADDRESS.into(),
        )
        .await
        .unwrap();
    let message = test.inbox.try_recv().unwrap();
    accounts
        .confirm_code(&auth, &owner.session, code(&message), false)
        .await
        .unwrap();
    let mut wrong = reset("desk");
    wrong["password"] = json!(test.password);
    visit(
        &app,
        &other.credential,
        Some(wrong),
        StatusCode::BAD_REQUEST,
    )
    .await;
    let result = visit(
        &app,
        credential,
        Some(reset("owner_only")),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(result, json!({"ok":true}));
    agent.await.unwrap();
    auth.revoke_sessions(&owner.session.principal.principal_id, None)
        .unwrap();
    visit(
        &app,
        credential,
        Some(reset("desk")),
        StatusCode::UNAUTHORIZED,
    )
    .await;
}

#[tokio::test]
async fn test_bed_rejects_missing_public_malformed_or_oversize_controller() {
    let mut test = workspace(7316).await;
    let listener = enable(&mut test);
    let file = test.accounts.test_bed.clone().unwrap();
    let auth = AuthState::for_accounts(Mode::Synthetic, test.accounts);
    let accounts = auth.accounts.as_ref().unwrap();
    let owner = accounts
        .login(&auth, "alex", test.password, None)
        .await
        .unwrap()
        .unwrap();
    let app = crate::server::router_with_auth(test.config, LiveDependencies::default(), auth);
    let agent = tokio::spawn(async move {
        exchange(&listener, "preview\n", b"{}").await;
        exchange(&listener, "preview\n", &[b' '; 513]).await;
        listener
    });
    for _ in 0..2 {
        visit(
            &app,
            &owner.credential,
            None,
            StatusCode::SERVICE_UNAVAILABLE,
        )
        .await;
    }
    let _listener = agent.await.unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o666)).unwrap();
    visit(
        &app,
        &owner.credential,
        None,
        StatusCode::SERVICE_UNAVAILABLE,
    )
    .await;
    std::fs::remove_file(file).unwrap();
    visit(
        &app,
        &owner.credential,
        None,
        StatusCode::SERVICE_UNAVAILABLE,
    )
    .await;
}

// Browser fixture for the local controller boundary. No lifecycle command,
// account files or external messages are passed to it.
pub(super) fn browser_controller(
    config: &AppConfig,
    accounts: &mut Accounts,
) -> tokio::task::JoinHandle<()> {
    let root = &config.home;
    std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = root.join("test-bed.sock");
    let listener = UnixListener::bind(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    accounts.test_bed = Some(path);
    tokio::spawn(async move {
        let preview = include_bytes!("../../../../../../contracts/examples/test-bed-preview.json");
        for (command, result) in [
            ("preview\n".to_owned(), preview.as_slice()),
            ("preview\n".to_owned(), preview.as_slice()),
            (format!("reset desk {REV}\n"), b"changed\n".as_slice()),
            ("preview\n".to_owned(), preview.as_slice()),
            ("preview\n".to_owned(), preview.as_slice()),
            (
                format!("reset owner_only {REV}\n"),
                b"scheduled\n".as_slice(),
            ),
        ] {
            let (mut peer, _) = listener.accept().await.unwrap();
            let mut data = Vec::new();
            peer.read_to_end(&mut data).await.unwrap();
            assert!(
                data == command.as_bytes(),
                "Unexpected controller operation"
            );
            peer.write_all(result).await.unwrap();
        }
    })
}
