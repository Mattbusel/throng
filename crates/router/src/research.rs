//! Model work the coordinator does itself: planning code jobs and running
//! research jobs. Both are a tool loop on the Messages API with two tools:
//! Anthropic's server-side web search, and `fetch_url`, which the router
//! executes through the SSRF guard with size, time and per-job limits.

use crate::core::Core;
use crate::jobs::{JobState, Sub};
use crate::llm;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use throng_swarmnet::ssrf;

const PLAN_SYSTEM: &str = "You plan work for a swarm of coding agents. A coordinator running on a Wi-Fi router sends each subtask you write to a different worker machine; each worker changes a clone of the repository and its change is accepted only if the repository's own build and tests pass. Split the goal into at most MAX independent subtasks that touch different files, so their patches apply together. A small goal is one subtask. Each subtask prompt must be self-contained: name the files and functions, the exact behaviour, and the tests to add or keep passing. Reply with JSON only: {\"subtasks\":[{\"title\":\"...\",\"prompt\":\"...\"}]}";

const RESEARCH_SYSTEM: &str = "You are a research agent running on a router's coordinator. Use web search and fetch_url to find current, sourced facts, then write a concise Markdown report that answers the goal, citing the URLs you used. Do not invent facts or sources.";

/// Anthropic's server-side web search exists only on Anthropic's own API;
/// compatible servers (llama.cpp and others) do not run it.
fn server_search(core: &Core) -> bool {
    llm::parse_url(&core.cfg.base_url("anthropic")).map(|u| u.host == "api.anthropic.com").unwrap_or(false)
}

const NO_SEARCH: &str =
    "web_search is not available on this model endpoint; use fetch_url with a public search page URL (for example https://html.duckduckgo.com/html/?q=your+query) or a page you know.";

fn tools(core: &Core, search: bool) -> Vec<Value> {
    let mut t = vec![];
    if core.cfg.fetch.enabled {
        t.push(json!({
            "name": "fetch_url",
            "description": "Fetch a public http(s) URL and return its text (HTML is reduced to text). Private, loopback, link-local and router addresses are refused.",
            "input_schema": {"type": "object", "properties": {"url": {"type": "string"}}, "required": ["url"], "additionalProperties": false}
        }));
    }
    if search && core.cfg.fetch.web_search && server_search(core) {
        t.push(json!({"type": "web_search_20260318", "name": "web_search", "max_uses": 4}));
    }
    t
}

fn charge(core: &Core, job_id: &str, usd: f64) {
    if let Some(j) = core.jobs.lock().unwrap().map.get_mut(job_id) {
        j.spent_usd += usd;
    }
    let mut sp = core.spend.lock().unwrap();
    sp.roll();
    sp.today_usd += usd;
    sp.total_usd += usd;
    sp.calls += 1;
    *sp.by_node.entry(core.cfg.name.clone()).or_insert(0.0) += usd;
}

fn budget_ok(core: &Core, job_id: &str) -> Result<(), String> {
    let jobs = core.jobs.lock().unwrap();
    let j = jobs.map.get(job_id).ok_or("job gone")?;
    if j.state == JobState::Cancelled {
        return Err("cancelled".into());
    }
    if j.spent_usd >= j.budget_usd {
        return Err(format!("job budget ${:.2} spent", j.budget_usd));
    }
    drop(jobs);
    if core.spend.lock().unwrap().today_usd >= core.cfg.daily_budget_usd {
        return Err("coordinator daily budget spent".into());
    }
    Ok(())
}

