//! Local bridge: serves the embedded UI and the same `api` + event stream over
//! HTTP and WebSocket on 127.0.0.1. Used for headless UI tests and for anyone
//! who prefers a browser tab. Every request must carry the access token.

use crate::core::Core;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rust_embed::RustEmbed;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

/// The built web UI; build.rs picks the folder (see there).
#[derive(RustEmbed)]
#[folder = "$THRONG_UI_DIR"]
struct Assets;

#[derive(Clone)]
struct AppState {
    core: Arc<Core>,
    token: Arc<String>,
}

fn authorized(st: &AppState, headers: &HeaderMap, q: &HashMap<String, String>) -> bool {
    let h = headers.get("x-throng-token").and_then(|v| v.to_str().ok());
    h == Some(st.token.as_str()) || q.get("token").map(|t| t == st.token.as_str()).unwrap_or(false)
}

async fn api(State(st): State<AppState>, Path(cmd): Path<String>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>, body: Option<Json<Value>>) -> Response {
    if !authorized(&st, &headers, &q) {
        return (StatusCode::UNAUTHORIZED, Json(json!({"error": "missing or wrong token"}))).into_response();
    }
    let args = body.map(|b| b.0).unwrap_or(Value::Null);
    match st.core.call(&cmd, args).await {
        Ok(v) => Json(json!({"ok": v})).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"error": format!("{e:#}")}))).into_response(),
    }
}

async fn ws(State(st): State<AppState>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>, up: WebSocketUpgrade) -> Response {
    if !authorized(&st, &headers, &q) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    up.on_upgrade(move |socket| pump(socket, st.core.clone()))
}

async fn pump(mut socket: WebSocket, core: Arc<Core>) {
    let mut rx = core.subscribe();
    loop {
        tokio::select! {
            m = rx.recv() => match m {
                Ok(m) => {
                    if socket.send(Message::Text(m.as_str().into())).await.is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            },
            incoming = socket.recv() => {
                if incoming.is_none() {
                    break;
                }
            }
        }
    }
}

async fn assets(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    match Assets::get(path).or_else(|| Assets::get("index.html")) {
        Some(f) => {
            let mime = mime_guess::from_path(path).first_or_octet_stream();
            ([(header::CONTENT_TYPE, mime.as_ref().to_string()), (header::CACHE_CONTROL, "no-cache".to_string())], f.data.into_owned()).into_response()
        }
        None => (StatusCode::NOT_FOUND, "ui not built").into_response(),
    }
}

pub fn has_ui() -> bool {
    Assets::get("index.html").is_some()
}

pub async fn serve(core: Arc<Core>, port: u16, token: Option<String>) -> anyhow::Result<()> {
    let token = token.unwrap_or_else(|| format!("{:016x}", fastrand_u64()));
    let st = AppState { core, token: Arc::new(token.clone()) };
    let app = Router::new().route("/api/{cmd}", post(api)).route("/ws", get(ws)).fallback(get(assets)).with_state(st);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    println!("throng bridge: http://127.0.0.1:{port}/?token={token}");
    axum::serve(listener, app).await?;
    Ok(())
}

/// Random token: std's RandomState is keyed from the OS random source.
fn fastrand_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    h.finish()
}
