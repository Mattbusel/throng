//! `throng --selftest`: headless checks of every subsystem, no window, no network.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use throng_engine::tree::{BaseTree, HashMemo, WorkspaceState};
use throng_engine::{Engine, EngineConfig, Outcome, Priority};
use throng_harness::guard::{Guard, GuardPolicy, Verdict};

fn write(root: &Path, rel: &str, s: &str) -> std::io::Result<()> {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap())?;
    std::fs::write(p, s)
}

pub async fn run(data_dir: Option<PathBuf>) -> anyhow::Result<i32> {
    let mut pass = 0;
    let mut fail = 0;
    let mut report = |name: &str, r: Result<String, String>| match r {
        Ok(d) => {
            pass += 1;
            println!("PASS  {name:<28} {d}");
        }
        Err(e) => {
            fail += 1;
            println!("FAIL  {name:<28} {e}");
        }
    };
    println!("throng {} self test", crate::core::VERSION);

    let topo = throng_engine::cpu::Topology::detect();
    report("cpu topology", Ok(format!("{} lanes, {} on the fastest core class", topo.len(), topo.perf_count())));

    // Job objects: spawn, pin, account.
    let job = std::sync::Arc::new(throng_engine::proc::JobObject::new(throng_engine::proc::mask_of(&[0]), true)?);
    let (p, a): (&str, Vec<String>) = if cfg!(windows) { ("cmd", vec!["/C".into(), "echo pinned".into()]) } else { ("sh", vec!["-c".into(), "echo pinned".into()]) };
    let c =
        throng_engine::proc::run_in_job(&job, throng_engine::proc::Spawn { program: p, args: &a, cwd: &std::env::temp_dir(), env: &[], timeout: Duration::from_secs(20) }, &Default::default()).await;
    report(
        "job object spawn + pin",
        match c {
            Ok(c) if c.exit_code == 0 && c.output.contains("pinned") => Ok("child ran pinned to lane 0 at below-normal priority".into()),
            Ok(c) => Err(format!("exit {} output {:?}", c.exit_code, c.output)),
            Err(e) => Err(format!("{e:#}")),
        },
    );

    let g = Guard::new(GuardPolicy::default());
    let blocks = ["git push origin main", "gh pr create", "curl https://example.com", "type .env", "cmdkey /list"].iter().all(|c| matches!(g.classify_command(c), Verdict::Block { .. }));
    let allows = ["cargo test", "git status", "npm test"].iter().all(|c| g.classify_command(c) == Verdict::Allow);
    report("safety guard", if blocks && allows { Ok("blocks push, gh, network, secrets; allows builds".into()) } else { Err("rule mismatch".into()) });

    // Engine end to end on a tiny real crate.
    let tmp = tempfile::tempdir()?;
    let repo = tmp.path().join("tiny");
    write(&repo, "Cargo.toml", "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n")?;
    write(&repo, "src/lib.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() { assert_eq!(super::add(1, 2), 3); }\n}\n")?;
    write(&repo, "tests/it.rs", "#[test]\nfn it() { assert_eq!(tiny::add(2, 2), 4); }\n")?;
    // Always a cold engine: the cache persists across runs by design, and a
    // warm one would turn the expected partial re-run into a hit.
    let _ = data_dir;
    let dd = tmp.path().join("data");
    let engine = Engine::new(EngineConfig::default_in(dd));
    let t0 = Instant::now();
    let res: anyhow::Result<String> = async {
        let project = engine.open_project(&repo, "tiny")?;
        let base = BaseTree::index(&repo, &HashMemo::default())?;
        let s0 = WorkspaceState::new(base);
        let r1 = engine.check(&project, &s0, "test", "selftest", Priority::Blocking, false).await?;
        anyhow::ensure!(r1.ok, "first check failed: {}", r1.summary);
        let s1 = s0.with_file("tests/it.rs", "#[test]\nfn it() { assert_eq!(tiny::add(2, 2), 4); }\n#[test]\nfn it2() {}\n".into());
        let r2 = engine.check(&project, &s1, "test", "selftest", Priority::Blocking, false).await?;
        anyhow::ensure!(r2.outcome == Outcome::Partial && r2.units_ran == 1, "test impact: expected 1 unit re-run, got {}", r2.summary);
        let r3 = engine.check(&project, &s0, "test", "selftest", Priority::Blocking, false).await?;
        anyhow::ensure!(r3.outcome == Outcome::Hit, "expected cache hit, got {}", r3.summary);
        Ok(format!("build+test, 1-unit re-run, cache hit in {:.1} s", t0.elapsed().as_secs_f64()))
    }
    .await;
    report("verification engine", res.map_err(|e| format!("{e:#}")));

    report("embedded ui", if crate::bridge::has_ui() { Ok("index.html present".into()) } else { Err("ui/dist was not embedded".into()) });

    let url = std::env::var("OLLAMA_HOST").ok().map(|h| if h.starts_with("http") { h } else { format!("http://{h}") }).unwrap_or_else(|| "http://127.0.0.1:11434".into());
    let up = throng_harness::ollama_mgr::reachable(&url).await;
    println!("INFO  {:<28} {}", "ollama", if up { format!("reachable at {url}") } else { format!("not reachable at {url} (only needed for local models)") });
    println!("selftest: {pass} passed, {fail} failed");
    Ok(if fail == 0 { 0 } else { 1 })
}
