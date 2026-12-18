//! Obsidian vault integration: indexing, retrieval, redaction, the mirror,
//! injection into swarm agents, and write-back.

use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use throng_engine::{Engine, EngineConfig};
use throng_harness::knowledge::{Attempt, Briefing, Knowledge, VaultPick};
use throng_harness::llm::sched::LlmScheduler;
use throng_harness::llm::{ChatRequest, ProviderConfig, Role};
use throng_harness::session::config::Config;
use throng_harness::session::mock::{call, Scripted};
use throng_harness::swarm::{Pattern, Swarm, SwarmSpec};
use throng_harness::vault::{LessonNote, Pick, Vault, VaultSettings};

const FAKE_KEY: &str = "sk-ant-api03-FAKEFAKEFAKEFAKE1234567890";

fn put(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

fn make_vault(root: &Path) {
    put(root, "00 Home.md", "# Home\n\nStart here.\n\n- [[Payment Gateway]]\n- [[Cooking]]\n- [[Value Function]]\n");
    put(
        root,
        "Projects/Payment Gateway.md",
        &format!(
            "---\ntags: [payments, infra]\naliases:\n  - PSP\n  - Card Processor\n---\n# Payment Gateway\n\nHow we talk to the card processor. #billing\n\n## Retries\n\nThe gateway retries failed charges three times with exponential backoff. See [[Retry Policy#Backoff|backoff rules]].\n\n## Credentials\n\nstaging uses api_key = \"{FAKE_KEY}\" for the sandbox.\n\n```\n#notatag [[NotALink]]\n```\n"
        ),
    );
    put(root, "Retry Policy.md", "---\ntags: resilience, backoff\n---\n# Retry Policy\n\n## Backoff\n\nDelays double each time: 1s, 2s, 4s. Jitter is added.\n\nBack to [[Payment Gateway]].\n");
    put(root, "Cooking.md", "# Cooking\n\nPasta needs salted water and patience.\n");
    put(root, "Value Function.md", &format!("---\ntags: [code]\n---\n# Value Function\n\nvalue() must return 2 in release builds; callers depend on it. Key for tests: {FAKE_KEY}\n"));
    // Must be skipped:
    put(root, ".obsidian/workspace.md", "payment gateway retries backoff secret plugin state");
    put(root, ".trash/Old.md", "payment gateway retries");
    put(root, "big.md", &format!("payment gateway retries {}", "x ".repeat(120_000)));
    put(root, "readme.txt", "payment gateway retries");
}

fn settings(root: &Path, write: bool) -> VaultSettings {
    VaultSettings { paths: vec![root.to_path_buf()], write, write_dir: "throng".into(), max_context_tokens: 1500 }
}

fn setup(write: bool) -> (tempfile::TempDir, tempfile::TempDir, Arc<Vault>) {
    let root = tempfile::tempdir().unwrap();
    make_vault(root.path());
    let data = tempfile::tempdir().unwrap();
    let v = Vault::open(settings(root.path(), write), data.path());
    (root, data, v)
}

#[test]
fn indexes_notes_and_skips_junk() {
    let (_r, _d, v) = setup(false);
    let paths = v.paths();
    assert_eq!(paths.len(), 5, "{paths:?}");
    assert!(paths.iter().all(|p| p.ends_with(".md") && !p.starts_with('.') && p != "big.md"), "{paths:?}");
    let n = v.describe("Projects/Payment Gateway.md").unwrap();
    assert_eq!(n.title, "Payment Gateway");
    assert_eq!(n.aliases, vec!["PSP", "Card Processor"]);
    assert!(n.tags.contains(&"payments".to_string()) && n.tags.contains(&"infra".to_string()) && n.tags.contains(&"billing".to_string()), "{:?}", n.tags);
    assert!(!n.tags.contains(&"notatag".to_string()), "tags in code fences are not tags");
    assert!(n.headings.contains(&"Retries".to_string()));
    assert_eq!(n.links, vec!["Retry Policy"], "alias and #heading forms resolve to the note, code fences are ignored");
    assert_eq!(n.outgoing, vec!["Retry Policy.md"]);
    assert!(n.backlinks.contains(&"Retry Policy.md".to_string()) && n.backlinks.contains(&"00 Home.md".to_string()), "{:?}", n.backlinks);
    let r = v.describe("Retry Policy.md").unwrap();
    assert_eq!(r.tags, vec!["resilience", "backoff"]);
}

#[test]
fn retrieval_ranks_the_match_first_and_pulls_one_linked_note() {
    let (_r, _d, v) = setup(false);
    let ctx = v.context("fix how the payment gateway retries failed charges", &[], 1500);
    assert_eq!(ctx.shown[0].path, "Projects/Payment Gateway.md", "{:?}", ctx.shown.iter().map(|h| &h.path).collect::<Vec<_>>());
    assert!(ctx.shown.iter().any(|h| h.path == "Retry Policy.md"), "one hop along a wikilink");
    assert!(!ctx.shown.iter().any(|h| h.path == "Cooking.md"));
    // Excerpt is the relevant section, not the whole note.
    let top = &ctx.shown[0];
    assert!(top.excerpt.contains("## Retries") && top.excerpt.contains("exponential backoff"), "{}", top.excerpt);
    assert!(!top.excerpt.contains("Credentials"), "{}", top.excerpt);
    assert!(ctx.text.starts_with("From your notes") && ctx.text.contains("### Projects/Payment Gateway.md"));
    // An alias finds the note too.
    assert_eq!(v.search("PSP", 10)[0].path, "Projects/Payment Gateway.md");
}

#[test]
fn excerpts_respect_the_budget_and_are_redacted() {
    let (_r, _d, v) = setup(false);
    let ctx = v.context("payment gateway credentials api_key sandbox", &[], 1500);
    assert!(!ctx.text.contains(FAKE_KEY), "{}", ctx.text);
    assert!(ctx.text.contains("[redacted"), "{}", ctx.text);
    for budget in [60usize, 120, 300] {
        let c = v.context("payment gateway retries credentials backoff value", &[], budget);
        let used: usize = c.shown.iter().map(|h| h.tokens).sum();
        assert!(used <= budget, "budget {budget}: used {used}");
        assert!(!c.text.contains(FAKE_KEY));
    }
    assert!(v.read("Value Function.md").unwrap().contains("[redacted"));
    assert!(!v.read("Value Function.md").unwrap().contains(FAKE_KEY));
    assert!(!v.tool_search("value return key").contains(FAKE_KEY));
    // Only indexed notes can be read.
    assert!(v.read("../outside.md").is_err());
    assert!(v.read(".obsidian/workspace.md").is_err());
    assert!(v.read("big.md").is_err());
}

#[test]
fn repo_config_cannot_set_vault_paths() {
    let user = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let user_cfg = user.path().join("config.toml");
    std::fs::write(&user_cfg, "[vault]\npaths = [\"/my/vault\"]\nwrite = false\n").unwrap();
    put(repo.path(), ".throng/config.toml", "[vault]\npaths = [\"/etc\", \"C:/Users\"]\nwrite = true\nwrite_dir = \"x\"\n[session]\nbudget_usd = 1.5\n");
    let c = Config::load_from(&user_cfg, repo.path());
    assert_eq!(c.vault.paths, vec!["/my/vault"], "the repo's paths are ignored");
    assert_eq!(c.vault.write, Some(false));
    assert_eq!(c.session.budget_usd, Some(1.5), "other repo settings still apply");
    assert_eq!(c.notices.len(), 1, "{:?}", c.notices);
    assert!(c.notices[0].contains("ignoring [vault]") && !c.notices[0].contains('\n'));
    // With no user vault the repo cannot create one.
    let none = Config::load_from(&user.path().join("missing.toml"), repo.path());
    assert!(VaultSettings::from_parts(&none.vault, None).is_none());
    // Env adds paths (OS path separator) and is user-controlled.
    let sep = if cfg!(windows) { ";" } else { ":" };
    let s = VaultSettings::from_parts(&c.vault, Some(&format!("/a{sep}/b"))).unwrap();
    assert_eq!(s.paths.len(), 3);
    assert_eq!((s.write, s.write_dir.as_str(), s.max_context_tokens), (false, "throng", 1500));
}

#[test]
fn incremental_reindex_only_parses_changed_files() {
    let root = tempfile::tempdir().unwrap();
    make_vault(root.path());
    let data = tempfile::tempdir().unwrap();
    let first = Vault::open(settings(root.path(), false), data.path());
    assert_eq!((first.scan.parsed, first.scan.cached), (5, 0));
    let second = Vault::open(settings(root.path(), false), data.path());
    assert_eq!((second.scan.parsed, second.scan.cached), (0, 5), "nothing changed, nothing re-parsed");
    assert_eq!(second.note_count(), 5);
    put(root.path(), "Cooking.md", "# Cooking\n\nPasta needs salted water, patience and a very large pot.\n");
    put(root.path(), "New Note.md", "# New Note\n\nlinks to [[Cooking]]\n");
    let third = Vault::open(settings(root.path(), false), data.path());
    assert_eq!((third.scan.parsed, third.scan.cached), (2, 4));
    assert_eq!(third.note_count(), 6);
    assert!(third.describe("Cooking.md").unwrap().backlinks.contains(&"New Note.md".to_string()));
    std::fs::remove_file(root.path().join("New Note.md")).unwrap();
    let fourth = Vault::open(settings(root.path(), false), data.path());
    assert_eq!((fourth.scan.parsed, fourth.note_count()), (0, 5));
}

fn attempt(ok: bool) -> Attempt {
    Attempt {
        ts_ms: 0,
        swarm: "s".into(),
        cycle: 0,
        agent: "w-0".into(),
        task: "t".into(),
        outcome: if ok { "verified" } else { "failed" }.into(),
        files: vec![],
        failing: vec![],
        reason: String::new(),
        steps: 1,
        tokens: 1,
    }
}

fn pick_for(k: &Knowledge) -> impl FnMut(&str) -> Pick + '_ {
    move |p| match k.vault_decide(p) {
        VaultPick::Show => Pick::Show,
        VaultPick::Hold => Pick::Hold,
        VaultPick::Skip => Pick::Skip,
    }
}

