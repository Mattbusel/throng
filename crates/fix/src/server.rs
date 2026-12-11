//! HTTP front: POST /webhook (signed GitHub deliveries), GET /healthz,
//! GET /usage (bearer token from config, off by default).

use crate::service::Service;
use crate::webhook::{jobs_from_event, verify_signature};
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use std::sync::Arc;

#[derive(Clone)]
pub struct AppState {
    pub service: Arc<Service>,
    pub webhook_secret: Arc<Vec<u8>>,
    pub admin_token: Option<Arc<String>>,
}

pub fn router(state: AppState) -> Router {
    Router::new().route("/webhook", post(webhook)).route("/healthz", get(|| async { "ok" })).route("/usage", get(usage)).with_state(state)
}

async fn webhook(State(st): State<AppState>, headers: HeaderMap, body: Bytes) -> (StatusCode, String) {
    let sig = headers.get("x-hub-signature-256").and_then(|v| v.to_str().ok());
    if !verify_signature(&st.webhook_secret, &body, sig) {
        return (StatusCode::UNAUTHORIZED, "bad signature".into());
    }
    let event = headers.get("x-github-event").and_then(|v| v.to_str().ok()).unwrap_or("");
    if event == "ping" {
        return (StatusCode::OK, "pong".into());
    }
    let Ok(payload) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return (StatusCode::BAD_REQUEST, "bad json".into());
    };
    let jobs = jobs_from_event(event, &payload, st.service.cfg.github.app_id);
    let n = jobs.len();
    // GitHub wants an answer within 10 s: queue the work and return.
    for job in jobs {
        let svc = st.service.clone();
        tokio::spawn(async move {
            match svc.handle(&job).await {
                Ok(o) => tracing::info!(job = %job.key(), pr = job.pr_number, "done: {o:?}"),
                Err(e) => tracing::error!(job = %job.key(), pr = job.pr_number, "failed: {e:#}"),
            }
        });
    }
    (StatusCode::ACCEPTED, format!("queued {n}"))
}

async fn usage(State(st): State<AppState>, headers: HeaderMap) -> Result<Json<serde_json::Value>, StatusCode> {
    let Some(want) = &st.admin_token else { return Err(StatusCode::NOT_FOUND) };
    let got = headers.get("authorization").and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).unwrap_or("");
    if !constant_eq(got.as_bytes(), want.as_bytes()) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(Json(serde_json::to_value(st.service.usage.snapshot()).unwrap_or_default()))
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}
