//! The model gateway. Workers never hold an API key: their agent sessions
//! send model calls down the encrypted swarm link, and the coordinator
//! checks the task, the model, the job budget, the daily budget and the
//! node's quota, makes the HTTPS call with its own key, meters the tokens
//! and charges the job. A coordinator that lends workers to a peer passes
//! such calls up to the peer, which pays for its own jobs.

use crate::core::{Core, ModelRoute};
use crate::llm;
use std::sync::Arc;
use throng_swarmnet::proto::Msg;
use throng_swarmnet::LinkWriter;

const ANTHROPIC_PATHS: &[&str] = &["/v1/messages", "/v1/messages/count_tokens"];
const OPENAI_PATHS: &[&str] = &["/v1/chat/completions", "/v1/responses"];

fn err_body(kind: &str, msg: &str) -> String {
    serde_json::json!({"type": "error", "error": {"type": kind, "message": msg}}).to_string()
}

/// The request with `id_slot` set (llama.cpp's server keeps that slot's
/// cache for it); unchanged if it is not a JSON object.
pub fn pin_slot(body: &str, slot: u32) -> String {
    match serde_json::from_str::<serde_json::Value>(body) {
        Ok(serde_json::Value::Object(mut m)) => {
            m.insert("id_slot".into(), slot.into());
            serde_json::Value::Object(m).to_string()
        }
        _ => body.to_string(),
    }
}

/// Models a worker may call: the ladder rungs for that API.
pub fn allowed_models(core: &Core, api: &str) -> Vec<String> {
    core.cfg.ladder.iter().filter_map(|m| m.split_once('/')).filter(|(p, _)| *p == api).map(|(_, m)| m.to_string()).collect()
}

/// How long to wait before retrying a rate-limited call, or None when the
/// limit will not lift soon (a daily quota).
fn retry_delay(r: &throng_swarmnet::minihttp::Response, attempt: u64) -> Option<std::time::Duration> {
    let body = String::from_utf8_lossy(&r.body);
    if body.contains("PerDay") || body.contains("per day") {
        return None;
    }
    let hinted = r.header("retry-after").and_then(|v| v.trim().parse::<u64>().ok()).or_else(|| {
        // Gemini: "retryDelay": "17s"
        let i = body.find("\"retryDelay\"")?;
        let rest = &body[i + 12..];
        let digits: String = rest.chars().skip_while(|c| !c.is_ascii_digit()).take_while(|c| c.is_ascii_digit()).collect();
        digits.parse().ok()
    });
    Some(std::time::Duration::from_secs(hinted.unwrap_or(10 * attempt).clamp(1, 90)))
}

/// The model named in a Gemini generate path, if the path is one the
/// gateway forwards: /v1beta/models/<model>:generateContent or
/// :streamGenerateContent (optionally ?alt=sse).
pub fn gemini_model(path: &str) -> Option<String> {
    let (p, q) = path.split_once('?').unwrap_or((path, ""));
    if !(q.is_empty() || q == "alt=sse") {
        return None;
    }
    let rest = p.strip_prefix("/v1beta/models/")?;
    let (m, verb) = rest.split_once(':')?;
    if !["generateContent", "streamGenerateContent"].contains(&verb) || m.is_empty() || !m.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.') {
        return None;
    }
    Some(m.to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn gemini_paths() {
        assert_eq!(super::gemini_model("/v1beta/models/gemini-3.5-flash-lite:streamGenerateContent?alt=sse").as_deref(), Some("gemini-3.5-flash-lite"));
        assert!(super::gemini_model("/v1beta/models/x:countTokens").is_none());
        assert!(super::gemini_model("/v1beta/files").is_none());
        assert!(super::gemini_model("/v1beta/models/../x:generateContent").is_none());
        assert!(super::gemini_model("/v1beta/models/m:generateContent?key=leak").is_none());
    }
}

