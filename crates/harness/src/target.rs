//! Target pattern: drive a test suite from failing to passing.
//!
//! Each round grades the current code, groups the failing tests by the error
//! they fail with, and gives every agent one group with concrete examples
//! (extra agents race on the biggest groups). An agent's work is kept only if
//! more tests pass and no passing test breaks; winners are merged one at a
//! time and re-graded after each merge. With `ledger` on, every round that
//! makes progress is written into the repository and committed, with the
//! numbers in the commit trailers and in `proof/ledger.jsonl`, so the history
//! is the record of what the swarm did.

use super::*;
use crate::agent::Grade;
use std::collections::BTreeMap;
use std::process::Command;

/// Failing tests that fail the same way.
#[derive(Clone, Debug)]
pub struct Cluster {
    pub key: String,
    pub tests: Vec<String>,
    /// (test, failure text) examples.
    pub examples: Vec<(String, String)>,
}

/// The `---- name stdout ----` blocks of libtest output, by test name.
pub fn failure_blocks(out: &str) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    let mut cur: Option<(String, Vec<&str>)> = None;
    for line in out.lines() {
        let t = line.trim_end();
        let starts = t.starts_with("---- ") && t.ends_with(" stdout ----");
        if starts || t == "failures:" || t.starts_with("test result:") {
            if let Some((n, b)) = cur.take() {
                m.insert(n, b.join("\n"));
            }
            if starts {
                cur = Some((t[5..t.len() - 12].trim().to_string(), Vec::new()));
            }
            continue;
        }
        if let Some((_, b)) = cur.as_mut() {
            if !t.starts_with("thread '") && !t.starts_with("note: run with") && !t.is_empty() {
                b.push(line);
            }
        }
    }
    if let Some((n, b)) = cur.take() {
        m.insert(n, b.join("\n"));
    }
    m
}

/// A line with the specifics taken out, so the same kind of failure maps to
/// the same key: numbers become #, quoted text becomes "…".
fn normalize(line: &str) -> String {
    let mut out = String::new();
    let mut chars = line.trim().chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' {
            out.push_str("\"…\"");
            for d in chars.by_ref() {
                if d == '"' {
                    break;
                }
            }
        } else if c.is_ascii_digit() {
            out.push('#');
            while chars.peek().is_some_and(|d| d.is_ascii_alphanumeric()) {
                chars.next();
            }
        } else {
            out.push(c);
        }
    }
    out.chars().take(200).collect()
}

/// Group failing tests by the most specific line of their failure output:
/// the first line that is not shared by nearly every failure (headers like
/// "3 of 10 records failed" are skipped that way).
pub fn cluster_failures(blocks: &BTreeMap<String, String>) -> Vec<Cluster> {
    let n = blocks.len().max(1);
    let mut freq: HashMap<String, usize> = HashMap::new();
    let norm: Vec<(String, Vec<String>)> = blocks
        .iter()
        .map(|(t, b)| {
            let mut seen = HashSet::new();
            let lines: Vec<String> = b.lines().map(normalize).filter(|l| !l.is_empty() && seen.insert(l.clone())).collect();
            for l in &lines {
                *freq.entry(l.clone()).or_default() += 1;
            }
            (t.clone(), lines)
        })
        .collect();
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (t, lines) in &norm {
        // Candidates: lines not shared by nearly every failure. Of those, the
        // most widely shared one names the cause (a reason beats the query
        // text); a failure with only unique lines keys on its first one.
        let cands: Vec<&String> = lines.iter().filter(|l| (freq[*l] as f64) < 0.9 * n as f64 || n < 3).collect();
        let key = cands
            .iter()
            .enumerate()
            .filter(|(_, l)| freq[**l] > 1)
            .max_by_key(|(i, l)| (freq[**l], std::cmp::Reverse(*i)))
            .map(|(_, l)| (*l).clone())
            .or_else(|| cands.first().map(|l| (*l).clone()))
            .or_else(|| lines.first().cloned())
            .unwrap_or_else(|| "fails with no output".into());
        groups.entry(key).or_default().push(t.clone());
    }
    let mut out: Vec<Cluster> = groups
        .into_iter()
        .map(|(key, tests)| {
            let examples = tests.iter().take(4).map(|t| (t.clone(), blocks[t].chars().take(900).collect())).collect();
            Cluster { key, tests, examples }
        })
        .collect();
    out.sort_by(|a, b| b.tests.len().cmp(&a.tests.len()).then(a.key.cmp(&b.key)));
    out
}

