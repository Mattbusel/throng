//! `throng cache serve`: a shared result cache for a team, speaking the
//! protocol documented in `throng_engine::remote_cache`
//! (`GET`/`PUT /v1/results/{key}`, bearer-token auth, one file per key).

use anyhow::{Context, Result};
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use std::path::PathBuf;
use std::sync::Arc;
use throng_engine::cache::UnitResult;

struct St {
    dir: PathBuf,
    token: Option<String>,
}

fn authorized(st: &St, h: &HeaderMap) -> bool {
    match &st.token {
        None => true,
        Some(t) => h.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).map(|got| got.trim() == t).unwrap_or(false),
    }
}

fn valid_key(k: &str) -> bool {
    k.len() == 64 && k.bytes().all(|b| b.is_ascii_hexdigit())
}

async fn get_result(State(st): State<Arc<St>>, Path(key): Path<String>, h: HeaderMap) -> Response {
    if !authorized(&st, &h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if !valid_key(&key) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    match tokio::fs::read(st.dir.join(format!("{}.json", key.to_ascii_lowercase()))).await {
        Ok(b) => ([(header::CONTENT_TYPE, "application/json")], b).into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn put_result(State(st): State<Arc<St>>, Path(key): Path<String>, h: HeaderMap, body: Bytes) -> Response {
    if !authorized(&st, &h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if !valid_key(&key) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let key = key.to_ascii_lowercase();
    match serde_json::from_slice::<UnitResult>(&body) {
        Ok(r) if r.key.to_ascii_lowercase() == key => {}
        _ => return StatusCode::BAD_REQUEST.into_response(),
    }
    let path = st.dir.join(format!("{key}.json"));
    let tmp = st.dir.join(format!("{key}.{}.tmp", std::process::id()));
    if tokio::fs::write(&tmp, &body).await.is_err() || tokio::fs::rename(&tmp, &path).await.is_err() {
        let _ = tokio::fs::remove_file(&tmp).await;
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    StatusCode::NO_CONTENT.into_response()
}

pub fn router(dir: PathBuf, token: Option<String>) -> Router {
    Router::new().route("/v1/results/{key}", get(get_result).put(put_result)).layer(DefaultBodyLimit::max(256 * 1024 * 1024)).with_state(Arc::new(St { dir, token }))
}

/// Serve until killed. Prints `{"event":"listening","port":N}` first.
pub async fn serve(port: u16, dir: PathBuf, token_env: Option<String>) -> Result<i32> {
    let token = match token_env {
        Some(var) => Some(std::env::var(&var).ok().filter(|v| !v.is_empty()).with_context(|| format!("environment variable {var} is not set"))?),
        None => None,
    };
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    if token.is_none() {
        eprintln!("throng cache: no --token-env given, the cache is open to anyone who can reach it");
    }
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await.with_context(|| format!("bind port {port}"))?;
    let real = listener.local_addr()?.port();
    println!("{}", serde_json::json!({"event": "listening", "port": real, "dir": dir.display().to_string()}));
    axum::serve(listener, router(dir, token)).await?;
    Ok(0)
}
