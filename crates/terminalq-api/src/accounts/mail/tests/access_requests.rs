use super::*;
use crate::{
    accounts::access_requests::{APPROVE, DECLINE, INTAKE, Inquiry, LIST, RequestSite},
    health::LiveDependencies,
    policy_guard::AllowedOrigin,
};
use axum::{
    body::Body,
    http::{Request, StatusCode, request::Builder},
};
use http_body_util::BodyExt;
use tower::ServiceExt;

const SITE: &str = "https://site.example.test";
const HOST: &str = "workspace.example.test";
const WORKSPACE: &str = "https://workspace.example.test";

fn workspace_auth(accounts: Accounts) -> AuthState {
    AuthState::for_accounts(Mode::Synthetic, accounts)
        .with_allowed_origin(Some(AllowedOrigin::parse(WORKSPACE).unwrap()))
}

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
    named_inquiry("Reader", address, reason)
}

fn named_inquiry(name: &str, address: &str, reason: &str) -> Inquiry {
    serde_json::from_value(json!({"display_name":name, "email":address, "reason":reason})).unwrap()
}

async fn expect_intake_status(
    router: &axum::Router,
    method: &str,
    origin: &str,
    status: StatusCode,
    code: Option<&str>,
) {
    let builder = request(method, INTAKE, origin);
    let request = if method == "OPTIONS" {
        builder
            .header("Access-Control-Request-Method", "POST")
            .header("Access-Control-Request-Headers", "content-type")
            .body(Body::empty())
    } else {
        builder
            .header("Content-Type", "application/json")
            .body(Body::from(
                submission(ADDRESS, "Compare notes.").to_string(),
            ))
    };
    let response = router.clone().oneshot(request.unwrap()).await.unwrap();
    assert_eq!(response.status(), status);
    let headers = response.headers();
    assert_eq!(headers["cache-control"], "no-store");
    assert!(!headers.contains_key("set-cookie"));
    assert!(!headers.contains_key("access-control-allow-credentials"));
    if let Some(expected) = code {
        assert!(!headers.contains_key("access-control-allow-origin"));
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert!(serde_json::from_slice::<Value>(&bytes).unwrap()["code"] == expected);
    } else {
        assert_eq!(headers["access-control-allow-origin"], SITE);
    }
}