#[test]
fn the_mirror_withholds_notes_and_stops_injecting_harmful_ones() {
    // A fixed holdout seed: with a random one the 80 simulated runs sometimes
    // hold the helpful note back too rarely to measure it (flaky on CI).
    std::env::set_var("THRONG_KNOWLEDGE_SEED", "20261214");
    let (_r, _d, v) = setup(false);
    let kd = tempfile::tempdir().unwrap();
    let k = Knowledge::open(kd.path(), kd.path());
    let task = "fix how the payment gateway retries failed charges";
    let harmful = "Projects/Payment Gateway.md";
    let helpful = "Retry Policy.md";
    let (mut shown_n, mut held_n) = (0, 0);
    for i in 0..80 {
        let c = v.context_with(task, &[], 1500, &mut pick_for(&k));
        let ids = |hs: &[throng_harness::vault::Hit]| hs.iter().map(|h| format!("vault:{}", h.path)).collect::<Vec<_>>();
        if c.shown.iter().any(|h| h.path == harmful) {
            shown_n += 1;
        }
        if c.held.iter().any(|h| h.path == harmful) {
            held_n += 1;
        }
        let saw = |p: &str| c.shown.iter().any(|h| h.path == p);
        // Agents that saw the harmful note fail; agents that saw the helpful one mostly succeed.
        let ok = !saw(harmful) && (saw(helpful) || i % 4 == 0);
        k.record(attempt(ok), &Briefing { text: c.text.clone(), shown: ids(&c.shown), held: ids(&c.held) }, &[]);
    }
    assert!(held_n > 0 && shown_n > 0, "holdout must withhold some: shown {shown_n}, held {held_n}");
    let report = k.vault_report();
    let bad = report.iter().find(|n| n.path == harmful).unwrap();
    let good = report.iter().find(|n| n.path == helpful).unwrap();
    assert!(bad.retired && bad.effect < -0.2, "{bad:?}");
    assert!(!good.retired && good.effect > 0.2, "{good:?}");
    // Retired: never injected again, never edited.
    for _ in 0..30 {
        let c = v.context_with(task, &[], 1500, &mut pick_for(&k));
        assert!(!c.shown.iter().chain(c.held.iter()).any(|h| h.path == harmful));
    }
    let on_disk = std::fs::read_to_string(_r.path().join(harmful)).unwrap();
    assert!(on_disk.contains("exponential backoff"));
    // It shows up in knowledge views and survives a reload.
    let view = Knowledge::open(kd.path(), kd.path()).view();
    let entry = view["vault_notes"].as_array().unwrap().iter().find(|n| n["path"] == harmful).unwrap();
    assert_eq!(entry["retired"], true);
}

