//! Measure the proof gate on one task: one examiner call (or a saved reply),
//! the keep rule on the task's starting repository, then the kept tests
//! against named candidates (the reference fix, known-wrong fixes).
//!
//! ```text
//! cargo run -p throng-harness --example proof_bench -- \
//!   --repo <task>/repo --goal-file goal.txt --examiner claude-code/haiku \
//!   --save-reply reply.txt --data <tmp> --out result.json \
//!   --candidate reference=<task>/solution --candidate partial=<dir>
//! ```
//!
//! `--check "<test command>"` picks the proof runner from that command
//! instead of the repository's detected check (for example
//! `--check "<venv python> tests/runtests.py"` on a Django checkout).
//!
//! A candidate is the starting repository with one or more overlay folders
//! copied over it, in order (`name=dirA+dirB`). `--reply-file` reuses a saved
//! examiner reply, so the analysis can be rerun without a model call.

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use throng_engine::tree::WorkspaceState;
use throng_engine::{Engine, EngineConfig};
use throng_harness::llm::{build_provider, ChatRequest, ProviderConfig};
use throng_harness::proof;

fn arg_values(args: &[String], name: &str) -> Vec<String> {
    args.windows(2).filter(|w| w[0] == name).map(|w| w[1].clone()).collect()
}

fn arg(args: &[String], name: &str) -> Option<String> {
    arg_values(args, name).into_iter().last()
}

