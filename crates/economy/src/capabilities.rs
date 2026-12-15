//! The capability library and the development loop: the node builds the
//! tools it is missing, verifies them, keeps them, shares them with its
//! workers, measures them and rolls them back.
//!
//! * The library is a git repository on the node (`library_dir`, root owned;
//!   containers and workers mount it read-only). Each capability is a
//!   directory `<name>/` with a `capability.toml` manifest (name, purpose,
//!   kind, interface, entrypoint, tests, `provides`, pinned dependencies,
//!   lockfiles, sources, licenses). Each promotion is a commit and a tag
//!   `<name>/v<N>`; old versions stay. `active.json` (committed) says which
//!   version is in use; a rollback re-points it.
//! * Development: a `develop_capability` action (the node's own, or queued
//!   automatically when a job fails with `missing_capability`) becomes a
//!   code job on the workspace `cap-<name>`, worked by the swarm's workers in
//!   the toolbox (research with the browser and the web, build, install
//!   dependencies there only) and accepted only when throng's engine verified
//!   it. Then promotion runs the verification in a fresh toolbox container
//!   (`capcheck`, root owned): manifest checks, exact dependency pins and
//!   lockfiles (with their hashes recorded), install from the lockfiles,
//!   the tests, a known-vulnerability scan (OSV) and the license rules. Only
//!   a passing revision is promoted.
//! * Use: an active capability that `provides = ["effector:<kind>[:<platform>]"]`
//!   performs that kind of outward action, but only through the policy gate,
//!   which judges the action, never the plugin's claims. Every job goal lists
//!   the relevant active capabilities, pinned by version and commit.
//! * Measurement: every use is recorded with its job, strategy and outcome;
//!   `capabilities` shows uses, failure rate and the ledger net of the
//!   strategies that used each version. A version that fails clearly more
//!   often than the one before it (enough uses of both) is rolled back
//!   automatically.
//!
//! What this code can never touch: the node's home (policy, ledger, actions
//! log, owner queue, stop), the broker, host and router config and the
//! binaries. Capabilities run only as the unprivileged user in the toolbox
//! container, with only their own data directory writable.

use crate::util::{blake3_hex, now, read_json_or_default, rfc3339, write_json_atomic};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CapCfg {
    pub enabled: bool,
    /// The library repository.
    pub library_dir: PathBuf,
    /// Exported versions the toolbox runs (`<run_dir>/<name>-v<N>`).
    pub run_dir: PathBuf,
    /// The verification script, mounted read-only into the check container.
    pub capcheck: PathBuf,
    /// A job that fails with `missing_capability:effector:...` queues a
    /// `develop_capability` job for it (deduplicated).
    pub auto_develop: bool,
    pub max_develop_per_day: usize,
    pub develop_budget_usd: f64,
    /// Kinds that are never developed automatically: they need the owner
    /// (they go to the owner-actions queue instead).
    pub owner_only: Vec<String>,
    /// Licenses refused because they conflict with commercial use of the
    /// node's services; anything not on `licenses_ok` is refused too.
    pub licenses_blocked: Vec<String>,
    pub licenses_ok: Vec<String>,
    /// Fail on known vulnerabilities at or above this severity
    /// (`LOW`, `MODERATE`, `HIGH`, `CRITICAL`).
    pub vuln_fail_at: String,
    pub check_timeout_s: u64,
    pub run_timeout_s: u64,
    /// Automatic rollback: both versions have this many uses, and the new
    /// failure rate exceeds the old one by `rollback_margin`.
    pub rollback_min_uses: usize,
    pub rollback_margin: f64,
}