/// Run the tool loop on the planner model; returns the final text.
fn tool_loop(core: &Arc<Core>, job_id: &str, system: &str, user: &str, search: bool) -> Result<String, String> {
    let (api, model) = core.cfg.planner();
    let key = core.cfg.key(&api).ok_or_else(|| format!("no {api} API key on the coordinator"))?;
    let policy = ssrf::Policy { allow_private: core.cfg.fetch.allow_private, allow_hosts: core.cfg.fetch.allow_hosts.clone(), deny_hosts: core.cfg.fetch.deny_hosts.clone() };
    let base = core.cfg.base_url(&api);
    let price = core.cfg.price(&model);
    if api == "gemini" {
        return gemini_loop(core, job_id, system, user, &base, &key, &model, price, &policy);
    }
    if api == "openai" {
        return openai_loop(core, job_id, system, user, &base, &key, &model, price, &policy);
    }
    let mut tl = tools(core, search);
    let mut messages: Vec<Value> = vec![json!({"role": "user", "content": user})];
    for _turn in 0..10 {
        budget_ok(core, job_id)?;
        let mut body = json!({"model": model, "max_tokens": 8000, "system": system, "messages": messages, "output_config": {"effort": "low"}});
        if !tl.is_empty() {
            body["tools"] = Value::Array(tl.clone());
        }
        let r = crate::retry::call_with_retry(
            core.cfg.model_call_tries,
            || llm::model_call(&base, "anthropic", &key, "/v1/messages", body.to_string().as_bytes(), None, None),
            |s| note(core, job_id, &s),
        )?;
        let text = String::from_utf8_lossy(&r.body).into_owned();
        charge(core, job_id, llm::usage_of(&text).cost_at(price));
        if r.status == 400 && tl.iter().any(|t| t["name"] == "web_search") {
            // Web search not available for this model or account: go on without it.
            tl.retain(|t| t["name"] != "web_search");
            note(core, job_id, "web search unavailable; continuing with fetch_url only");
            continue;
        }
        if r.status != 200 {
            return Err(format!("model API {}: {}", r.status, text.chars().take(300).collect::<String>()));
        }
        let v: Value = serde_json::from_str(&text).map_err(|e| format!("model reply: {e}"))?;
        let content = v["content"].clone();
        messages.push(json!({"role": "assistant", "content": content}));
        match v["stop_reason"].as_str().unwrap_or("") {
            "tool_use" => {
                let mut results = vec![];
                for b in content.as_array().into_iter().flatten().filter(|b| b["type"] == "tool_use") {
                    let id = b["id"].as_str().unwrap_or("").to_string();
                    let (out, is_err) = match b["name"].as_str().unwrap_or("") {
                        "fetch_url" => run_fetch(core, job_id, &policy, b["input"]["url"].as_str().unwrap_or("")),
                        "web_search" => (NO_SEARCH.to_string(), true),
                        other => (format!("unknown tool {other}; the only tool is fetch_url"), true),
                    };
                    results.push(json!({"type": "tool_result", "tool_use_id": id, "content": out, "is_error": is_err}));
                }
                messages.push(json!({"role": "user", "content": results}));
            }
            "pause_turn" => {}
            "refusal" => return Err("the model declined".into()),
            _ => {
                let t: String = content.as_array().into_iter().flatten().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("");
                return Ok(t);
            }
        }
    }
    Err("too many tool turns".into())
}

/// The same loop on Gemini's native API. Model turns are replayed verbatim
/// (Gemini 3 requires the thought signatures they carry).
#[allow(clippy::too_many_arguments)]
fn gemini_loop(core: &Arc<Core>, job_id: &str, system: &str, user: &str, base: &str, key: &str, model: &str, price: (f64, f64), policy: &ssrf::Policy) -> Result<String, String> {
    let mut contents: Vec<Value> = vec![json!({"role": "user", "parts": [{"text": user}]})];
    let fetch_tool = core.cfg.fetch.enabled;
    for _turn in 0..10 {
        budget_ok(core, job_id)?;
        let mut body = json!({"systemInstruction": {"parts": [{"text": system}]}, "contents": contents, "generationConfig": {"maxOutputTokens": 8000}});
        if fetch_tool {
            body["tools"] = json!([{"functionDeclarations": [{"name": "fetch_url", "description": "Fetch a public http(s) URL and return its text. Private, loopback, link-local and router addresses are refused.", "parameters": {"type": "object", "properties": {"url": {"type": "string"}}, "required": ["url"]}}]}]);
        }
        let path = format!("/v1beta/models/{model}:generateContent");
        let r = crate::retry::call_with_retry(core.cfg.model_call_tries, || llm::model_call(base, "gemini", key, &path, body.to_string().as_bytes(), None, None), |s| note(core, job_id, &s))?;
        let text = String::from_utf8_lossy(&r.body).into_owned();
        charge(core, job_id, llm::usage_of(&text).cost_at(price));
        if r.status != 200 {
            return Err(format!("model API {}: {}", r.status, text.chars().take(300).collect::<String>()));
        }
        let v: Value = serde_json::from_str(&text).map_err(|e| format!("model reply: {e}"))?;
        let content = v["candidates"][0]["content"].clone();
        let parts = content["parts"].as_array().cloned().unwrap_or_default();
        contents.push(json!({"role": "model", "parts": parts}));
        let calls: Vec<&Value> = parts.iter().filter_map(|p| p.get("functionCall")).collect();
        if calls.is_empty() {
            let t: String = parts.iter().filter(|p| !p["thought"].as_bool().unwrap_or(false)).filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("");
            if t.trim().is_empty() {
                return Err(format!("empty reply (finish {})", v["candidates"][0]["finishReason"]));
            }
            return Ok(t);
        }
        let mut results = vec![];
        for c in calls {
            let url = c["args"]["url"].as_str().unwrap_or("").to_string();
            let (out, _err) = run_fetch(core, job_id, policy, &url);
            let mut fr = json!({"name": c["name"], "response": {"content": out}});
            if let Some(id) = c.get("id") {
                fr["id"] = id.clone();
            }
            results.push(json!({"functionResponse": fr}));
        }
        contents.push(json!({"role": "user", "parts": results}));
    }
    Err("too many tool turns".into())
}