#[tokio::test]
async fn without_website_origins_the_public_route_stays_unmounted_even_with_mail() {
    for with_mail in [false, true] {
        let Workspace {
            _temporary,
            config,
            mut accounts,
            mut inbox,
            ..
        } = workspace(7317).await;
        if !with_mail {
            accounts.mailer = None;
        }
        let auth = workspace_auth(accounts);
        let accounts = auth.accounts.as_ref().unwrap();
        assert!(crate::account_routes::public_router(accounts.clone()).is_none());
        let router =
            crate::server::router_with_auth(config, LiveDependencies::default(), auth.clone());
        for method in ["OPTIONS", "POST"] {
            expect_intake_status(
                &router,
                method,
                SITE,
                StatusCode::FORBIDDEN,
                Some("forbidden_origin"),
            )
            .await;
        }
        expect_intake_status(
            &router,
            "POST",
            WORKSPACE,
            StatusCode::UNAUTHORIZED,
            Some("unauthorized"),
        )
        .await;
        assert!(accounts.pending_requests().await.unwrap().is_empty());
        assert!(inbox.try_recv().is_err());
    }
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
    let body = submission(ADDRESS, "Compare notes.").to_string();
    let submit = || request("POST", INTAKE, SITE).header("Content-Type", "application/json");
    enable(&mut accounts);
    let app = crate::server::router_with_auth(
        config,
        LiveDependencies::default(),
        workspace_auth(accounts),
    );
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
async fn request_and_approval_check_raw_unicode_lengths_before_trimming() {
    let Workspace {
        _temporary,
        mut accounts,
        mut inbox,
        password,
        ..
    } = workspace(7317).await;
    enable(&mut accounts);
    let name = "李".repeat(80);
    let reason = format!("界\n{}", "é".repeat(358));
    let address = format!(
        "{}@{}.{}.{}.test",
        "r".repeat(64),
        "a".repeat(63),
        "b".repeat(63),
        "c".repeat(56)
    );
    assert_eq!(address.len(), 254);
    for over_limit in [
        named_inquiry(&format!("\u{feff}{name}"), ADDRESS, "Compare."),
        inquiry(&format!("{address} "), "Compare."),
        inquiry(ADDRESS, &format!("{reason}\n")),
    ] {
        let error = accounts.request_access(over_limit).await.unwrap_err();
        assert_eq!(error.status(), StatusCode::BAD_REQUEST);
    }
    assert!(accounts.pending_requests().await.unwrap().is_empty());
    accounts
        .request_access(named_inquiry(&name, &address, &reason))
        .await
        .unwrap();
    let pending = accounts.pending_requests().await.unwrap();
    assert_eq!(pending.len(), 1);
    let exact = serde_json::to_value(&pending[0]).unwrap();
    assert!(
        exact["display_name"] == name && exact["email"] == address && exact["reason"] == reason
    );

    let auth = AuthState::disabled(Mode::Synthetic);
    let owner = accounts
        .login(&auth, "alex", password, None)
        .await
        .unwrap()
        .unwrap()
        .session;
    let id = &pending[0].request_id;
    let result = accounts
        .approve_request(&auth, &owner, id, "reader", &format!("{name} "))
        .await;
    assert!(matches!(result, Err(problem) if problem.status() == StatusCode::BAD_REQUEST));
    assert!(accounts.pending_requests().await.unwrap()[0].request_id == *id);
    assert!(inbox.try_recv().is_err());
    accounts
        .approve_request(&auth, &owner, id, "reader", &name)
        .await
        .unwrap();
    accounts
        .request_access(named_inquiry(
            " Renée ",
            ADDRESS,
            "\u{feff}One\nTwo\u{feff}",
        ))
        .await
        .unwrap();
    let pending = accounts.pending_requests().await.unwrap();
    accounts
        .approve_request(
            &auth,
            &owner,
            &pending[0].request_id,
            "renee",
            "\u{feff} Renée ",
        )
        .await
        .unwrap();
    let members = accounts.list().await.unwrap();
    assert!(
        members
            .iter()
            .any(|m| m.username == "reader" && m.display_name == name)
    );
    assert!(
        members
            .iter()
            .any(|m| m.username == "renee" && m.display_name == "Renée")
    );
}

#[tokio::test]
async fn request_text_matches_browser_trimming_and_keeps_legacy_rows_reviewable() {
    let Workspace {
        _temporary,
        mut accounts,
        mut inbox,
        password,
        ..
    } = workspace(7317).await;
    enable(&mut accounts);
    let name = "李 Renée";
    let reason = "One\nTwo";
    let submit =
        |name: &str, reason: &str| accounts.request_access(named_inquiry(name, ADDRESS, reason));
    for (invalid_name, invalid_reason) in [
        ("\u{feff} \u{feff}", "Compare."),
        ("Reader", "\n\u{feff}\u{2002}"),
        ("\u{85}Reader", "Compare."),
        ("Reader", "Compare.\u{85}"),
        ("Reader", "\u{feff}First\rSecond"),
        (&"李".repeat(81), "Compare."),
        ("Reader", &"é".repeat(361)),
    ] {
        assert_eq!(
            submit(invalid_name, invalid_reason)
                .await
                .unwrap_err()
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    submit(
        &format!("\u{feff} {name}\u{feff}"),
        &format!(" \u{feff}{reason}\u{feff}\n"),
    )
    .await
    .unwrap();
    let stored: (String, String) =
        sqlx::query_as("SELECT display_name,reason FROM access_requests")
            .fetch_one(&mut accounts.directory.lock().await.db)
            .await
            .unwrap();
    assert!(stored.0 == name && stored.1 == reason);

    // Recreate rows accepted before U+FEFF was treated as boundary whitespace.
    let blank_id = "req_00000000000000000000000000000001";
    let marked_id = "req_00000000000000000000000000000002";
    let blank = "\u{feff} \u{feff}";
    for (id, email, old_name, old_reason) in [
        (blank_id, "first@example.test", blank, blank),
        (
            marked_id,
            "second@example.test",
            "\u{feff}Renée",
            "One\nTwo\u{feff}",
        ),
    ] {
        sqlx::query(
            "INSERT INTO access_requests (request_id,display_name,email,reason,created_at)
            VALUES (?,?,?,?,strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(id)
        .bind(old_name)
        .bind(email)
        .bind(old_reason)
        .execute(&mut accounts.directory.lock().await.db)
        .await
        .unwrap();
    }
    let pending = accounts.pending_requests().await.unwrap();
    assert_eq!(pending.len(), 3);
    let item = |id: &str| {
        serde_json::to_value(pending.iter().find(|row| row.request_id == id).unwrap()).unwrap()
    };
    let missing = item(blank_id);
    assert!(
        missing["display_name"] == ""
            && missing["reason"] == ""
            && missing["email"] == "first@example.test"
    );
    let marked = item(marked_id);
    assert!(marked["display_name"] == "Renée" && marked["reason"] == "One\nTwo");
    let original: String =
        sqlx::query_scalar("SELECT display_name FROM access_requests WHERE request_id=?")
            .bind(blank_id)
            .fetch_one(&mut accounts.directory.lock().await.db)
            .await
            .unwrap();
    assert!(original == blank);

    let auth = AuthState::disabled(Mode::Synthetic);
    let owner = accounts
        .login(&auth, "alex", password, None)
        .await
        .unwrap()
        .unwrap()
        .session;
    let result = accounts
        .approve_request(&auth, &owner, blank_id, "reader", blank)
        .await;
    assert!(matches!(result, Err(problem) if problem.status() == StatusCode::BAD_REQUEST));
    accounts.decline_request(blank_id).await.unwrap();
    assert_eq!(accounts.pending_requests().await.unwrap().len(), 2);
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
    // A busy intake still permits preflight and still rejects the workspace as a form origin.
    expect_intake_status(router, "OPTIONS", SITE, StatusCode::NO_CONTENT, None).await;
    expect_intake_status(
        router,
        "POST",
        WORKSPACE,
        StatusCode::FORBIDDEN,
        Some("forbidden_origin"),
    )
    .await;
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
        let result = serde_json::from_slice::<Value>(&bytes).unwrap();
        if status == StatusCode::SERVICE_UNAVAILABLE {
            assert!(result["code"] == "store_unavailable");
        } else {
            assert!(result == json!({"ok": true}));
        }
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
        config,
    } = workspace(7320).await;
    enable(&mut accounts);
    let auth = workspace_auth(accounts);
    let accounts = auth.accounts.as_ref().unwrap();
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
    let router = crate::server::router_with_auth(config, LiveDependencies::default(), auth.clone());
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