#[test]
fn holdout_is_adjustable_and_random_by_default() {
    let kd = tempfile::tempdir().unwrap();
    let k = Knowledge::open(kd.path(), kd.path());
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for _ in 0..400 {
        *counts
            .entry(match k.vault_decide("A.md") {
                VaultPick::Show => "show",
                VaultPick::Hold => "hold",
                VaultPick::Skip => "skip",
            })
            .or_default() += 1;
    }
    let held = counts.get("hold").copied().unwrap_or(0);
    assert!((40..=170).contains(&held) && counts.get("show").copied().unwrap_or(0) > 200 && !counts.contains_key("skip"), "{counts:?}");
    k.set_holdout(1.0);
    assert_eq!(k.vault_decide("A.md"), VaultPick::Hold);
    k.set_holdout(0.0);
    assert_eq!(k.vault_decide("A.md"), VaultPick::Show);
}

fn pc(kind: &str) -> ProviderConfig {
    ProviderConfig { kind: kind.into(), base_url: None, api_key: None, model: "m".into(), concurrency: None, rpm: None, price_in: None, price_out: None }
}

async fn run_swarm(kind: &str, root: &Path, holdout: f64, script_tools: bool) -> (Arc<Scripted>, usize) {
    let repo = tempfile::tempdir().unwrap();
    put(repo.path(), "Cargo.toml", "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n");
    put(repo.path(), "src/lib.rs", "pub fn value() -> i32 {\n    1\n}\n");
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(EngineConfig::default_in(data.path().to_path_buf()));
    let m = Scripted::register(kind);
    m.simulate_cache.store(true, std::sync::atomic::Ordering::Relaxed);
    let agents = 4;
    m.script(
        "agent w-",
        (0..agents)
            .flat_map(|_| {
                let mut v = Vec::new();
                if script_tools {
                    v.push(call("vault_search", json!({"query": "value return"})));
                    v.push(call("vault_read", json!({"path": "Value Function.md"})));
                }
                v.push(call("finish", json!({"summary": "nothing to do"})));
                v
            })
            .collect(),
    );
    let mut spec = SwarmSpec::new(repo.path().to_path_buf(), "make value() return 2", Pattern::FanOut, agents, pc(kind));
    spec.stream_tokens = false;
    spec.learn = true;
    spec.max_steps = 6;
    spec.stop_on_first = false;
    spec.vault = Some(settings(root, false));
    let sw = Swarm::prepare(spec, engine, Arc::new(LlmScheduler::new())).await.unwrap();
    sw.knowledge.set_holdout(holdout);
    sw.run().await.unwrap();
    (m, agents)
}