impl Default for CapCfg {
    fn default() -> Self {
        CapCfg {
            enabled: false,
            library_dir: PathBuf::from("/srv/throng-capabilities/library"),
            run_dir: PathBuf::from("/srv/throng-capabilities/run"),
            capcheck: PathBuf::from("/usr/libexec/throng-toolbox/capcheck.py"),
            auto_develop: true,
            max_develop_per_day: 3,
            develop_budget_usd: 1.0,
            owner_only: vec!["spend".into(), "move_money".into(), "sign_contract".into()],
            licenses_blocked: ["AGPL", "SSPL", "BUSL", "Commons-Clause", "CC-BY-NC", "PolyForm-Noncommercial", "Elastic-2.0", "Prosperity"].iter().map(|s| s.to_string()).collect(),
            licenses_ok: [
                "MIT",
                "MIT-0",
                "Apache-2.0",
                "BSD-2-Clause",
                "BSD-3-Clause",
                "ISC",
                "0BSD",
                "Zlib",
                "Unlicense",
                "CC0-1.0",
                "MPL-2.0",
                "Python-2.0",
                "PSF-2.0",
                "BlueOak-1.0.0",
                "LGPL-2.1",
                "LGPL-3.0",
                "GPL-2.0",
                "GPL-3.0",
                "Unicode-3.0",
                "Unicode-DFS-2016",
                "BSL-1.0",
                "CC-BY-4.0",
                "OpenSSL",
                "HPND",
                "X11",
                "Artistic-2.0",
                "EPL-2.0",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            vuln_fail_at: "HIGH".into(),
            check_timeout_s: 1200,
            run_timeout_s: 300,
            rollback_min_uses: 5,
            rollback_margin: 0.25,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Dependency {
    pub ecosystem: String,
    pub name: String,
    pub version: String,
    pub license: String,
}

/// `capability.toml`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Manifest {
    pub name: String,
    pub purpose: String,
    /// tool, effector, adapter, skill, service
    pub kind: String,
    /// stdin-json (one JSON in, one JSON line out), cli, http, library
    pub interface: String,
    /// Run in the capability's directory inside the toolbox.
    pub entrypoint: String,
    /// Installs dependencies from the lockfiles (run by capcheck and before use).
    pub setup: String,
    pub tests: String,
    /// `effector:<kind>[:<platform>]` or `tool:<name>`
    pub provides: Vec<String>,
    pub dependencies: Vec<Dependency>,
    pub lockfiles: Vec<String>,
    pub sources: Vec<String>,
    pub licenses: Vec<String>,
    pub notes: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Active {
    pub version: u32,
    pub commit: String,
    pub tag: String,
    pub promoted_at: u64,
    pub job: Option<String>,
    pub provides: Vec<String>,
    pub purpose: String,
    pub interface: String,
    /// Earlier versions, newest last (rollback targets).
    pub history: Vec<u32>,
    pub rolled_back_from: Option<u32>,
}

pub type ActiveMap = BTreeMap<String, Active>;

pub fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 48 && n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') && !n.starts_with('-')
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=throng capabilities", "-c", "user.email=capabilities@throng.local", "-c", "safe.directory=*"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .context("run git")?;
    if !o.status.success() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// `git archive <rev> [path]` extracted into `dest`.
fn archive_extract(repo: &Path, rev: &str, path: Option<&str>, dest: &Path) -> Result<()> {
    let tarf = dest.with_extension("tar");
    let mut args = vec!["archive".to_string(), "-o".into(), tarf.to_string_lossy().into_owned(), rev.into()];
    if let Some(p) = path {
        args.push(p.into());
    }
    let a: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    git(repo, &a)?;
    fs::create_dir_all(dest)?;
    let st = Command::new("tar").arg("-xf").arg(&tarf).arg("-C").arg(dest).status().context("run tar")?;
    let _ = fs::remove_file(&tarf);
    if !st.success() {
        bail!("tar failed");
    }
    Ok(())
}

/// Checks a manifest on its own terms. Err(reasons).
pub fn check_manifest(m: &Manifest, dir: &Path, cfg: &CapCfg) -> std::result::Result<Vec<(String, String)>, Vec<String>> {
    let mut bad = vec![];
    if !valid_name(&m.name) {
        bad.push(format!("name {:?}: lowercase letters, digits and dashes", m.name));
    }
    if m.purpose.trim().is_empty() {
        bad.push("purpose is empty".into());
    }
    if m.entrypoint.trim().is_empty() && m.interface != "library" {
        bad.push("entrypoint is empty".into());
    }
    if m.tests.trim().is_empty() {
        bad.push("tests is empty (a capability is promoted only with passing tests)".into());
    }
    for p in &m.provides {
        let ok = p.starts_with("tool:") || (p.starts_with("effector:") && p.split(':').count() >= 2);
        if !ok {
            bad.push(format!("provides {p:?}: effector:<kind>[:<platform>] or tool:<name>"));
        }
        if let Some(k) = p.strip_prefix("effector:").map(|r| r.split(':').next().unwrap_or("")) {
            if !crate::executor::OUTWARD.contains(&k) {
                bad.push(format!("provides {p:?}: {k} is not an outward action kind"));
            }
            if cfg.owner_only.iter().any(|o| o == k) {
                bad.push(format!("provides {p:?}: {k} is reserved to the owner's instruments"));
            }
        }
    }
    let exact = regex::Regex::new(r"^=?=?v?\d+(\.\d+)*([-+.][0-9A-Za-z.-]+)?$").unwrap();
    for d in &m.dependencies {
        if !exact.is_match(d.version.trim()) {
            bad.push(format!("dependency {} {}: pin an exact version", d.name, d.version));
        }
        if let Err(e) = license_ok(&d.license, cfg) {
            bad.push(format!("dependency {}: {e}", d.name));
        }
    }
    for l in &m.licenses {
        if let Err(e) = license_ok(l, cfg) {
            bad.push(format!("license: {e}"));
        }
    }
    if !m.dependencies.is_empty() && m.lockfiles.is_empty() {
        bad.push("dependencies without a lockfile".into());
    }
    let mut hashes = vec![];
    for lf in &m.lockfiles {
        if lf.contains("..") || lf.starts_with('/') {
            bad.push(format!("lockfile {lf}: a path inside the capability"));
            continue;
        }
        match fs::read(dir.join(lf)) {
            Ok(b) => hashes.push((lf.clone(), blake3_hex(&b))),
            Err(_) => bad.push(format!("lockfile {lf} is missing")),
        }
    }
    if bad.is_empty() {
        Ok(hashes)
    } else {
        Err(bad)
    }
}

/// License rule: refused when it conflicts with commercial use, or unknown.
pub fn license_ok(l: &str, cfg: &CapCfg) -> std::result::Result<(), String> {
    let l = l.trim();
    if l.is_empty() || l.eq_ignore_ascii_case("unknown") || l.eq_ignore_ascii_case("UNLICENSED") {
        return Err("license unknown".into());
    }
    // an SPDX expression: every alternative of an OR may be chosen, so one OK alternative is enough
    let alts: Vec<&str> = l.split(" OR ").collect();
    let alt_ok = |a: &str| {
        let parts: Vec<&str> = a.trim_matches(['(', ')']).split(" AND ").map(|p| p.trim().trim_matches(['(', ')'])).collect();
        parts.iter().all(|p| {
            let p = p.trim_end_matches("-only").trim_end_matches("-or-later").trim_end_matches('+');
            !cfg.licenses_blocked.iter().any(|b| p.to_ascii_lowercase().starts_with(&b.to_ascii_lowercase())) && cfg.licenses_ok.iter().any(|o| o.eq_ignore_ascii_case(p))
        })
    };
    if alts.iter().any(|a| alt_ok(a)) {
        Ok(())
    } else {
        Err(format!("license {l:?} is unknown or conflicts with commercial use"))
    }
}

pub struct Library<'a> {
    pub cfg: &'a CapCfg,
    pub home: &'a Path,
}

impl Library<'_> {
    pub fn ensure(&self) -> Result<()> {
        let d = &self.cfg.library_dir;
        if !d.join(".git").exists() {
            fs::create_dir_all(d)?;
            git(d, &["init", "-q"])?;
            write_json_atomic(&d.join("active.json"), &ActiveMap::new())?;
            fs::write(
                d.join("README.txt"),
                "throng capability library: one directory per capability (capability.toml), versions are tags <name>/v<N>, active.json is what runs. Managed by throng-economy; do not edit by hand.\n",
            )?;
            git(d, &["add", "-A"])?;
            git(d, &["commit", "-q", "-m", "capability library"])?;
        }
        Ok(())
    }

    pub fn active(&self) -> ActiveMap {
        read_json_or_default(&self.cfg.library_dir.join("active.json")).unwrap_or_default()
    }

    fn save_active(&self, a: &ActiveMap, msg: &str) -> Result<()> {
        write_json_atomic(&self.cfg.library_dir.join("active.json"), a)?;
        git(&self.cfg.library_dir, &["add", "active.json"])?;
        git(&self.cfg.library_dir, &["commit", "-q", "-m", msg])?;
        Ok(())
    }

    /// The active capability providing an outward action kind (and platform).
    pub fn provider(&self, kind: &str, platform: Option<&str>) -> Option<(String, Active)> {
        let act = self.active();
        let want_p = platform.map(|p| format!("effector:{kind}:{}", p.to_ascii_lowercase()));
        let want_k = format!("effector:{kind}");
        act.iter()
            .find(|(_, a)| want_p.as_ref().is_some_and(|w| a.provides.iter().any(|p| p.eq_ignore_ascii_case(w))))
            .or_else(|| act.iter().find(|(_, a)| a.provides.iter().any(|p| p.eq_ignore_ascii_case(&want_k))))
            .map(|(n, a)| (n.clone(), a.clone()))
    }

    /// Up to `n` active capabilities, those sharing the most words with `text` first.
    pub fn relevant(&self, text: &str, n: usize) -> Vec<(String, Active)> {
        let words: Vec<String> = text.to_ascii_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| w.len() > 3).map(String::from).collect();
        let mut v: Vec<(usize, String, Active)> = self
            .active()
            .into_iter()
            .map(|(name, a)| {
                let hay = format!("{name} {} {}", a.purpose, a.provides.join(" ")).to_ascii_lowercase();
                (words.iter().filter(|w| hay.contains(w.as_str())).count(), name, a)
            })
            .collect();
        v.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        v.into_iter().take(n).map(|(_, n, a)| (n, a)).collect()
    }

    /// The block appended to job goals.
    pub fn goal_block(&self, text: &str) -> String {
        let r = self.relevant(text, 12);
        let mut s = String::from("\n\nCapability library (tools this node built and verified earlier; in the toolbox they are at /capabilities/<name>, pinned versions below; `git -C /capabilities show <tag>:<name>/capability.toml` shows one). Reuse or improve them instead of starting over; to build a missing tool, use the develop_capability action.\n");
        if r.is_empty() {
            s.push_str("(empty so far)\n");
        }
        for (n, a) in r {
            s.push_str(&format!(
                "- {n} v{} ({}, commit {}): {} [{}] interface {}\n",
                a.version,
                a.tag,
                &a.commit[..a.commit.len().min(10)],
                a.purpose.chars().take(160).collect::<String>(),
                a.provides.join(", "),
                a.interface
            ));
        }
        s
    }

    /// Promotes the workspace's committed capability as a new version after
    /// the verification passed. `check` runs the verification container.
    pub fn promote(&self, ws: &Path, job: Option<&str>, check: &mut dyn FnMut(&Path, &Manifest) -> std::result::Result<String, String>) -> std::result::Result<(String, u32), String> {
        self.ensure().map_err(|e| e.to_string())?;
        let head = git(ws, &["rev-parse", "HEAD"]).map_err(|e| e.to_string())?;
        let stage = self.cfg.run_dir.join(format!(".stage-{}", &head[..12]));
        let _ = fs::remove_dir_all(&stage);
        fs::create_dir_all(&stage).map_err(|e| e.to_string())?;
        archive_extract(ws, "HEAD", None, &stage).map_err(|e| format!("could not export the workspace: {e}"))?;
        let text = fs::read_to_string(stage.join("capability.toml")).map_err(|_| "the workspace has no capability.toml".to_string())?;
        let m: Manifest = toml::from_str(&text).map_err(|e| format!("capability.toml: {e}"))?;
        let hashes = check_manifest(&m, &stage, self.cfg).map_err(|b| b.join("; "))?;
        let report = check(&stage, &m)?;
        // into the library
        let lib = &self.cfg.library_dir;
        let dest = lib.join(&m.name);
        let _ = fs::remove_dir_all(&dest);
        let cp = Command::new("cp").arg("-a").arg(&stage).arg(&dest).status();
        let _ = fs::remove_dir_all(&stage);
        if !cp.map(|s| s.success()).unwrap_or(false) {
            return Err("copy into the library failed".into());
        }
        let _ = fs::remove_dir_all(dest.join(".git"));
        let mut act = self.active();
        let prev = act.get(&m.name).cloned();
        let version = prev.as_ref().map(|p| p.version.max(p.history.iter().copied().max().unwrap_or(0)) + 1).unwrap_or(1);
        let prov = json!({"version": version, "workspace_commit": head, "job": job, "lockfile_hashes": hashes, "verification": report, "promoted_at": rfc3339(now())});
        fs::write(dest.join("PROVENANCE.json"), serde_json::to_string_pretty(&prov).unwrap()).map_err(|e| e.to_string())?;
        let tag = format!("{}/v{version}", m.name);
        (|| -> Result<()> {
            git(lib, &["add", "-A", &m.name])?;
            git(lib, &["commit", "-q", "-m", &format!("promote {} v{version}{}", m.name, job.map(|j| format!(" (job {j})")).unwrap_or_default())])?;
            git(lib, &["tag", &tag])?;
            Ok(())
        })()
        .map_err(|e| e.to_string())?;
        let commit = git(lib, &["rev-parse", "HEAD"]).map_err(|e| e.to_string())?;
        let mut history = prev.as_ref().map(|p| p.history.clone()).unwrap_or_default();
        if let Some(p) = &prev {
            history.push(p.version);
        }
        act.insert(
            m.name.clone(),
            Active {
                version,
                commit,
                tag: tag.clone(),
                promoted_at: now(),
                job: job.map(String::from),
                provides: m.provides.clone(),
                purpose: m.purpose.clone(),
                interface: m.interface.clone(),
                history,
                rolled_back_from: None,
            },
        );
        self.save_active(&act, &format!("activate {tag}")).map_err(|e| e.to_string())?;
        Ok((m.name, version))
    }

    /// Re-points a capability to an earlier version (default: the one before).
    pub fn rollback(&self, name: &str, to: Option<u32>, why: &str) -> Result<u32> {
        let mut act = self.active();
        let a = act.get_mut(name).ok_or_else(|| anyhow!("no active capability {name}"))?;
        let target = match to {
            Some(v) => v,
            None => *a.history.last().ok_or_else(|| anyhow!("{name} has no earlier version"))?,
        };
        let tag = format!("{name}/v{target}");
        let commit = git(&self.cfg.library_dir, &["rev-list", "-n", "1", &tag]).with_context(|| format!("no version {tag}"))?;
        let from = a.version;
        a.history.retain(|v| *v != target);
        if from != target {
            a.history.push(from);
        }
        a.history.sort_unstable();
        a.version = target;
        a.commit = commit;
        a.tag = tag.clone();
        a.rolled_back_from = Some(from);
        if let Ok(t) = git(&self.cfg.library_dir, &["show", &format!("{tag}:{name}/capability.toml")]) {
            if let Ok(m) = toml::from_str::<Manifest>(&t) {
                a.provides = m.provides;
                a.purpose = m.purpose;
                a.interface = m.interface;
            }
        }
        self.save_active(&act, &format!("rollback {name} v{from} -> v{target}: {why}"))?;
        self.record(json!({"event": "rollback", "cap": name, "from": from, "to": target, "why": why}));
        Ok(target)
    }

    /// The exported files of the active (or given) version.
    pub fn export(&self, name: &str, a: &Active) -> Result<PathBuf> {
        let dir = self.cfg.run_dir.join(format!("{name}-v{}", a.version));
        if !dir.join("capability.toml").exists() {
            let tmp = self.cfg.run_dir.join(format!(".x-{name}-v{}", a.version));
            let _ = fs::remove_dir_all(&tmp);
            fs::create_dir_all(&tmp)?;
            archive_extract(&self.cfg.library_dir, &a.tag, Some(name), &tmp).with_context(|| format!("export {}", a.tag))?;
            let _ = fs::remove_dir_all(&dir);
            fs::rename(tmp.join(name), &dir)?;
            let _ = fs::remove_dir_all(&tmp);
        }
        Ok(dir)
    }

    fn uses_path(&self) -> PathBuf {
        self.home.join("capability-uses.jsonl")
    }

    pub fn record(&self, mut v: Value) {
        v["ts"] = json!(now());
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(self.uses_path()) {
            use std::io::Write;
            let _ = writeln!(f, "{v}");
        }
    }

    pub fn uses(&self) -> Vec<Value> {
        fs::read_to_string(self.uses_path()).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    /// Per capability version: (uses, failures, strategies).
    pub fn stats(&self) -> BTreeMap<(String, u32), (usize, usize, Vec<String>)> {
        let mut m: BTreeMap<(String, u32), (usize, usize, Vec<String>)> = BTreeMap::new();
        for u in self.uses() {
            if u["event"] != "use" {
                continue;
            }
            let k = (u["cap"].as_str().unwrap_or("").to_string(), u["version"].as_u64().unwrap_or(0) as u32);
            let e = m.entry(k).or_default();
            e.0 += 1;
            if u["ok"] != true {
                e.1 += 1;
            }
            if let Some(s) = u["strategy"].as_str() {
                if !e.2.iter().any(|x| x == s) {
                    e.2.push(s.to_string());
                }
            }
        }
        m
    }

    /// Automatic rollback of versions that fail clearly more than the one before.
    pub fn evaluate(&self) -> Vec<String> {
        let mut notes = vec![];
        let st = self.stats();
        for (name, a) in self.active() {
            let Some(prev) = a.history.last().copied() else { continue };
            if a.rolled_back_from.is_some() {
                continue;
            }
            let (Some(cur), Some(old)) = (st.get(&(name.clone(), a.version)), st.get(&(name.clone(), prev))) else { continue };
            if cur.0 < self.cfg.rollback_min_uses || old.0 < self.cfg.rollback_min_uses {
                continue;
            }
            let (rc, ro) = (cur.1 as f64 / cur.0 as f64, old.1 as f64 / old.0 as f64);
            if rc > ro + self.cfg.rollback_margin {
                let why = format!("v{} failed {:.0}% of {} uses, v{prev} {:.0}% of {}", a.version, rc * 100.0, cur.0, ro * 100.0, old.0);
                match self.rollback(&name, Some(prev), &why) {
                    Ok(_) => notes.push(format!("capability {name}: rolled back to v{prev} ({why})")),
                    Err(e) => notes.push(format!("capability {name}: rollback failed: {e}")),
                }
            }
        }
        notes
    }

    /// The table for `throng economy capabilities`.
    pub fn report(&self, ledger: Option<&crate::ledger::Ledger>) -> Vec<Value> {
        let st = self.stats();
        let act = self.active();
        let mut out = vec![];
        for ((name, v), (n, f, strategies)) in &st {
            let net: i64 = ledger.map(|l| strategies.iter().map(|s| l.strategy_net(s)).sum()).unwrap_or(0);
            out.push(json!({"cap": name, "version": v, "active": act.get(name).map(|a| a.version) == Some(*v), "uses": n, "failures": f, "failure_rate": if *n > 0 { *f as f64 / *n as f64 } else { 0.0 }, "strategies": strategies, "strategies_net_usd": net as f64 / 1e6}));
        }
        for (name, a) in &act {
            if !st.contains_key(&(name.clone(), a.version)) {
                out.push(
                    json!({"cap": name, "version": a.version, "active": true, "uses": 0, "failures": 0, "failure_rate": 0.0, "strategies": [], "strategies_net_usd": 0.0, "provides": a.provides}),
                );
            }
        }
        out
    }
}

/// Runs a command with a timeout; (exit code, stdout, stderr tail).
pub fn run_with_timeout(mut c: Command, stdin: Option<&[u8]>, timeout: Duration) -> std::result::Result<(i32, String, String), String> {
    use std::io::{Read, Write};
    c.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().map_err(|e| format!("start: {e}"))?;
    if let (Some(mut i), Some(b)) = (child.stdin.take(), stdin) {
        let _ = i.write_all(b);
    }
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    let ro = std::thread::spawn(move || {
        let mut s = Vec::new();
        if let Some(o) = out.as_mut() {
            let _ = o.take(4 << 20).read_to_end(&mut s);
        }
        s
    });
    let re = std::thread::spawn(move || {
        let mut s = Vec::new();
        if let Some(e) = err.as_mut() {
            let _ = e.take(256 << 10).read_to_end(&mut s);
        }
        s
    });
    let t = Instant::now();
    let code = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.code().unwrap_or(-1),
            Ok(None) if t.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("timed out after {}s", timeout.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
            Err(e) => return Err(e.to_string()),
        }
    };
    let o = String::from_utf8_lossy(&ro.join().unwrap_or_default()).into_owned();
    let e = String::from_utf8_lossy(&re.join().unwrap_or_default()).into_owned();
    let tail: String = e.lines().rev().take(12).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
    Ok((code, o, tail))
}

/// The verification container: capcheck (root owned, read-only) on a copy
/// of the candidate, as the toolbox user, with the network (to install).
pub fn verify_in_toolbox(cfg: &CapCfg, tb: &crate::toolbox::ToolboxCfg, stage: &Path, _m: &Manifest) -> std::result::Result<String, String> {
    if !tb.enabled {
        return Err("the toolbox is not enabled: capabilities cannot be verified".into());
    }
    crate::toolbox::chown_for_container(tb, stage);
    let run = crate::toolbox::Run {
        mounts: vec![(stage.to_path_buf(), "/cap".into(), false), (cfg.capcheck.clone(), "/opt/capcheck.py".into(), true)],
        workdir: Some("/cap".into()),
        env: vec![("VULN_FAIL_AT".into(), cfg.vuln_fail_at.clone()), ("LICENSES_OK".into(), cfg.licenses_ok.join(",")), ("LICENSES_BLOCKED".into(), cfg.licenses_blocked.join(","))],
        ..Default::default()
    };
    let mut c = Command::new(&tb.engine);
    c.args(tb.args(&run, "python3 /opt/capcheck.py /cap"));
    let (code, out, err) = run_with_timeout(c, None, Duration::from_secs(cfg.check_timeout_s))?;
    let last = out.lines().rev().find(|l| l.trim_start().starts_with('{')).unwrap_or("").to_string();
    if code == 0 {
        Ok(last)
    } else {
        Err(format!("verification failed (exit {code}): {} {}", last.chars().take(1500).collect::<String>(), err.chars().take(600).collect::<String>()))
    }
}

/// Runs a library capability as an effector: the gate's input on stdin, in
/// the toolbox, with the broker (no raw secret) and its own data directory.
pub fn run_effector(lib: &Library, tb: &crate::toolbox::ToolboxCfg, name: &str, a: &Active, input: &Value) -> std::result::Result<String, String> {
    if !tb.enabled {
        return Err("the toolbox is not enabled".into());
    }
    let dir = lib.export(name, a).map_err(|e| e.to_string())?;
    let m: Manifest = toml::from_str(&fs::read_to_string(dir.join("capability.toml")).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let data = tb.data_for(&format!("cap-{name}"));
    let _ = fs::create_dir_all(&data);
    crate::toolbox::chown_for_container(tb, &data);
    let run = crate::toolbox::Run {
        mounts: vec![(dir.clone(), "/cap".into(), true), (data, "/data".into(), false), (lib.cfg.library_dir.clone(), "/capabilities".into(), true)],
        workdir: Some("/cap".into()),
        interactive: true,
        with_broker: true,
        env: vec![("THRONG_JOB".into(), input["job"].as_str().unwrap_or("").to_string()), ("THRONG_CAPABILITY".into(), format!("{name}@v{}", a.version))],
        ..Default::default()
    };
    let setup = if m.setup.trim().is_empty() { String::new() } else { format!("({}) >/dev/null 2>&1; ", m.setup) };
    let mut c = Command::new(&tb.engine);
    c.args(tb.args(&run, &format!("{setup}exec {}", m.entrypoint)));
    let (code, out, err) = run_with_timeout(c, Some(input.to_string().as_bytes()), Duration::from_secs(lib.cfg.run_timeout_s))?;
    let last = out.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").to_string();
    if code == 0 {
        Ok(last)
    } else if code == 3 || last.contains("\"needs_owner\"") {
        Err(format!("needs_owner {last}"))
    } else {
        Err(format!("{name} v{} exit {code}: {} {}", a.version, last.chars().take(600).collect::<String>(), err.chars().take(400).collect::<String>()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn licenses_follow_the_commercial_use_rule() {
        let c = CapCfg::default();
        assert!(license_ok("MIT", &c).is_ok());
        assert!(license_ok("Apache-2.0 OR MIT", &c).is_ok());
        assert!(license_ok("GPL-3.0-or-later", &c).is_ok());
        assert!(license_ok("AGPL-3.0-only", &c).is_err());
        assert!(license_ok("SSPL-1.0", &c).is_err());
        assert!(license_ok("", &c).is_err());
        assert!(license_ok("Some-Custom", &c).is_err());
        assert!(license_ok("AGPL-3.0 OR MIT", &c).is_ok());
    }

    #[test]
    fn manifests_need_pins_lockfiles_tests_and_lawful_effectors() {
        let d = tempfile::tempdir().unwrap();
        let c = CapCfg::default();
        let mut m = Manifest {
            name: "csv-to-json".into(),
            purpose: "convert".into(),
            interface: "stdin-json".into(),
            entrypoint: "python3 main.py".into(),
            tests: "python3 -m pytest -q".into(),
            ..Default::default()
        };
        assert!(check_manifest(&m, d.path(), &c).is_ok());
        m.dependencies.push(Dependency { ecosystem: "pypi".into(), name: "x".into(), version: ">=1.0".into(), license: "MIT".into() });
        let e = check_manifest(&m, d.path(), &c).unwrap_err().join(" ");
        assert!(e.contains("exact version") && e.contains("lockfile"));
        m.dependencies[0].version = "1.2.3".into();
        m.lockfiles.push("requirements.lock".into());
        fs::write(d.path().join("requirements.lock"), "x==1.2.3 --hash=sha256:00\n").unwrap();
        assert_eq!(check_manifest(&m, d.path(), &c).unwrap().len(), 1);
        m.provides = vec!["effector:spend:base".into()];
        assert!(check_manifest(&m, d.path(), &c).is_err(), "spending instruments are the owner's");
        m.provides = vec!["effector:create_account:example".into()];
        assert!(check_manifest(&m, d.path(), &c).is_ok());
        m.tests.clear();
        assert!(check_manifest(&m, d.path(), &c).is_err());
    }

    fn ws_with(d: &Path, name: &str, body: &str) -> PathBuf {
        let ws = d.join(format!("ws-{name}"));
        fs::create_dir_all(&ws).unwrap();
        fs::write(
            ws.join("capability.toml"),
            format!("name = \"{name}\"\npurpose = \"p {body}\"\ninterface = \"stdin-json\"\nentrypoint = \"sh run.sh\"\ntests = \"sh t.sh\"\nprovides = [\"effector:create_account:example\"]\n"),
        )
        .unwrap();
        fs::write(ws.join("run.sh"), body).unwrap();
        git(&ws, &["init", "-q"]).unwrap();
        git(&ws, &["add", "-A"]).unwrap();
        git(&ws, &["commit", "-q", "-m", "c"]).unwrap();
        ws
    }

    #[test]
    fn promote_version_use_measure_and_roll_back() {
        let d = tempfile::tempdir().unwrap();
        let cfg = CapCfg { enabled: true, library_dir: d.path().join("lib"), run_dir: d.path().join("run"), rollback_min_uses: 2, ..Default::default() };
        let home = d.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let lib = Library { cfg: &cfg, home: &home };
        let mut pass = |_: &Path, _: &Manifest| Ok::<String, String>("{\"ok\":true}".into());
        let ws1 = ws_with(d.path(), "signup", "echo v1");
        assert_eq!(lib.promote(&ws1, Some("j1"), &mut pass).unwrap(), ("signup".into(), 1));
        let ws2 = ws_with(d.path(), "signup", "echo v2");
        assert_eq!(lib.promote(&ws2, Some("j2"), &mut pass).unwrap().1, 2);
        let mut fail = |_: &Path, _: &Manifest| Err::<String, String>("tests failed".into());
        assert!(lib.promote(&ws2, Some("j3"), &mut fail).is_err());
        assert_eq!(lib.active()["signup"].version, 2);
        assert_eq!(lib.provider("create_account", Some("example")).unwrap().0, "signup");
        assert!(lib.goal_block("create an account on example").contains("signup v2"));
        // exported versions are the committed files of that tag
        let a = lib.active()["signup"].clone();
        assert_eq!(fs::read_to_string(lib.export("signup", &a).unwrap().join("run.sh")).unwrap(), "echo v2");
        for (v, ok) in [(1, true), (1, true), (2, false), (2, false)] {
            lib.record(json!({"event": "use", "cap": "signup", "version": v, "ok": ok, "strategy": "s1"}));
        }
        let notes = lib.evaluate();
        assert!(notes[0].contains("rolled back to v1"), "{notes:?}");
        let a = lib.active()["signup"].clone();
        assert_eq!((a.version, a.rolled_back_from), (1, Some(2)));
        assert_eq!(fs::read_to_string(lib.export("signup", &a).unwrap().join("run.sh")).unwrap(), "echo v1");
        assert!(lib.rollback("signup", Some(9), "x").is_err());
        assert_eq!(lib.report(None).len(), 2);
    }
}