impl Swarm {
    async fn grade(self: &Arc<Self>, project: &Arc<throng_engine::Project>, state: &WorkspaceState) -> Result<(Grade, CheckResult)> {
        let r = self.engine.check(project, state, project.default_profile(), "grader", Priority::Blocking, false).await?;
        Ok((Grade::of(&r), r))
    }

    pub(super) async fn target(self: &Arc<Self>, project: &Arc<throng_engine::Project>, base: &WorkspaceState, tree: &str) -> Result<(WorkspaceState, usize, String)> {
        let mut integration = base.clone();
        // What the ledger last wrote into the repository (starts as the snapshot).
        let mut disk = base.clone();
        let (mut cur, mut check) = self.grade(project, &integration).await?;
        let total_tests = cur.passed + cur.failing.len() as u64;
        self.log(format!("target: {} of {} tests pass at the start", cur.passed, total_tests));
        if !cur.ran {
            return Err(anyhow!("the test suite does not build or run at the start, so there is nothing to measure against:\n{}", check.summary));
        }
        let start_passed = cur.passed;
        let mut history = Vec::new();
        let mut kept_total = 0;
        let mut barren = 0;
        for round in 0..self.spec.max_rounds.max(1) {
            if self.cancel.is_cancelled() || self.budget.stopped().is_some() {
                break;
            }
            if cur.failing.is_empty() {
                self.log("every test passes");
                break;
            }
            self.cycle.store(round, std::sync::atomic::Ordering::Relaxed);
            let out: String = check.units.iter().map(|u| u.output.as_str()).collect::<Vec<_>>().join("\n");
            let blocks: BTreeMap<String, String> = failure_blocks(&out).into_iter().filter(|(t, _)| cur.failing.contains(t)).collect();
            let clusters = cluster_failures(&blocks);
            if clusters.is_empty() {
                self.log("tests fail but their output names no failures; stopping");
                break;
            }
            let agents = self.spec.agents.max(1);
            self.log(format!(
                "round {}: {} of {total_tests} pass; {} failure group(s), largest: {} test(s) with \"{}\"",
                round + 1,
                cur.passed,
                clusters.len(),
                clusters[0].tests.len(),
                clusters[0].key
            ));
            let tokens_before = self.budget.tokens();
            let baseline = Arc::new(cur.clone());
            let groups = clusters.len().min(agents);
            let sem = Arc::new(tokio::sync::Semaphore::new(agents));
            let mut set = tokio::task::JoinSet::new();
            let offset = self.snapshot.lock().agents.len();
            // A timed round: at its end the agents are stopped and their work
            // so far is graded like any finished work.
            let round_end = Token::default();
            if let Some(secs) = self.spec.round_secs {
                let t = round_end.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
                    t.cancel();
                });
            }
            for i in 0..agents {
                let c = &clusters[i % groups];
                let race = i / groups;
                let task = self.target_task(c, race, cur.passed, total_tests);
                let mut spec = self.spec_for(offset + i, Role::Worker, task, integration.clone(), vec![], tree.to_string());
                spec.target = Some(baseline.clone());
                spec.require_change = false;
                if race > 0 {
                    spec.temperature = Some(0.2 + 0.15 * race as f32);
                }
                let me = self.clone();
                let p = project.clone();
                let sem = sem.clone();
                let cancel = self.linked(&round_end);
                set.spawn(async move {
                    let _permit = sem.acquire_owned().await;
                    me.run_one(spec, p, cancel).await
                });
            }
            let mut results = Vec::new();
            while let Some(r) = set.join_next().await {
                if let Ok(r) = r {
                    results.push(r);
                }
            }
            round_end.cancel();
            // Best first, then merge one at a time, keeping a merge only if
            // the merged code is still progress over what we had.
            let mut winners: Vec<(u64, AgentResult)> =
                results.iter().filter(|r| r.state == AgentState::Verified && r.files_changed > 0).map(|r| (r.check.as_ref().map(|c| Grade::of(c).passed).unwrap_or(0), r.clone())).collect();
            winners.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.id.cmp(&b.1.id)));
            let mut merged = integration.clone();
            let mut merged_grade = cur.clone();
            let mut merged_check = check.clone();
            let mut kept = Vec::new();
            let mut notes = Vec::new();
            for (_, r) in &winners {
                let candidate = match merge_into(&merged, &integration, &r.final_state) {
                    Ok(m) => m,
                    Err(e) => {
                        notes.push(format!("{}: {e}", r.id));
                        continue;
                    }
                };
                if changed_between(&integration, &candidate).iter().any(|p| !self.writable(p)) {
                    notes.push(format!("{}: touched read-only files", r.id));
                    continue;
                }
                let (g, c) = self.grade(project, &candidate).await?;
                let (ok, detail) = merged_grade.improved_by(&g);
                if ok {
                    notes.push(format!("{}: kept ({detail})", r.id));
                    merged = candidate;
                    merged_grade = g;
                    merged_check = c;
                    kept.push(r.id.clone());
                } else {
                    notes.push(format!("{}: dropped when merged ({detail})", r.id));
                }
            }
            self.emit(SwarmEvent::Merge { agents: kept.clone(), ok: !kept.is_empty(), detail: notes.join("; ") });
            let line = format!("round {}: {} -> {} of {total_tests} tests pass; kept {} of {} agents", round + 1, cur.passed, merged_grade.passed, kept.len(), results.len());
            self.log(line.clone());
            history.push(line);
            if kept.is_empty() {
                barren += 1;
                if barren >= 3 {
                    self.log("three rounds in a row made no progress; stopping");
                    break;
                }
                continue;
            }
            barren = 0;
            kept_total += kept.len();
            if self.spec.ledger {
                let round_tokens = self.budget.tokens().saturating_sub(tokens_before);
                match self.ledger_commit(round + 1, &merged, &disk, &kept, results.len(), &cur, &merged_grade, total_tests, round_tokens) {
                    Ok(()) => disk = merged.clone(),
                    Err(e) => {
                        self.emit(SwarmEvent::Log { level: "warn".into(), text: format!("could not record round {} in the repository: {e:#}", round + 1) });
                    }
                }
            }
            integration = merged;
            cur = merged_grade;
            check = merged_check;
        }
        Ok((integration, kept_total, format!("{} -> {} of {total_tests} tests pass.\n{}", start_passed, cur.passed, history.join("\n"))))
    }

    fn writable(&self, p: &str) -> bool {
        let p = p.replace('\\', "/");
        self.spec.writable.is_empty() || self.spec.writable.iter().any(|w| p.starts_with(w.as_str()))
    }

    fn target_task(&self, c: &Cluster, race: usize, passed: u64, total: u64) -> String {
        let n = c.examples.len().max(1);
        let ex: Vec<String> = (0..n.min(3)).map(|k| &c.examples[(k + race) % n]).map(|(t, b)| format!("--- {t}\n{b}")).collect();
        let mut writable = if self.spec.writable.is_empty() { String::new() } else { format!(" You may only change files under {}; everything else is read-only.", self.spec.writable.join(", ")) };
        if let Some(secs) = self.spec.round_secs {
            writable.push_str(&format!(" This round lasts about {} minutes: when it ends you are stopped and whatever you have is graded, so keep the code building and hand back as soon as PROGRESS is yes. The next round continues from the merged result.", secs / 60));
        }
        format!(
            "{goal}\n\nScore now: {passed} of {total} tests pass.{writable}\n\nYour assignment: {count} failing test(s) fail like this: `{key}`\nExamples:\n{ex}\n\nMake as many of these pass as you can without breaking any test that passes now. Run `check` to see the score: your work is kept only if more tests pass than {passed} and no passing test fails. Keep each source file under about 500 lines so it fits in your context (split code into modules). Do not read large data or corpus files whole; the failures above show what is being tested.",
            goal = self.spec.goal,
            count = c.tests.len(),
            key = c.key,
            ex = ex.join("\n"),
        )
    }

    /// Write the round's code into the repository and commit it, with the
    /// numbers in the trailers and a line in proof/ledger.jsonl.
    #[allow(clippy::too_many_arguments)]
    fn ledger_commit(&self, round: usize, state: &WorkspaceState, disk: &WorkspaceState, kept: &[String], agents: usize, before: &Grade, after: &Grade, total: u64, tokens: u64) -> Result<()> {
        let repo = &self.spec.repo;
        // Never write a whole file over content the run did not start from:
        // each file must still be what this run last wrote (or the snapshot).
        {
            let memo = throng_engine::tree::HashMemo::default();
            let mut stale = Vec::new();
            for p in state.changed() {
                if !self.writable(&p) || throng_engine::tree::is_git_path(&p) {
                    continue;
                }
                let f = repo.join(&p);
                let now = if f.is_file() { Some(memo.hash_file(&f)?.0) } else { None };
                if now != disk.hash_of(&p) && now != state.hash_of(&p) {
                    stale.push(p);
                }
            }
            if !stale.is_empty() {
                return Err(anyhow!("not written: these files changed in the repository since the run started: {}", stale.join(", ")));
            }
        }
        let mut files = Vec::new();
        for p in state.changed() {
            if !self.writable(&p) || throng_engine::tree::is_git_path(&p) {
                continue;
            }
            let dest = repo.join(&p);
            match state.read(&p) {
                Ok(b) => {
                    if let Some(d) = dest.parent() {
                        std::fs::create_dir_all(d)?;
                    }
                    let b = match dest.is_file().then(|| std::fs::read(&dest).ok()).flatten() {
                        Some(old) => crate::repo::match_eol(&old, b),
                        None => b,
                    };
                    std::fs::write(&dest, b)?;
                }
                Err(_) => {
                    let _ = std::fs::remove_file(&dest);
                }
            }
            files.push(p);
        }
        let model = format!("{}/{}", self.spec.provider.kind, self.spec.provider.model);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        let entry = serde_json::json!({
            "ts_ms": now, "run": self.id, "round": round, "model": model, "agents": agents, "kept": kept,
            "tests_before": before.passed, "tests_after": after.passed, "tests_total": total,
            "tokens": tokens, "files": files,
        });
        let proof = repo.join("proof");
        std::fs::create_dir_all(proof.join("runs"))?;
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().create(true).append(true).open(proof.join("ledger.jsonl"))?;
            writeln!(f, "{entry}")?;
        }
        let log = self.run_dir.join("events.jsonl");
        if log.exists() {
            std::fs::copy(&log, proof.join("runs").join(format!("{}.events.jsonl", self.id)))?;
        }
        // Claude Code workers' full sessions.
        if let Ok(rd) = std::fs::read_dir(self.run_dir.join("work")) {
            let dest = proof.join("runs").join(&self.id);
            for e in rd.flatten() {
                let p = e.path();
                if p.to_string_lossy().ends_with(".claude.jsonl") {
                    std::fs::create_dir_all(&dest)?;
                    std::fs::copy(&p, dest.join(e.file_name()))?;
                }
            }
        }
        let msg = format!(
            "round {round}: {} -> {} of {total} tests pass\n\nKept work from {}.\n\nThrong-Run: {}\nRound: {round}\nModel: {model}\nAgents: {agents}\nKept: {}\nTokens: {tokens}\nTests-Before: {}\nTests-After: {}\nTests-Total: {total}\n",
            before.passed,
            after.passed,
            kept.join(", "),
            self.id,
            kept.join(", "),
            before.passed,
            after.passed
        );
        let git = |args: &[&str]| -> Result<()> {
            let o = Command::new("git").current_dir(repo).args(args).output()?;
            if !o.status.success() {
                return Err(anyhow!("git {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim()));
            }
            Ok(())
        };
        let mut add = vec!["add", "--", "proof"];
        for w in &self.spec.writable {
            add.push(w.as_str());
        }
        git(&add)?;
        git(&["-c", "user.name=throng swarm", "-c", "user.email=swarm@throng.local", "commit", "-q", "-m", &msg])?;
        self.log(format!("round {round} recorded in {} (git commit and proof/ledger.jsonl)", repo.display()));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_failures_by_their_specific_line() {
        let out = "running 3 tests\n\nfailures:\n\n---- a_1 stdout ----\n\nthread 'a_1' panicked at tests\\slt.rs:18:1:\n2 of 10 records failed in x chunk 1:\n  line 12: query failed: not implemented\n    sql: SELECT 1\nnote: run with `RUST_BACKTRACE=1`\n\n---- a_2 stdout ----\n\nthread 'a_2' panicked at tests\\slt.rs:18:1:\n3 of 10 records failed in x chunk 2:\n  line 40: query failed: not implemented\n    sql: SELECT 2\n\n---- b_1 stdout ----\n\nthread 'b_1' panicked at tests\\slt.rs:18:1:\n1 of 10 records failed in x chunk 3:\n  line 77: statement failed: no such table \"t9\"\n    sql: INSERT INTO t9 VALUES(1)\n\nfailures:\n    a_1\n    a_2\n    b_1\n\ntest result: FAILED. 0 passed; 3 failed\n";
        let b = failure_blocks(out);
        assert_eq!(b.len(), 3);
        assert!(b["a_1"].contains("not implemented"));
        let c = cluster_failures(&b);
        assert_eq!(c.len(), 2, "{c:?}");
        assert_eq!(c[0].tests, vec!["a_1", "a_2"]);
        assert!(c[0].key.contains("query failed: not implemented"), "{}", c[0].key);
        assert!(c[1].key.contains("no such table \"…\""), "{}", c[1].key);
    }

    #[test]
    fn groups_by_reason_not_by_query_text() {
        // Round 2 of a real run: the header and one reason are on most
        // failures, each query line is unique.
        let mut blocks = BTreeMap::new();
        for i in 0..8 {
            blocks.insert(
                format!("q_{i}"),
                format!(
                    "1 of 10 records failed in x chunk {i}:
  line {i}0: query failed: not implemented
    sql: SELECT x{i}, y{i} FROM t{i}"
                ),
            );
        }
        for i in 0..2 {
            blocks.insert(
                format!("s_{i}"),
                format!(
                    "1 of 10 records failed in x chunk {i}:
  line {i}5: statement failed: no such table: v{i}
    sql: CREATE VIEW v{i} AS SELECT 1"
                ),
            );
        }
        let c = cluster_failures(&blocks);
        assert_eq!(c.len(), 2, "{:?}", c.iter().map(|c| &c.key).collect::<Vec<_>>());
        assert!(c[0].key.contains("query failed: not implemented"), "{}", c[0].key);
        assert_eq!(c[0].tests.len(), 8);
        assert!(c[1].key.contains("no such table"), "{}", c[1].key);
    }

    #[test]
    fn grade_requires_progress_without_regressions() {
        let g = |p: u64, f: &[&str]| Grade { passed: p, failing: f.iter().map(|s| s.to_string()).collect(), ran: true };
        let base = g(10, &["x", "y"]);
        assert!(base.improved_by(&g(11, &["y"])).0);
        assert!(!base.improved_by(&g(11, &["y", "z"])).0, "a passing test broke");
        assert!(!base.improved_by(&g(10, &["x", "y"])).0, "no progress");
    }
}