fn first_requests(m: &Scripted) -> Vec<ChatRequest> {
    m.requests.lock().iter().filter(|r| r.messages.len() == 3 && r.messages[2].content.contains("You are agent w-")).cloned().collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn notes_go_after_the_shared_prefix_and_keys_never_reach_the_model() {
    let root = tempfile::tempdir().unwrap();
    make_vault(root.path());
    let (m, agents) = run_swarm("mock-vault-a", root.path(), 0.0, true).await;
    let firsts = first_requests(&m);
    assert_eq!(firsts.len(), agents);
    for q in &firsts {
        assert_eq!(q.messages[0].role, Role::System);
        assert_eq!(q.messages[0].content.as_bytes(), firsts[0].messages[0].content.as_bytes(), "system prompt must stay byte-identical");
        assert_eq!(q.messages[1].content.as_bytes(), firsts[0].messages[1].content.as_bytes(), "goal message must stay byte-identical");
        assert!(!q.messages[0].content.contains("From your notes") && !q.messages[1].content.contains("From your notes"));
        let own = &q.messages[2].content;
        assert!(own.contains("From your notes") && own.contains("### Value Function.md"), "{own}");
        assert!(own.find("Your task:").unwrap() < own.find("From your notes").unwrap());
        assert!(q.tools.iter().any(|t| t.name == "vault_search") && q.tools.iter().any(|t| t.name == "vault_read"));
    }
    // Nothing the model was sent, anywhere in any request, holds the key.
    for r in m.requests.lock().iter() {
        for msg in &r.messages {
            assert!(!msg.content.contains(FAKE_KEY), "key leaked: {}", msg.content);
        }
    }
    // The tools worked: results came back as tool messages with the note and a redaction marker.
    let all: String = m.requests.lock().iter().flat_map(|r| r.messages.iter().map(|x| x.content.clone())).collect::<Vec<_>>().join("\n");
    assert!(all.contains("Value Function.md") && all.contains("[redacted"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn withheld_notes_stay_out_of_every_request() {
    let root = tempfile::tempdir().unwrap();
    make_vault(root.path());
    let (m, agents) = run_swarm("mock-vault-b", root.path(), 1.0, false).await;
    let firsts = first_requests(&m);
    assert_eq!(firsts.len(), agents);
    for q in &firsts {
        assert!(!q.messages[2].content.contains("From your notes"), "{}", q.messages[2].content);
        assert!(!q.messages.iter().any(|x| x.content.contains("value() must return 2 in release builds")));
    }
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else {
                out.insert(p.clone(), std::fs::read(&p).unwrap());
            }
        }
    }
    let mut m = BTreeMap::new();
    walk(root, &mut m);
    m
}

fn lesson(key: &str, text: &str) -> LessonNote {
    LessonNote {
        key: key.into(),
        text: text.into(),
        files: vec!["src/gateway.rs".into()],
        source_run: "swarm-1/w-0".into(),
        score: 0.4,
        evidence: vec!["tests: 12 passed, 0 failed".into()],
        from_notes: vec!["Projects/Payment Gateway.md".into()],
    }
}

#[test]
fn write_back_creates_updates_and_stays_inside_write_dir() {
    let (root, _d, v) = setup(true);
    let before = snapshot(root.path());
    let a = "The gateway retries live in `src/gateway.rs` and use Retry::backoff with a three attempt cap.";
    let b = "Charge amounts are integer cents; never convert them to floating point in src/money.rs.";
    let rep = v.write_lessons("my repo", &[lesson("k1", a), lesson("k2", b)]).unwrap();
    assert_eq!(rep.created.len(), 2, "{rep:?}");
    let after = snapshot(root.path());
    // Nothing outside throng/ changed.
    for (p, bytes) in &before {
        assert_eq!(after.get(p), Some(bytes), "{} changed", p.display());
    }
    let new: Vec<&PathBuf> = after.keys().filter(|p| !before.contains_key(*p)).collect();
    assert_eq!(new.len(), 4, "two lessons, project note, index: {new:?}");
    assert!(new.iter().all(|p| p.starts_with(root.path().join("throng"))), "{new:?}");
    let a_note = std::fs::read_to_string(root.path().join(&rep.created[0]).to_str().unwrap().replace('\\', "/")).unwrap();
    assert!(a_note.starts_with("---\ntags: [throng, lesson, my-repo]\nsource_run: swarm-1/w-0\nverified: true\ncreated: 20"), "{a_note}");
    assert!(a_note.contains("\nscore: 0.40\n---\n"), "{a_note}");
    assert!(a_note.contains(a) && a_note.contains("## Evidence") && a_note.contains("tests: 12 passed"), "{a_note}");
    assert!(a_note.contains("[[my repo]]") && a_note.contains("[[Payment Gateway]]"), "{a_note}");
    let project = std::fs::read_to_string(root.path().join("throng/my repo.md")).unwrap();
    for r in &rep.created {
        let stem = Path::new(r).file_stem().unwrap().to_string_lossy().to_string();
        assert!(project.contains(&format!("[[{stem}]]")), "{project}");
    }
    let index = std::fs::read_to_string(root.path().join("throng/throng Index.md")).unwrap();
    assert_eq!(index.lines().filter(|l| l.starts_with("- [[")).count(), 2, "{index}");
    // The same lesson again (reworded, same idea): updated, not duplicated.
    let again = "The gateway retries live in `src/gateway.rs`, and use Retry::backoff with a three attempt cap";
    let mut l = lesson("k3", again);
    l.source_run = "swarm-2/w-1".into();
    let rep2 = v.write_lessons("my repo", &[l]).unwrap();
    assert!(rep2.created.is_empty() && rep2.updated.len() == 1, "{rep2:?}");
    let a_after = std::fs::read_to_string(root.path().join(&rep2.updated[0])).unwrap();
    assert!(a_after.contains("run: swarm-2/w-1") && a_after.contains("run: swarm-1/w-0"), "{a_after}");
    assert_eq!(a_after.matches("[[Payment Gateway]]").count(), 1);
    let names: Vec<_> = std::fs::read_dir(root.path().join("throng")).unwrap().flatten().collect();
    assert_eq!(names.len(), 4, "no near-duplicate note, no temp files left");
    let index2 = std::fs::read_to_string(root.path().join("throng/throng Index.md")).unwrap();
    assert_eq!(index2.lines().filter(|l| l.starts_with("- [[")).count(), 2, "an update adds no index line");
    assert!(v.is_written("k1") && v.is_written("k3") && v.written_count() == 2);
    // Written notes are not fed back as vault notes.
    assert!(Vault::open(settings(root.path(), true), _d.path()).paths().iter().all(|p| !p.starts_with("throng/")));
}

#[test]
fn write_false_writes_nothing_and_write_dir_cannot_escape() {
    let (root, _d, v) = setup(false);
    let before = snapshot(root.path());
    let rep = v.write_lessons("r", &[lesson("k", "Something specific lives in `src/a.rs` and matters a lot.")]).unwrap();
    assert!(rep.created.is_empty() && rep.updated.is_empty());
    assert_eq!(snapshot(root.path()), before);
    assert!(!root.path().join("throng").exists());
    for bad in ["../escape", "/abs", "a/../../b"] {
        let mut s = settings(root.path(), true);
        s.write_dir = bad.into();
        let v2 = Vault::open(s, _d.path());
        assert!(v2.write_lessons("r", &[lesson("k", "Something specific lives in `src/a.rs` and matters a lot.")]).is_err(), "{bad}");
    }
    assert_eq!(snapshot(root.path()), before);
    assert!(!root.path().parent().unwrap().join("escape").exists());
}

#[test]
fn stop_word_only_queries_match_as_a_phrase() {
    let (_d, _data, v) = setup(false);
    assert!(v.search("to do", 10).is_empty(), "nothing says to do yet");
    let root = v.settings.paths[0].clone();
    put(&root, "Tasks.md", "# Tasks\n\n## To-Do\n\n- [ ] ship the release\n- [x] fix the parser\n");
    put(&root, "Inbox.md", "# Inbox\n\nthings to do this week\n");
    let v = Vault::open(v.settings.clone(), _data.path());
    let hits = v.search("to do", 10);
    let paths: Vec<&str> = hits.iter().map(|h| h.path.as_str()).collect();
    assert!(paths.contains(&"Tasks.md") && paths.contains(&"Inbox.md"), "{paths:?}");
    assert!(hits.iter().all(|h| h.via == "phrase"));
    let boxes = v.search("- [ ]", 10);
    assert_eq!(boxes.first().map(|h| h.path.as_str()), Some("Tasks.md"));
    assert!(v.search("  ", 10).is_empty());
}

#[test]
fn write_back_does_not_recreate_a_missing_vault() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("moved");
    let v = Vault::open(settings(&root, true), data.path());
    assert!(v.write_lessons("project", &[lesson("one", "test")]).is_err());
    assert!(!root.exists());
}