#[allow(clippy::too_many_arguments)]
pub fn serve(core: &Arc<Core>, key: &str, w: LinkWriter, id: u64, task_id: String, api: String, path: String, body: String, version: Option<String>, beta: Option<String>) {
    let reply = |status: u16, ct: &str, b: String| {
        let _ = w.send(&Msg::ModelResp { id, status, content_type: ct.into(), body: b });
    };
    let (job_id, up) = {
        let jobs = core.jobs.lock().unwrap();
        match jobs.inflight.get(&task_id).filter(|f| f.node_key == key) {
            Some(f) => (f.job_id.clone(), f.up.clone()),
            None => return reply(403, "application/json", err_body("permission_error", "no such task running on this node")),
        }
    };
    if let Some(up) = up {
        // A lent task: the peer that owns the job pays.
        let uw = core.upstream.lock().unwrap().get(&up.peer).map(|u| u.writer.clone());
        let Some(uw) = uw else { return reply(503, "application/json", err_body("api_error", "peer link down")) };
        let nid = core.next_id();
        core.model_routes.lock().unwrap().insert(nid, ModelRoute { writer: w.clone(), id });
        if uw.send(&Msg::ModelReq { id: nid, task_id: up.orig_task_id, api, path, body, version, beta }).is_err() {
            core.model_routes.lock().unwrap().remove(&nid);
            reply(503, "application/json", err_body("api_error", "peer link down"));
        }
        return;
    }
    let model = match api.as_str() {
        "anthropic" | "openai" => {
            let paths = if api == "anthropic" { ANTHROPIC_PATHS } else { OPENAI_PATHS };
            if !paths.contains(&path.as_str()) {
                return reply(403, "application/json", err_body("permission_error", "path not allowed through the gateway"));
            }
            llm::model_of(&body)
        }
        "gemini" => gemini_model(&path),
        _ => return reply(400, "application/json", err_body("invalid_request_error", "unknown api")),
    };
    let Some(model) = model else { return reply(403, "application/json", err_body("permission_error", "path or model not allowed through the gateway")) };
    let allowed = allowed_models(core, &api);
    if !allowed.contains(&model) {
        return reply(403, "application/json", err_body("permission_error", &format!("model {model} is not on this coordinator's ladder ({})", allowed.join(", "))));
    }
    let node_name = core.live.lock().unwrap().get(key).map(|l| l.name.clone()).unwrap_or_default();
    core.jobs.lock().unwrap().saw_request(&task_id, &body);
    // Each running session keeps its own model slot, so the server reuses
    // its cached prompt instead of reading the whole conversation again.
    let body = match (api.as_str(), core.jobs.lock().unwrap().model_slot(&task_id, core.cfg.model_slots)) {
        ("anthropic" | "openai", Some(slot)) => pin_slot(&body, slot),
        _ => body,
    };
    {
        let jobs = core.jobs.lock().unwrap();
        if let Some(j) = jobs.map.get(&job_id) {
            if j.spent_usd >= j.budget_usd {
                return reply(402, "application/json", err_body("budget_error", &format!("job budget ${:.2} spent", j.budget_usd)));
            }
        }
        let mut sp = core.spend.lock().unwrap();
        sp.roll();
        if sp.today_usd >= core.cfg.daily_budget_usd {
            return reply(402, "application/json", err_body("budget_error", "coordinator daily budget spent"));
        }
        if sp.by_node.get(&node_name).copied().unwrap_or(0.0) >= core.cfg.node_usd_per_day {
            return reply(402, "application/json", err_body("budget_error", "this node's daily quota is spent"));
        }
    }
    let Some(k) = core.cfg.key(&api) else { return reply(503, "application/json", err_body("api_error", "no API key on the coordinator")) };
    // Provider rate limits (429) are shared by the whole swarm: wait as the
    // provider asks and retry here, instead of failing the worker's session.
    // Transient network errors and 5xx (a local model server waking up) are
    // retried the same way, with capped exponential backoff.
    // counted while it runs: research yields the model to building (`model_slots`)
    core.gateway_calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    struct Done<'a>(&'a Core);
    impl Drop for Done<'_> {
        fn drop(&mut self) {
            self.0.gateway_calls.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
    let _done = Done(core);
    // Transient failures are retried for as long as the task is running on
    // this node: a busy or sleeping local model, or a provider's 5xx, never
    // ends a worker's session. Only a refusal or a bad request is passed on.
    let mut res = llm::model_call(&core.cfg.base_url(&api), &api, &k, &path, body.as_bytes(), version.as_deref(), beta.as_deref());
    let mut attempt = 0u64;
    loop {
        attempt += 1;
        let wait = match &res {
            Ok(r) if r.status == 429 || r.status == 503 => retry_delay(r, attempt.min(9)),
            Ok(r) if crate::retry::transient_status(r.status) => Some(std::time::Duration::from_secs(crate::retry::backoff(attempt.min(30) as u32, 2, 60))),
            Err(e) if crate::retry::transient(e) => Some(std::time::Duration::from_secs(crate::retry::backoff(attempt.min(30) as u32, 2, 60))),
            _ => None,
        };
        let Some(wait) = wait else { break };
        if core.stop.load(std::sync::atomic::Ordering::Relaxed) || !core.jobs.lock().unwrap().inflight.get(&task_id).is_some_and(|f| f.node_key == key) {
            break; // the task ended (result, cancel, lost): nobody waits for this call
        }
        if attempt <= 4 || attempt % 20 == 0 {
            core.note(format!("model API {} for {task_id}; retry {attempt} in {}s", res.as_ref().map(|r| r.status.to_string()).unwrap_or_else(|e| e.chars().take(80).collect()), wait.as_secs()));
        }
        std::thread::sleep(wait);
        res = llm::model_call(&core.cfg.base_url(&api), &api, &k, &path, body.as_bytes(), version.as_deref(), beta.as_deref());
    }
    match res {
        Ok(r) => {
            let text = String::from_utf8_lossy(&r.body).into_owned();
            let usd = if path.ends_with("count_tokens") { 0.0 } else { llm::usage_of(&text).cost_at(core.cfg.price(&model)) };
            {
                let mut jobs = core.jobs.lock().unwrap();
                jobs.charge(&task_id, usd);
                // progress evidence for the task's liveness view
                jobs.touch(&task_id, if r.status < 300 { llm::usage_of(&text).output } else { 0 });
            }
            {
                let mut sp = core.spend.lock().unwrap();
                sp.roll();
                sp.today_usd += usd;
                sp.total_usd += usd;
                sp.calls += 1;
                *sp.by_node.entry(node_name).or_insert(0.0) += usd;
            }
            core.save_spend();
            let ct = r.header("content-type").unwrap_or("application/json").to_string();
            reply(r.status, &ct, text);
        }
        Err(e) => reply(502, "application/json", err_body("api_error", &e)),
    }
}