/// The same loop on an OpenAI-compatible chat completions API (OpenAI, or a
/// local server such as llama.cpp at `openai_base_url`).
#[allow(clippy::too_many_arguments)]
fn openai_loop(core: &Arc<Core>, job_id: &str, system: &str, user: &str, base: &str, key: &str, model: &str, price: (f64, f64), policy: &ssrf::Policy) -> Result<String, String> {
    let mut messages: Vec<Value> = vec![json!({"role": "system", "content": system}), json!({"role": "user", "content": user})];
    let fetch_tool = core.cfg.fetch.enabled;
    for _turn in 0..10 {
        budget_ok(core, job_id)?;
        let mut body = json!({"model": model, "messages": messages, "max_tokens": 8000});
        if fetch_tool {
            body["tools"] = json!([{"type": "function", "function": {"name": "fetch_url", "description": "Fetch a public http(s) URL and return its text (HTML is reduced to text). Private, loopback, link-local and router addresses are refused.", "parameters": {"type": "object", "properties": {"url": {"type": "string"}}, "required": ["url"]}}}]);
        }
        let r = crate::retry::call_with_retry(
            core.cfg.model_call_tries,
            || llm::model_call(base, "openai", key, "/v1/chat/completions", body.to_string().as_bytes(), None, None),
            |s| note(core, job_id, &s),
        )?;
        let text = String::from_utf8_lossy(&r.body).into_owned();
        charge(core, job_id, llm::usage_of(&text).cost_at(price));
        if r.status != 200 {
            return Err(format!("model API {}: {}", r.status, text.chars().take(300).collect::<String>()));
        }
        let v: Value = serde_json::from_str(&text).map_err(|e| format!("model reply: {e}"))?;
        let msg = v["choices"][0]["message"].clone();
        let calls = msg["tool_calls"].as_array().cloned().unwrap_or_default();
        if calls.is_empty() {
            let t = msg["content"].as_str().unwrap_or("").to_string();
            if t.trim().is_empty() {
                return Err(format!("empty reply (finish {})", v["choices"][0]["finish_reason"]));
            }
            return Ok(t);
        }
        messages.push(json!({"role": "assistant", "content": msg["content"].clone(), "tool_calls": calls}));
        for c in &calls {
            let id = c["id"].as_str().unwrap_or("").to_string();
            let name = c["function"]["name"].as_str().unwrap_or("");
            let args: Value = c["function"]["arguments"].as_str().and_then(|a| serde_json::from_str(a).ok()).unwrap_or_else(|| c["function"]["arguments"].clone());
            let (out, _err) = match name {
                "fetch_url" => run_fetch(core, job_id, policy, args["url"].as_str().unwrap_or("")),
                "web_search" => (NO_SEARCH.to_string(), true),
                other => (format!("unknown tool {other}; the only tool is fetch_url"), true),
            };
            messages.push(json!({"role": "tool", "tool_call_id": id, "content": out}));
        }
    }
    Err("too many tool turns".into())
}

fn note(core: &Core, job_id: &str, s: &str) {
    if let Some(j) = core.jobs.lock().unwrap().map.get_mut(job_id) {
        j.say(s);
    }
}