fn overlay_files(dir: &Path, root: &Path, out: &mut Vec<(String, Vec<u8>)>) -> Result<()> {
    for e in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let p = e?.path();
        let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if name == "__pycache__" || name.ends_with(".pyc") {
            continue;
        }
        if p.is_dir() {
            overlay_files(&p, root, out)?;
        } else {
            let rel = p.strip_prefix(root)?.to_string_lossy().replace('\\', "/");
            out.push((rel, std::fs::read(&p)?));
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let repo = PathBuf::from(arg(&args, "--repo").ok_or_else(|| anyhow!("--repo"))?);
    let goal = match (arg(&args, "--goal"), arg(&args, "--goal-file")) {
        (Some(g), _) => g,
        (None, Some(f)) => std::fs::read_to_string(f)?,
        _ => return Err(anyhow!("--goal or --goal-file")),
    };
    let examiner = arg(&args, "--examiner").unwrap_or_else(|| "claude-code/haiku".into());
    let (kind, model) = examiner.split_once('/').ok_or_else(|| anyhow!("--examiner provider/model"))?;
    let k: usize = arg(&args, "--k").map(|s| s.parse()).transpose()?.unwrap_or(proof::DEFAULT_TESTS);
    let data = PathBuf::from(arg(&args, "--data").ok_or_else(|| anyhow!("--data"))?);
    let out_path = PathBuf::from(arg(&args, "--out").ok_or_else(|| anyhow!("--out"))?);

    let mut cfg = EngineConfig::default_in(data.clone());
    cfg.slots_per_project = 2;
    cfg.max_build_jobs = Some(2);
    let engine = Engine::new(cfg);
    let snap = throng_harness::repo::snapshot(&repo, &engine.instance_dir())?;
    let project = engine.open_project(&snap, "proof-bench")?;
    let runner = match arg(&args, "--check") {
        Some(c) => proof::runner_for_command(&c, "test").ok_or_else(|| anyhow!("no proof runner for `{c}`"))?,
        None => proof::runner(&project).ok_or_else(|| anyhow!("no proof runner for this repository"))?,
    };
    let base = WorkspaceState::new(project.base.clone());
    let paths = proof::proof_paths(&runner, &base, &goal, k);
    // `--plan-only`: the planned proof paths and the examiner's prompt, no model call.
    if args.iter().any(|a| a == "--plan-only") {
        let msgs = proof::examiner_messages(&goal, &runner, &base, &paths);
        println!("{}", serde_json::to_string(&json!({"runner": runner.kind.as_str(), "paths": paths, "prompt_chars": msgs.iter().map(|m| m.content.len()).sum::<usize>()}))?);
        if let Some(f) = arg(&args, "--prompt-out") {
            std::fs::write(f, msgs.iter().map(|m| m.content.as_str()).collect::<Vec<_>>().join("\n\n----\n\n"))?;
        }
        return Ok(());
    }

    // The examiner: a saved reply, or one model call.
    let t0 = std::time::Instant::now();
    let (reply, call) = match arg(&args, "--reply-file") {
        Some(f) => (std::fs::read_to_string(&f)?, json!({"reused_reply": f})),
        None => {
            let req = ChatRequest {
                model: model.to_string(),
                messages: proof::examiner_messages(&goal, &runner, &base, &paths),
                tools: vec![],
                native_tools: false,
                temperature: None,
                seed: None,
                max_tokens: 16000,
                num_ctx: None,
            };
            let pc = ProviderConfig { kind: kind.into(), base_url: None, api_key: None, model: model.into(), concurrency: None, rpm: None, price_in: None, price_out: None };
            let resp = build_provider(&pc)?.chat(&req, &|_| {}).await.map_err(|e| anyhow!("examiner call failed: {e}"))?;
            let cost = resp.raw.as_ref().and_then(|r| r.get("total_cost_usd")).and_then(|v| v.as_f64());
            (resp.text.clone(), json!({"usage": resp.usage, "total_cost_usd": cost, "ms": t0.elapsed().as_millis() as u64}))
        }
    };
    if let Some(f) = arg(&args, "--save-reply") {
        std::fs::write(f, &reply)?;
    }
    let (files, mut discarded) = proof::parse_reply(&reply, &runner, &base, &paths);
    let (kept, d) = proof::keep(&engine, &project, &base, &runner, &files).await;
    discarded.extend(d);
    let requirements = proof::parse_requirements(&reply);
    let exam = proof::Exam { examiner_model: examiner.clone(), requirements: requirements.clone(), files: files.clone(), kept: kept.clone(), discarded: discarded.clone() };

    // Each candidate: the starting repository with its overlays.
    let mut cands = serde_json::Map::new();
    for spec in arg_values(&args, "--candidate") {
        let (name, dirs) = spec.split_once('=').ok_or_else(|| anyhow!("--candidate name=dir[+dir]"))?;
        let mut st = base.clone();
        for d in dirs.split('+') {
            let d = PathBuf::from(d);
            let mut fs = vec![];
            overlay_files(&d, &d, &mut fs)?;
            for (p, c) in fs {
                st = st.with_file(&p, c);
            }
        }
        let run = proof::gate(&engine, &project, &st, &runner, &exam).await;
        // Per kept test: did it pass on this candidate (a kept test kept by
        // an assertion has no reason; one the code under test raised has).
        let per_test: Vec<Value> = kept.iter().map(|k| json!({"name": k.name, "file": k.file, "reason": k.reason, "passed": !run.failures.contains(&format!("{}::{}", k.file, k.name))})).collect();
        cands.insert(
            name.to_string(),
            json!({"kept_tests": kept.len(), "failures": run.failures, "tests": per_test, "output_tail": run.output.chars().rev().take(1500).collect::<String>().chars().rev().collect::<String>()}),
        );
    }
    let result = json!({
        "examiner": examiner,
        "k": k,
        "call": call,
        "lang": runner.lang.as_str(),
        "runner": runner.kind.as_str(),
        "paths": paths,
        "files": files.iter().map(|f| json!({"path": f.path, "content": String::from_utf8_lossy(&f.content)})).collect::<Vec<Value>>(),
        "requirements": requirements,
        "kept": kept,
        "kept_by_assertion": kept.iter().filter(|k| k.reason.is_empty()).count(),
        "kept_raised_inside": kept.iter().filter(|k| !k.reason.is_empty()).count(),
        "discarded": discarded,
        "candidates": cands,
    });
    std::fs::write(&out_path, serde_json::to_string_pretty(&result)?)?;
    println!(
        "{}",
        serde_json::to_string(
            &json!({"kept": result["kept"], "discarded": result["discarded"].as_array().map(|a| a.len()), "candidates": result["candidates"].as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), v["failures"].as_array().map(|a| a.len()).unwrap_or(0))).collect::<Vec<_>>())})
        )?
    );
    drop(engine);
    Ok(())
}
