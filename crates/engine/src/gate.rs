//! The verification gate: a change is verified only if every profile listed
//! in `gate` passes. Project check profiles (test, clippy, ...) run through
//! the engine; the profiles here are security checks: the built-in `secrets`
//! scan and optional external tools (`semgrep`, `gitleaks`, `cargo-deny`,
//! `npm-audit`) that report "not installed" when missing and only fail the
//! gate when the profile is listed in it.

use crate::tree::WorkspaceState;
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const DEFAULT_GATE: &[&str] = &["test", "secrets"];
/// Gate profiles the engine runs itself (everything else is a project check profile).
pub const SECURITY_PROFILES: &[&str] = &["secrets", "semgrep", "gitleaks", "cargo-deny", "npm-audit"];

pub fn is_security(name: &str) -> bool {
    SECURITY_PROFILES.contains(&name)
}

/// Parse `a,b c` into profile names.
pub fn parse_list(s: &str) -> Vec<String> {
    s.split(|c: char| c == ',' || c.is_whitespace()).map(|x| x.trim()).filter(|x| !x.is_empty()).map(String::from).collect()
}

pub fn default_gate() -> Vec<String> {
    DEFAULT_GATE.iter().map(|s| s.to_string()).collect()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct GateResult {
    pub profile: String,
    pub ok: bool,
    /// False: the external tool is missing (ok is then true; the caller
    /// fails it when the profile is listed in the gate).
    pub installed: bool,
    pub summary: String,
}

impl GateResult {
    pub fn line(&self) -> String {
        format!(
            "{} {}",
            self.profile,
            if !self.installed {
                "not installed"
            } else if self.ok {
                "pass"
            } else {
                "FAIL"
            }
        )
    }
}

fn tool_binary(profile: &str) -> &'static str {
    match profile {
        "semgrep" => "semgrep",
        "gitleaks" => "gitleaks",
        "cargo-deny" => "cargo-deny",
        "npm-audit" => "npm",
        _ => "",
    }
}

/// Is `tool` on PATH? `THRONG_TOOLS_HIDDEN=semgrep,gitleaks` pretends it is not (tests).
pub fn installed(profile: &str) -> bool {
    let bin = tool_binary(profile);
    if bin.is_empty() {
        return true;
    }
    if let Ok(h) = std::env::var("THRONG_TOOLS_HIDDEN") {
        if parse_list(&h).iter().any(|x| x == profile || x == bin) {
            return false;
        }
    }
    let Some(path) = std::env::var_os("PATH") else { return false };
    let exts: Vec<String> = if cfg!(windows) { vec![".exe".into(), ".cmd".into(), ".bat".into(), "".into()] } else { vec!["".into()] };
    std::env::split_paths(&path).any(|d| exts.iter().any(|e| d.join(format!("{bin}{e}")).is_file()))
}

fn write_files(root: &Path, state: &WorkspaceState, only: Option<&[String]>) -> std::io::Result<()> {
    let names: Vec<String> = match only {
        Some(o) => o.to_vec(),
        None => state.files().into_iter().map(|(n, _)| n).collect(),
    };
    for n in names {
        if let Ok(b) = state.read(&n) {
            let p = root.join(&n);
            if let Some(d) = p.parent() {
                std::fs::create_dir_all(d)?;
            }
            std::fs::write(p, b)?;
        }
    }
    Ok(())
}

fn run_tool(profile: &str, dir: &Path, changed: &[String]) -> (bool, String) {
    let mut cmd;
    match profile {
        "semgrep" => {
            cmd = std::process::Command::new("semgrep");
            cmd.args(["--config", "auto", "--error"]).args(changed);
        }
        "gitleaks" => {
            cmd = std::process::Command::new("gitleaks");
            cmd.args(["detect", "--no-git", "--source", "."]);
        }
        "cargo-deny" => {
            cmd = std::process::Command::new("cargo");
            cmd.args(["deny", "check"]);
        }
        _ => {
            cmd = std::process::Command::new("npm");
            cmd.args(["audit", "--audit-level=high"]);
        }
    }
    cmd.current_dir(dir);
    match cmd.output() {
        Ok(o) => {
            let mut text = String::from_utf8_lossy(&o.stdout).to_string();
            text.push_str(&String::from_utf8_lossy(&o.stderr));
            let lines: Vec<&str> = text.lines().collect();
            let tail = lines[lines.len().saturating_sub(15)..].join("\n");
            (o.status.success(), tail)
        }
        Err(e) => (false, format!("could not run {profile}: {e}")),
    }
}

/// Run one security profile on `state` (changes judged against `base`).
pub async fn run_security(profile: &str, base: &WorkspaceState, state: &WorkspaceState) -> GateResult {
    let mk = |ok: bool, installed: bool, summary: String| GateResult { profile: profile.to_string(), ok, installed, summary };
    if profile == "secrets" {
        let f = crate::keyscan::scan_added(base, state);
        return if f.is_empty() {
            mk(true, true, "no secrets in added lines".into())
        } else {
            mk(false, true, format!("{} secret(s) added: {}", f.len(), f.iter().take(10).map(|x| x.to_string()).collect::<Vec<_>>().join("; ")))
        };
    }
    if !is_security(profile) {
        return mk(false, true, format!("unknown gate profile '{profile}'"));
    }
    if !installed(profile) {
        return mk(true, false, format!("{} not installed", tool_binary(profile)));
    }
    let changed: Vec<String> = state.changed().into_iter().filter(|n| state.exists(n)).collect();
    if profile == "semgrep" && changed.is_empty() {
        return mk(true, true, "no changed files".into());
    }
    let st = state.clone();
    let p = profile.to_string();
    let r = tokio::task::spawn_blocking(move || -> std::io::Result<(bool, String)> {
        let dir = tempfile::tempdir()?;
        let only: Option<Vec<String>> = if p == "semgrep" { Some(changed.clone()) } else { None };
        write_files(dir.path(), &st, only.as_deref())?;
        if p == "npm-audit" && !dir.path().join("package.json").exists() {
            return Ok((true, "no package.json".into()));
        }
        if p == "cargo-deny" && !dir.path().join("Cargo.toml").exists() {
            return Ok((true, "no Cargo.toml".into()));
        }
        Ok(run_tool(&p, dir.path(), &changed))
    })
    .await;
    match r {
        Ok(Ok((ok, text))) => mk(ok, true, if ok { "clean".into() } else { text }),
        Ok(Err(e)) => mk(false, true, format!("{profile}: {e}")),
        Err(e) => mk(false, true, format!("{profile}: {e}")),
    }
}

/// Does this result pass the gate given the profile is listed in it?
pub fn passes(r: &GateResult) -> bool {
    r.ok && r.installed
}