fn run_fetch(core: &Core, job_id: &str, policy: &ssrf::Policy, url: &str) -> (String, bool) {
    {
        let mut jobs = core.jobs.lock().unwrap();
        let Some(j) = jobs.map.get_mut(job_id) else { return ("job gone".into(), true) };
        if j.fetches >= core.cfg.fetch.max_per_job {
            return (format!("fetch limit of {} per job reached", core.cfg.fetch.max_per_job), true);
        }
        j.fetches += 1;
    }
    match llm::fetch(policy, url, core.cfg.fetch.max_bytes, Duration::from_secs(core.cfg.fetch.timeout_s)) {
        Ok((u, _ct, text)) => {
            note(core, job_id, &format!("fetched {u} ({} chars)", text.len()));
            (text.chars().take(12_000).collect(), false)
        }
        Err(e) => {
            note(core, job_id, &format!("fetch refused {url}: {e}"));
            core.note(format!("job {job_id}: fetch refused {url}: {e}"));
            (format!("fetch failed: {e}"), true)
        }
    }
}

/// Parse the planner's JSON into subtasks (falls back to one subtask).
pub fn parse_plan(text: &str, goal: &str, max: usize) -> Vec<Sub> {
    let parsed = text.find('{').zip(text.rfind('}')).and_then(|(a, b)| serde_json::from_str::<Value>(&text[a..=b]).ok());
    let mut subs: Vec<Sub> = parsed
        .as_ref()
        .and_then(|v| v["subtasks"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let title = s["title"].as_str()?.trim().to_string();
            let prompt = s["prompt"].as_str()?.trim().to_string();
            (!prompt.is_empty()).then(|| Sub { title: title.chars().take(120).collect(), prompt: prompt.chars().take(6000).collect(), state: "pending".into(), ..Default::default() })
        })
        .take(max.max(1))
        .collect();
    if subs.is_empty() {
        subs.push(Sub { title: "whole goal".into(), prompt: goal.into(), state: "pending".into(), ..Default::default() });
    }
    subs
}

pub fn plan_job(core: &Arc<Core>, job_id: &str) {
    let spec = match core.jobs.lock().unwrap().map.get(job_id) {
        Some(j) => j.spec.clone(),
        None => return,
    };
    let max = spec.max_subtasks.unwrap_or(core.cfg.max_subtasks).clamp(1, core.cfg.max_subtasks.max(1)) as usize;
    let repo = spec.repo.clone().unwrap_or_default();
    let user = format!("Repository: {} (revision: {})\nGoal: {}\nAt most {max} subtasks.", repo.url, if repo.rev.is_empty() { "default branch" } else { &repo.rev }, spec.goal);
    let system = PLAN_SYSTEM.replace("MAX", &max.to_string());
    let r = tool_loop(core, job_id, &system, &user, spec.research);
    let mut jobs = core.jobs.lock().unwrap();
    let Some(j) = jobs.map.get_mut(job_id) else { return };
    if j.state != JobState::Planning {
        return;
    }
    match r {
        Ok(text) => {
            j.subs = parse_plan(&text, &spec.goal, max);
            j.state = JobState::Running;
            j.error = None;
            let titles: Vec<String> = j.subs.iter().map(|s| s.title.clone()).collect();
            j.say(format!("planned {} subtask(s): {}", titles.len(), titles.join(" | ")));
        }
        Err(e) => {
            crate::retry::requeue_or_fail(core, j, &format!("planning: {e}"));
        }
    }
    jobs.save(job_id);
    drop(jobs);
    core.save_spend();
    core.poke();
}

pub fn run_research(core: &Arc<Core>, job_id: &str) {
    let spec = match core.jobs.lock().unwrap().map.get(job_id) {
        Some(j) => j.spec.clone(),
        None => return,
    };
    let r = tool_loop(core, job_id, RESEARCH_SYSTEM, &spec.goal, true);
    let mut jobs = core.jobs.lock().unwrap();
    let Some(j) = jobs.map.get_mut(job_id) else { return };
    if j.state != JobState::Planning {
        return;
    }
    match r {
        Ok(text) => {
            j.report = Some(text);
            j.state = JobState::Done;
            j.error = None;
            j.say("done: report written on the coordinator");
        }
        Err(e) => {
            crate::retry::requeue_or_fail(core, j, &e);
        }
    }
    jobs.save(job_id);
    drop(jobs);
    core.save_spend();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plan_parsing() {
        let s = parse_plan("Here:\n{\"subtasks\":[{\"title\":\"a\",\"prompt\":\"do a\"},{\"title\":\"b\",\"prompt\":\"do b\"},{\"title\":\"c\",\"prompt\":\"do c\"}]}", "g", 2);
        assert_eq!(s.len(), 2);
        assert_eq!(s[1].prompt, "do b");
        let s = parse_plan("no json", "the goal", 3);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].prompt, "the goal");
    }
}
