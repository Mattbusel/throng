//! The HTTP front: unsigned or mis-signed deliveries are refused, pings are
//! answered, failed checks are queued, /usage is off unless a token is set.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::*;
use http_body_util::BodyExt;
use std::sync::Arc;
use throng_fix::fixer::{FixReport, FixRequest, Fixer};
use throng_fix::server::{router, AppState};
use throng_fix::service::Service;
use throng_fix::usage::Usage;
use throng_fix::webhook::sign;
use tower::ServiceExt;

struct Never;
#[async_trait::async_trait]
impl Fixer for Never {
    async fn attempt(&self, _: &FixRequest) -> anyhow::Result<FixReport> {
        Ok(FixReport::default())
    }
}

fn app(admin: Option<&str>) -> axum::Router {
    let data = tempfile::tempdir().unwrap().keep();
    let gh = FakeGitHub::new(std::path::Path::new("/nonexistent"), "abc");
    let svc = Service::new(config(&data, true), gh, Arc::new(Never), Arc::new(Usage::in_memory()), Arc::new(CountingMeter::default()));
    router(AppState { service: Arc::new(svc), webhook_secret: Arc::new(b"whsec-test".to_vec()), admin_token: admin.map(|a| Arc::new(a.to_string())) })
}

fn delivery(event: &str, body: &str, sig: Option<String>) -> Request<Body> {
    let mut b = Request::post("/webhook").header("x-github-event", event).header("content-type", "application/json");
    if let Some(s) = sig {
        b = b.header("x-hub-signature-256", s);
    }
    b.body(Body::from(body.to_string())).unwrap()
}

async fn text(r: axum::response::Response) -> (StatusCode, String) {
    let s = r.status();
    (s, String::from_utf8(r.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
}

#[tokio::test]
async fn signatures_are_enforced() {
    let body = r#"{"zen":"hi"}"#;
    assert_eq!(app(None).oneshot(delivery("ping", body, None)).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    assert_eq!(app(None).oneshot(delivery("ping", body, Some(sign(b"wrong", body.as_bytes())))).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    let (s, t) = text(app(None).oneshot(delivery("ping", body, Some(sign(b"whsec-test", body.as_bytes())))).await.unwrap()).await;
    assert_eq!((s, t.as_str()), (StatusCode::OK, "pong"));
}

#[tokio::test]
async fn failed_check_is_queued() {
    let body = serde_json::json!({
        "action": "completed", "installation": {"id": 42},
        "repository": {"name": "demo", "owner": {"login": "acme"}},
        "check_run": {"id": 7, "name": "test", "head_sha": "abc", "conclusion": "failure", "app": {"id": 15368}, "pull_requests": [{"number": 5}]}
    })
    .to_string();
    let (s, t) = text(app(None).oneshot(delivery("check_run", &body, Some(sign(b"whsec-test", body.as_bytes())))).await.unwrap()).await;
    assert_eq!((s, t.as_str()), (StatusCode::ACCEPTED, "queued 1"));
}

#[tokio::test]
async fn usage_needs_token() {
    let get = |auth: Option<&str>| {
        let mut b = Request::get("/usage");
        if let Some(a) = auth {
            b = b.header("authorization", a);
        }
        b.body(Body::empty()).unwrap()
    };
    assert_eq!(app(None).oneshot(get(Some("Bearer x"))).await.unwrap().status(), StatusCode::NOT_FOUND);
    assert_eq!(app(Some("adm")).oneshot(get(None)).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    assert_eq!(app(Some("adm")).oneshot(get(Some("Bearer nope"))).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    assert_eq!(app(Some("adm")).oneshot(get(Some("Bearer adm"))).await.unwrap().status(), StatusCode::OK);
}
