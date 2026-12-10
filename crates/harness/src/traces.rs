//! Training data from verified work: turns throng's run folders
//! (`runs/<id>`: events.jsonl, result.json, result.patch, `<agent>.json`,
//! `work/<agent>.claude.jsonl`) and session stores (`sessions/<id>.jsonl`)
//! into one JSON record per agent attempt.
//!
//! Every text field goes through [`crate::redact`] before it is kept; a record
//! whose redaction touched a private key block is dropped. Tool outputs are
//! redacted first and clipped afterwards (head + tail), so a cut can never
//! leave half a secret behind.

use anyhow::Result;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Largest tool output kept in a record, in bytes (head + tail).
pub const TOOL_CLIP: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// Every attempt, labelled for preference training.
    Chat,
    /// Verified attempts only, as `{"messages": [...]}`.
    Sft,
}

impl Format {
    pub fn parse(s: &str) -> Option<Format> {
        match s {
            "chat" => Some(Format::Chat),
            "sft" => Some(Format::Sft),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Options {
    pub data_dir: PathBuf,
    pub repo: Option<PathBuf>,
    /// Keep attempts from this time on (ms since the epoch).
    pub since_ms: Option<u64>,
    pub only_verified: bool,
    pub format: Format,
}

#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub runs: usize,
    pub sessions: usize,
    pub written: usize,
    pub verified: usize,
    pub dropped_private_key: usize,
}

/// `2026-12-01`, `2026-12-01T10:30:00[Z]`, `2026-12-01 10:30` or epoch milliseconds.
pub fn parse_since(s: &str) -> Option<u64> {
    let s = s.trim();
    if let Ok(n) = s.parse::<u64>() {
        if n > 100_000_000_000 {
            return Some(n);
        }
    }
    let s = s.trim_end_matches('Z');
    let (d, t) = match s.split_once(['T', ' ']) {
        Some((d, t)) => (d, t),
        None => (s, ""),
    };
    let mut dp = d.split('-');
    let y: i64 = dp.next()?.parse().ok()?;
    let m: i64 = dp.next()?.parse().ok()?;
    let day: i64 = dp.next()?.parse().ok()?;
    if dp.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&day) {
        return None;
    }
    let mut secs = 0i64;
    for (i, p) in t.split(':').filter(|p| !p.is_empty()).enumerate() {
        let v: f64 = p.parse().ok()?;
        secs += (v as i64) * [3600, 60, 1][i.min(2)];
    }
    // days from civil (Howard Hinnant)
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let total = days * 86400 + secs;
    (total >= 0).then(|| total as u64 * 1000)
}

/// Redaction state for one record.
#[derive(Default)]
struct Ctx {
    private_key: bool,
}

impl Ctx {
    fn red(&mut self, s: &str) -> String {
        if s.contains("PRIVATE KEY-----") {
            self.private_key = true;
        }
        let out = crate::redact::redact(s);
        if out.contains("[redacted:private-key]") {
            self.private_key = true;
        }
        out.into_owned()
    }
    fn tool(&mut self, s: &str) -> String {
        clip(&self.red(s), TOOL_CLIP)
    }
    fn scrub(&mut self, v: &mut Value) {
        match v {
            Value::String(s) => {
                let n = self.red(s);
                *s = n;
            }
            Value::Array(a) => a.iter_mut().for_each(|x| self.scrub(x)),
            Value::Object(o) => o.iter_mut().for_each(|(_, x)| self.scrub(x)),
            _ => {}
        }
    }
}

/// `s` unchanged when within `limit` bytes, else head + marker + tail.
pub fn clip(s: &str, limit: usize) -> String {
    if s.len() <= limit {
        return s.to_string();
    }
    let half = limit / 2;
    let mut h = half;
    while !s.is_char_boundary(h) {
        h -= 1;
    }
    let mut t = s.len() - half;
    while !s.is_char_boundary(t) {
        t += 1;
    }
    format!("{}\n[... {} bytes clipped ...]\n{}", &s[..h], t - h, &s[t..])
}

fn read_json(p: &Path) -> Option<Value> {
    std::fs::read_to_string(p).ok().and_then(|t| serde_json::from_str(&t).ok())
}

fn mtime_ms(p: &Path) -> u64 {
    p.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Best-effort commit of a repo from its `.git` folder.
fn repo_commit(repo: &str) -> Option<String> {
    let git = Path::new(repo).join(".git");
    let head = std::fs::read_to_string(git.join("HEAD")).ok()?;
    let head = head.trim();
    let Some(r) = head.strip_prefix("ref: ") else { return Some(head.to_string()) };
    if let Ok(c) = std::fs::read_to_string(git.join(r)) {
        return Some(c.trim().to_string());
    }
    let packed = std::fs::read_to_string(git.join("packed-refs")).ok()?;
    packed.lines().find_map(|l| l.strip_suffix(r).map(|h| h.trim().to_string())).filter(|h| !h.is_empty())
}

fn repo_name(repo: &str) -> String {
    Path::new(repo.trim_end_matches(['/', '\\'])).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| repo.to_string())
}

fn chat_msg(m: &Value, cx: &mut Ctx) -> Option<Value> {
    let role = m["role"].as_str()?;
    let content = m["content"].as_str().unwrap_or("");
    match role {
        "tool" => Some(json!({"role": "tool", "tool_call_id": m["tool_call_id"], "content": cx.tool(content)})),
        "assistant" => {
            let mut o = Map::new();
            o.insert("role".into(), "assistant".into());
            o.insert("content".into(), cx.red(content).into());
            let calls: Vec<Value> = m["tool_calls"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| {
                    let args = if c["args"].is_string() { c["args"].as_str().unwrap_or("").to_string() } else { c["args"].to_string() };
                    json!({"id": c["id"], "type": "function", "function": {"name": c["name"], "arguments": cx.red(&args)}})
                })
                .collect();
            if !calls.is_empty() {
                o.insert("tool_calls".into(), calls.into());
            }
            Some(Value::Object(o))
        }
        "system" | "user" => Some(json!({"role": role, "content": cx.red(content)})),
        _ => None,
    }
}

/// A Claude Code stream-json transcript as chat messages.
fn claude_messages(text: &str, cx: &mut Ctx) -> Vec<Value> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let blocks = v["message"]["content"].as_array().cloned().unwrap_or_default();
        match v["type"].as_str().unwrap_or("") {
            "assistant" => {
                let mut txt = String::new();
                let mut calls = Vec::new();
                for b in &blocks {
                    match b["type"].as_str().unwrap_or("") {
                        "text" => {
                            txt.push_str(b["text"].as_str().unwrap_or(""));
                        }
                        "tool_use" => calls.push(json!({"id": b["id"], "type": "function", "function": {"name": b["name"], "arguments": cx.red(&b["input"].to_string())}})),
                        _ => {}
                    }
                }
                let mut m = json!({"role": "assistant", "content": cx.red(&txt)});
                if !calls.is_empty() {
                    m["tool_calls"] = calls.into();
                }
                out.push(m);
            }
            "user" => {
                if let Some(s) = v["message"]["content"].as_str() {
                    out.push(json!({"role": "user", "content": cx.red(s)}));
                }
                for b in &blocks {
                    if b["type"] == "tool_result" {
                        let c = match &b["content"] {
                            Value::String(s) => s.clone(),
                            Value::Array(a) => a.iter().filter_map(|x| x["text"].as_str()).collect::<Vec<_>>().join("\n"),
                            _ => String::new(),
                        };
                        out.push(json!({"role": "tool", "tool_call_id": b["tool_use_id"], "content": cx.tool(&c)}));
                    } else if b["type"] == "text" {
                        out.push(json!({"role": "user", "content": cx.red(b["text"].as_str().unwrap_or(""))}));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn unit_counts(check: &Value) -> (u64, u64) {
    let mut p = 0;
    let mut f = 0;
    for u in check["units"].as_array().into_iter().flatten() {
        p += u["passed"].as_u64().unwrap_or(0);
        f += u["failed"].as_u64().unwrap_or(0);
    }
    (p, f)
}

fn find_num(vals: &[&Value], key: &str) -> Option<f64> {
    vals.iter().find_map(|v| v[key].as_f64())
}

fn dir_agent_ids(dir: &Path) -> Vec<String> {
    let mut ids: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            let id = n.strip_suffix(".json")?;
            (id != "result" && !id.ends_with(".baseline")).then(|| id.to_string())
        })
        .collect();
    ids.sort();
    ids
}

/// Records of one run folder; the bool is "dropped for a private key".
fn run_records(dir: &Path, opts: &Options) -> Vec<(Value, bool)> {
    let run_id = dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let events = std::fs::read_to_string(dir.join("events.jsonl")).unwrap_or_default();
    let evs: Vec<Value> = events.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let started = evs.iter().find(|e| e["type"] == "swarm_started").cloned().unwrap_or(Value::Null);
    let result = read_json(&dir.join("result.json")).unwrap_or(Value::Null);
    let repo = started["repo"].as_str().unwrap_or("").to_string();
    if let Some(want) = &opts.repo {
        if crate::session::store::canonical(Path::new(&repo)) != crate::session::store::canonical(want) {
            return vec![];
        }
    }
    let when = {
        let t = mtime_ms(&dir.join("events.jsonl"));
        if t > 0 {
            t
        } else {
            mtime_ms(dir)
        }
    };
    if opts.since_ms.is_some_and(|s| when < s) {
        return vec![];
    }
    let goal = started["goal"].as_str().unwrap_or("").to_string();
    let model = format!("{}/{}", started["provider"].as_str().unwrap_or(""), started["model"].as_str().unwrap_or(""));
    let tasks: HashMap<String, String> =
        evs.iter().filter(|e| e["type"] == "agent_spawned").filter_map(|e| Some((e["agent"].as_str()?.to_string(), e["task"].as_str().unwrap_or("").to_string()))).collect();
    let roles: HashMap<String, String> =
        evs.iter().filter(|e| e["type"] == "agent_spawned").filter_map(|e| Some((e["agent"].as_str()?.to_string(), e["role"].as_str().unwrap_or("").to_string()))).collect();
    let winner = result["winner"].as_str().map(|s| s.to_string());
    let patch = std::fs::read_to_string(dir.join("result.patch")).ok().filter(|p| !p.trim().is_empty());
    let swarm_tokens = result["tokens"].as_u64().unwrap_or(0);
    let swarm_cost = result["cost_usd"].as_f64().unwrap_or(0.0);
    let commit = repo_commit(&repo);
    let mut out = Vec::new();
    for id in dir_agent_ids(dir) {
        let Some(a) = read_json(&dir.join(format!("{id}.json"))) else { continue };
        if roles.get(&id).is_some_and(|r| r != "worker") && !roles.is_empty() && a["transcript"].as_array().is_none_or(|t| t.is_empty()) {
            continue;
        }
        let mut cx = Ctx::default();
        let task = tasks.get(&id).cloned().unwrap_or_default();
        let mut messages: Vec<Value> = a["transcript"].as_array().into_iter().flatten().filter_map(|m| chat_msg(m, &mut cx)).collect();
        if messages.is_empty() {
            for p in [dir.join("work").join(format!("{id}.claude.jsonl")), dir.join(format!("{id}.claude.jsonl"))] {
                if let Ok(t) = std::fs::read_to_string(&p) {
                    messages = claude_messages(&t, &mut cx);
                    break;
                }
            }
        }
        if messages.is_empty() {
            continue;
        }
        if !messages.iter().any(|m| m["role"] == "user") {
            let t = if task.is_empty() { goal.clone() } else { task.clone() };
            let at = messages.iter().take_while(|m| m["role"] == "system").count();
            messages.insert(at, json!({"role": "user", "content": cx.red(&t)}));
        }
        let check = a["check"].clone();
        let state = a["state"].as_str().unwrap_or("").to_string();
        let verified = state == "verified" && check["ok"].as_bool().unwrap_or(true);
        let (passed, failed) = unit_counts(&check);
        let tokens = a["tokens"].as_u64().unwrap_or(0);
        let cost = if swarm_tokens > 0 { Some(swarm_cost * tokens as f64 / swarm_tokens as f64) } else { None };
        let is_winner = winner.as_deref() == Some(id.as_str());
        let mutation = find_num(&[&check, &a, &result["verified"], &result], "mutation_score");
        let mut rec = json!({
            "source": "run", "run": run_id, "agent": id,
            "repo": {"name": repo_name(&repo), "path": repo, "commit": commit},
            "goal": goal, "task": task,
            "messages": messages,
            "diff": if is_winner { patch.clone().map(Value::from).unwrap_or(Value::Null) } else { Value::Null },
            "verification": {
                "profile": check["profile"], "passed": passed, "failed": failed,
                "outcome": check["outcome"], "state": state, "verified": verified, "mutation_score": mutation,
            },
            "verified": verified,
            "model": model,
            "tokens": tokens, "cost_usd": cost, "time_ms": when,
            "summary": a["summary"],
        });
        cx.scrub(&mut rec);
        let bad = cx.private_key;
        out.push((rec, bad));
    }
    out
}

fn session_records(path: &Path, opts: &Options) -> Vec<(Value, bool)> {
    let store = crate::session::store::Store { path: path.to_path_buf() };
    let Ok(r) = store.replay() else { return vec![] };
    let Some((id, repo, created_ms, model, _)) = r.meta.clone() else { return vec![] };
    if let Some(want) = &opts.repo {
        if crate::session::store::canonical(Path::new(&repo)) != crate::session::store::canonical(want) {
            return vec![];
        }
    }
    let when = created_ms.max(1);
    let when = if created_ms == 0 { mtime_ms(path) } else { when };
    if opts.since_ms.is_some_and(|s| when < s) {
        return vec![];
    }
    let mut cx = Ctx::default();
    let msgs: Vec<Value> = r.messages.iter().filter_map(|m| serde_json::to_value(m).ok()).filter_map(|m| chat_msg(&m, &mut cx)).collect();
    if msgs.is_empty() {
        return vec![];
    }
    let goal = msgs.iter().find(|m| m["role"] == "user").and_then(|m| m["content"].as_str()).unwrap_or("").to_string();
    let mut rec = json!({
        "source": "session", "run": id, "agent": "lead",
        "repo": {"name": repo_name(&repo), "path": repo, "commit": repo_commit(&repo)},
        "goal": goal, "task": goal,
        "messages": msgs,
        "diff": Value::Null,
        // A session records no verification of its own.
        "verification": {"profile": Value::Null, "passed": 0, "failed": 0, "verified": false, "mutation_score": Value::Null},
        "verified": false,
        "model": model,
        "tokens": r.ledger.total.tokens(), "cost_usd": r.ledger.total.usd, "time_ms": when,
    });
    cx.scrub(&mut rec);
    let bad = cx.private_key;
    vec![(rec, bad)]
}

/// The records for `opts`, in `chat` shape (labelled) before any SFT projection.
pub fn collect(opts: &Options) -> Result<(Vec<Value>, Stats)> {
    let mut st = Stats::default();
    let mut recs: Vec<Value> = Vec::new();
    let mut keep = |list: Vec<(Value, bool)>, st: &mut Stats| {
        for (r, bad) in list {
            if bad {
                st.dropped_private_key += 1;
            } else {
                recs.push(r);
            }
        }
    };
    let mut runs: Vec<PathBuf> = std::fs::read_dir(opts.data_dir.join("runs")).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    runs.sort();
    for d in runs {
        st.runs += 1;
        keep(run_records(&d, opts), &mut st);
    }
    let mut sess: Vec<PathBuf> = std::fs::read_dir(crate::session::store::sessions_dir(&opts.data_dir))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("jsonl"))
        .collect();
    sess.sort();
    for p in sess {
        st.sessions += 1;
        keep(session_records(&p, opts), &mut st);
    }
    // Labels: verified = chosen, failed = rejected, paired by goal.
    let mut chosen: HashSet<String> = HashSet::new();
    let mut rejected: HashSet<String> = HashSet::new();
    for r in &recs {
        if r["source"] == "run" {
            let g = r["goal"].as_str().unwrap_or("").to_string();
            if r["verified"] == true {
                chosen.insert(g)
            } else {
                rejected.insert(g)
            };
        }
    }
    for r in &mut recs {
        let g = r["goal"].as_str().unwrap_or("").to_string();
        let (label, pair) = if r["source"] != "run" {
            ("unlabeled", Value::Null)
        } else {
            let id = blake3::hash(g.as_bytes()).to_hex().to_string()[..16].to_string();
            (if r["verified"] == true { "chosen" } else { "rejected" }, Value::from(id))
        };
        r["label"] = label.into();
        r["pair_id"] = pair;
        r["paired"] = (r["source"] == "run" && chosen.contains(&g) && rejected.contains(&g)).into();
    }
    if opts.only_verified || opts.format == Format::Sft {
        recs.retain(|r| r["verified"] == true);
    }
    st.verified = recs.iter().filter(|r| r["verified"] == true).count();
    Ok((recs, st))
}

/// An SFT example: the verified conversation ending on the assistant's final turn.
pub fn to_sft(rec: &Value) -> Option<Value> {
    let mut msgs = rec["messages"].as_array()?.clone();
    while msgs.last().is_some_and(|m| m["role"] != "assistant") {
        msgs.pop();
    }
    let ends_clean = msgs.last().is_some_and(|m| m.get("tool_calls").is_none() && !m["content"].as_str().unwrap_or("").trim().is_empty());
    if !ends_clean {
        while msgs.last().is_some_and(|m| m.get("tool_calls").is_some() || m["role"] != "assistant") {
            msgs.pop();
        }
        let summary = rec["summary"].as_str().unwrap_or("").trim();
        if !summary.is_empty() {
            // keep tool pairing intact: the dropped tail was incomplete turns
            msgs.push(json!({"role": "assistant", "content": summary}));
        }
    }
    (msgs.iter().any(|m| m["role"] == "user") && msgs.last().is_some_and(|m| m["role"] == "assistant")).then(|| json!({"messages": msgs}))
}

/// Write the export to `out` (JSON lines). Returns what was written.
pub fn export(opts: &Options, out: &Path) -> Result<Stats> {
    use std::io::Write;
    let (recs, mut st) = collect(opts)?;
    if let Some(d) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(d)?;
    }
    let mut f = std::io::BufWriter::new(std::fs::File::create(out)?);
    for r in recs {
        let line = match opts.format {
            Format::Chat => Some(r),
            Format::Sft => to_sft(&r),
        };
        if let Some(l) = line {
            writeln!(f, "{}", serde_json::to_string(&l)?)?;
            st.written += 1;
        }
    }
    f.flush()?;
    Ok(st)
}
