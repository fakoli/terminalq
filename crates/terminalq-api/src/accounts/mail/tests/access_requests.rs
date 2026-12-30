use super::*;
use crate::{
    accounts::access_requests::{APPROVE, DECLINE, INTAKE, Inquiry, LIST, RequestSite},
    health::LiveDependencies,
};
use axum::{
    body::Body,
    http::{Request, StatusCode, request::Builder},
};
use http_body_util::BodyExt;
use tower::ServiceExt;

const SITE: &str = "https://site.example.test";
const HOST: &str = "localhost:7317";

fn enable(accounts: &mut Accounts) {
    accounts.request_site = Some(RequestSite::new(HOST.into(), vec![SITE.into()]));
}

fn request(method: &str, path: &str, origin: &str) -> Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .header("Host", HOST)
        .header("Origin", origin)
}

fn submission(address: &str, reason: &str) -> Value {
    json!({"display_name":"Reader", "email":address, "reason":reason})
}

fn inquiry(address: &str, reason: &str) -> Inquiry {
    serde_json::from_value(submission(address, reason)).unwrap()
}

#[tokio::test]
async fn anonymous_form_has_one_opt_in_cross_origin_destination() {
    let Workspace {
        _temporary,
        config,
        mut accounts,
        mut inbox,
        ..
    } = workspace(7317).await;
    let router = |accounts| {
        crate::server::router_with_auth(
            config.clone(),
            LiveDependencies::default(),
            AuthState::for_accounts(Mode::Synthetic, accounts),
        )
    };
    let body = submission(ADDRESS, "Compare notes.").to_string();
    let submit = || request("POST", INTAKE, SITE).header("Content-Type", "application/json");
    let before = router(workspace(7317).await.accounts)
        .oneshot(submit().body(Body::from(body.clone())).unwrap())
        .await
        .unwrap();
    assert!(!before.status().is_success());
    assert!(!before.headers().contains_key("access-control-allow-origin"));

    enable(&mut accounts);
    let app = router(accounts);
    let options =
        |path| request("OPTIONS", path, SITE).header("Access-Control-Request-Method", "POST");
    let preflight = app
        .clone()
        .oneshot(
            options(INTAKE)
                .header("Access-Control-Request-Headers", "content-type")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(preflight.status(), StatusCode::NO_CONTENT);
    assert_eq!(preflight.headers()["access-control-allow-origin"], SITE);
    assert_eq!(preflight.headers()["access-control-allow-methods"], "POST");
    assert_eq!(
        preflight.headers()["access-control-allow-headers"],
        "Content-Type"
    );
    assert!(
        !preflight
            .headers()
            .contains_key("access-control-allow-credentials")
    );

    for builder in [
        request("POST", INTAKE, "https://other.example.test"),
        request("GET", INTAKE, SITE),
        submit().header("Host", HOST),
        submit().header("Origin", SITE),
        submit().header("Cookie", "unrelated"),
        submit().header("Authorization", "unexpected"),
        submit().header("X-TQ-Session-Id", "unexpected"),
        submit().header("X-Principal-Id", "unexpected"),
        options(INTAKE).header(
            "Access-Control-Request-Headers",
            "content-type, authorization",
        ),
        options(LIST).header("Access-Control-Request-Headers", "content-type"),
        request("GET", LIST, SITE),
        request("POST", APPROVE, SITE),
        request("POST", DECLINE, SITE),
    ] {
        let reply = app
            .clone()
            .oneshot(builder.body(Body::from(body.clone())).unwrap())
            .await
            .unwrap();
        assert!(!reply.status().is_success());
        assert!(!reply.headers().contains_key("access-control-allow-origin"));
        assert!(!reply.headers().contains_key("set-cookie"));
    }
    for malformed in [
        body.replace("Reader", " "),
        body.replace("Reader", "R\\u202eeader"),
        body.replace("Reader", "Reader\",\"room_id\":\"room"),
        body.replace("Reader", "Reader\",\"display_name\":\"Second"),
        body.replace("Compare notes.", "First.\\r\\nSecond."),
        body.replace("Compare notes.", "First.\\rSecond."),
        body.replace("Compare notes.", &"x".repeat(361)),
        body.replace("Reader", &"x".repeat(4096)),
        body.replace(ADDRESS, "not-an-email"),
    ] {
        let response = app
            .clone()
            .oneshot(submit().body(Body::from(malformed)).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert_eq!(response.headers()["access-control-allow-origin"], SITE);
    }
    for _ in 0..2 {
        let response = app
            .clone()
            .oneshot(submit().body(Body::from(body.clone())).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        assert_eq!(headers["access-control-allow-origin"], SITE);
        assert_eq!(headers["cache-control"], "no-store");
        assert!(!headers.contains_key("access-control-allow-credentials"));
        assert!(!headers.contains_key("set-cookie"));
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert!(serde_json::from_slice::<Value>(&bytes).unwrap() == json!({"ok":true}));
    }
    assert!(inbox.try_recv().is_err());
}

#[tokio::test]
async fn repeated_decisions_cannot_change_a_recipient_or_send_twice() {
    let Workspace {
        _temporary,
        mut accounts,
        password,
        mut inbox,
        ..
    } = workspace(7318).await;
    enable(&mut accounts);
    let auth = AuthState::disabled(Mode::Synthetic);
    let owner = accounts
        .login(&auth, "alex", password, None)
        .await
        .unwrap()
        .unwrap()
        .session;
    accounts
        .request_access(inquiry(ADDRESS, "Original."))
        .await
        .unwrap();
    accounts
        .request_access(inquiry("READER@example.test", "Repeated."))
        .await
        .unwrap();
    let pending = accounts.pending_requests().await.unwrap();
    assert_eq!(pending.len(), 1);
    let id = &pending[0].request_id;
    let Err(conflict) = accounts
        .approve_request(&auth, &owner, id, "alex", "Reader")
        .await
    else {
        panic!("A duplicate username must keep the request pending");
    };
    assert_eq!(conflict.status(), StatusCode::BAD_REQUEST);
    assert_eq!(conflict.instance(), APPROVE);
    assert!(accounts.pending_requests().await.unwrap()[0].request_id == *id);
    assert!(inbox.try_recv().is_err());
    let approve = || accounts.approve_request(&auth, &owner, id, "reader", "Reader");
    let (first, second) = tokio::join!(approve(), approve());
    assert!(matches!(
        (first, second),
        (Ok(Delivery::Accepted), Err(_)) | (Err(_), Ok(Delivery::Accepted))
    ));
    assert!(accounts.decline_request(id).await.is_err());
    accounts
        .request_access(inquiry("READER@example.test", "Already a member."))
        .await
        .unwrap();
    assert!(accounts.pending_requests().await.unwrap().is_empty());
    let only = inbox.try_recv().unwrap();
    assert!(only.to.len() == 1 && only.to[0] == ADDRESS && only.subject.contains("Set up"));
    assert!(inbox.try_recv().is_err());
}

#[tokio::test]
async fn pending_survives_restart_and_failed_delivery_recovers_by_resending() {
    let Workspace {
        _temporary,
        config,
        mut accounts,
        password,
        inbox,
        ..
    } = workspace(7319).await;
    enable(&mut accounts);
    accounts
        .request_access(inquiry(ADDRESS, "Compare filings."))
        .await
        .unwrap();
    let pending = accounts.pending_requests().await.unwrap();
    let id = &pending[0].request_id;
    let path = config.active_root().join("accounts.sqlite3");
    let store = accounts.preferences.clone();
    drop(accounts);
    drop(inbox);
    let mut reopened = Accounts::open(&path, store.clone()).await.unwrap();
    let auth = AuthState::disabled(Mode::Synthetic);
    let owner = reopened
        .login(&auth, "alex", password, None)
        .await
        .unwrap()
        .unwrap()
        .session;
    assert!(
        reopened
            .approve_request(&auth, &owner, id, "reader", "Reader")
            .await
            .is_err()
    );
    assert_eq!(reopened.pending_requests().await.unwrap().len(), 1);
    enable(&mut reopened);
    reopened.mailer = Some(Mailer::inbox("http://localhost:7319".into()).0);
    assert!(matches!(
        reopened
            .approve_request(&auth, &owner, id, "reader", "Reader")
            .await,
        Ok(Delivery::Failed)
    ));
    assert!(reopened.pending_requests().await.unwrap().is_empty());
    let state = reopened.mail_directory().await.unwrap();
    assert_eq!(state["setup"].as_array().unwrap().len(), 1);
    drop(reopened);
    let mut recovered = Accounts::open(&path, store).await.unwrap();
    let (mailer, mut inbox) = Mailer::inbox("http://localhost:7319".into());
    recovered.mailer = Some(mailer);
    assert!(matches!(
        recovered
            .resend_setup(state["setup"][0].as_str().unwrap())
            .await,
        Ok(Delivery::Accepted)
    ));
    assert!(inbox.try_recv().unwrap().to[0] == ADDRESS);
}

async fn expect_same_receipt(router: &axum::Router, addresses: &[&str], status: StatusCode) {
    let mut first = None;
    for address in addresses {
        let body = submission(address, "Compare notes.").to_string();
        let reply = router
            .clone()
            .oneshot(
                request("POST", INTAKE, SITE)
                    .header("Content-Type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(reply.status(), status);
        assert_eq!(reply.headers()["cache-control"], "no-store");
        assert_eq!(reply.headers()["access-control-allow-origin"], SITE);
        let bytes = reply.into_body().collect().await.unwrap().to_bytes();
        assert!(&bytes == first.get_or_insert_with(|| bytes.clone()));
    }
}

#[tokio::test]
async fn queue_limit_and_expiry_apply_before_an_owner_decision() {
    let Workspace {
        _temporary,
        mut accounts,
        password,
        mut inbox,
        ..
    } = workspace(7320).await;
    enable(&mut accounts);
    let auth = AuthState::disabled(Mode::Synthetic);
    let session = accounts
        .login(&auth, "alex", password, None)
        .await
        .unwrap()
        .unwrap()
        .session;
    let existing = "member@example.test";
    accounts
        .invite_account("member", "Member", existing.into())
        .await
        .unwrap();
    assert!(inbox.try_recv().is_ok());
    let accounts = std::sync::Arc::new(accounts);
    let router = crate::account_routes::public_router(accounts.clone()).unwrap();
    // Populate the queue independently of the in-process admission budget.
    sqlx::query("WITH RECURSIVE numbers(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM numbers WHERE n < 100)
        INSERT INTO access_requests SELECT printf('req_%032x', n),'Reader',printf('%d@example.test',n),'Try the sandbox.',datetime('now') FROM numbers")
        .execute(&mut accounts.directory.lock().await.db).await.unwrap();
    expect_same_receipt(
        &router,
        &[ADDRESS, "1@example.test", existing],
        StatusCode::SERVICE_UNAVAILABLE,
    )
    .await;
    let pending = accounts.pending_requests().await.unwrap();
    assert_eq!(pending.len(), 100);
    sqlx::query("UPDATE access_requests SET created_at = datetime('now', '-30 days')")
        .execute(&mut accounts.directory.lock().await.db)
        .await
        .unwrap();
    assert!(
        accounts
            .approve_request(&auth, &session, &pending[0].request_id, "reader", "Reader")
            .await
            .is_err()
    );
    // New, pending and existing addresses get the same receipt when space
    // returns. Finish the 12-attempt budget without adding another request.
    expect_same_receipt(&router, &[ADDRESS, ADDRESS, existing], StatusCode::OK).await;
    expect_same_receipt(&router, &[ADDRESS; 6], StatusCode::OK).await;
    expect_same_receipt(
        &router,
        &["fresh@example.test", ADDRESS, existing],
        StatusCode::SERVICE_UNAVAILABLE,
    )
    .await;
    assert_eq!(accounts.pending_requests().await.unwrap().len(), 1);
    assert!(inbox.try_recv().is_err());
}
