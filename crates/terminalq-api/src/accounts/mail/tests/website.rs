//! Serve the reviewed site on a second loopback origin for the browser journey.
//! The only substitution is the test workspace address. No browser interception.
use super::Accounts;
use crate::accounts::access_requests::RequestSite;
use axum::{
    Router,
    body::Body,
    extract::State,
    http::{StatusCode, Uri, header::CONTENT_TYPE},
    response::Response,
    routing::get,
};
use std::path::{Component, Path};

pub(super) async fn start(accounts: &mut Accounts, workspace_port: u16) -> String {
    let (listener, address) = crate::server::bind(0).await.unwrap();
    let origin = format!("http://{address}");
    let host = format!("localhost:{workspace_port}");
    accounts.request_site = Some(RequestSite::new(host.clone(), vec![origin.clone()]));
    let site = Router::new()
        .fallback(get(asset))
        .with_state(format!("http://{host}"));
    tokio::spawn(async move { axum::serve(listener, site).await.unwrap() });
    origin
}

async fn asset(State(workspace): State<String>, uri: Uri) -> Result<Response, StatusCode> {
    let relative = uri.path().trim_start_matches('/');
    let mut file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../website/public");
    for component in Path::new(relative).components() {
        let Component::Normal(segment) = component else {
            return Err(StatusCode::NOT_FOUND);
        };
        file.push(segment);
    }
    if relative.is_empty() || relative.ends_with('/') {
        file.push("index.html");
    }
    let mime = match file.extension().and_then(|s| s.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("css") => "text/css",
        Some("woff2") => "font/woff2",
        Some("js") => "text/javascript",
        Some("webp") => "image/webp",
        Some("png") => "image/png",
        Some("svg") => "image/svg+xml",
        _ => return Err(StatusCode::NOT_FOUND),
    };
    let bytes = tokio::fs::read(file)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    let body = if mime.starts_with("text/html") {
        Body::from(
            String::from_utf8(bytes)
                .unwrap()
                .replace("https://test.terminalq.dev", &workspace),
        )
    } else {
        Body::from(bytes)
    };
    Ok(Response::builder()
        .header(CONTENT_TYPE, mime)
        .body(body)
        .unwrap())
}
