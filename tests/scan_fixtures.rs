//! Library-level integration tests over fixture repositories.

mod common;

use agentguard::finding::{Finding, Severity};
use agentguard::registry::{Ecosystem, MockRegistry, Registry, days_from_civil};
use agentguard::rules::RULES;
use agentguard::scan::{ScanOptions, scan};
use common::*;
use std::collections::BTreeSet;
use std::path::Path;

fn today() -> i64 {
    days_from_civil(2026, 6, 1)
}

fn opts() -> ScanOptions {
    ScanOptions {
        today_days: today(),
        ..ScanOptions::default()
    }
}

fn mock() -> MockRegistry {
    MockRegistry::new()
        .with(
            Ecosystem::Npm,
            "left-pad",
            Some(days_from_civil(2014, 3, 1)),
        )
        .with(
            Ecosystem::Npm,
            "agentguard-test-fresh-pkg",
            Some(today() - 3),
        )
        .with(
            Ecosystem::PyPI,
            "requests",
            Some(days_from_civil(2011, 2, 14)),
        )
        .with(
            Ecosystem::Crates,
            "serde",
            Some(days_from_civil(2014, 12, 5)),
        )
}

fn run(root: &Path, registry: Option<&dyn Registry>) -> Vec<Finding> {
    scan(root, &opts(), registry).unwrap().findings
}

fn rule_set(fs: &[Finding]) -> BTreeSet<&'static str> {
    fs.iter().map(|f| f.rule_id).collect()
}

/// Add runtime-generated secrets and a git history to the vulnerable fixture.
fn arm_vulnerable(root: &Path) {
    // Manifests stay uncommitted so their dependencies count as "added".
    let manifests = ["package.json", "py/requirements.txt", "rs/Cargo.toml"];
    let saved: Vec<String> = manifests
        .iter()
        .map(|m| std::fs::read_to_string(root.join(m)).unwrap())
        .collect();
    for m in manifests {
        std::fs::remove_file(root.join(m)).unwrap();
    }
    git_init(root);
    // A secret that is committed and later removed (AG203 only).
    write(
        root,
        ".env",
        &format!("OPENAI_API_KEY={}\n", fake::openai()),
    );
    commit_all(root, "add env");
    std::fs::remove_file(root.join(".env")).unwrap();
    commit_all(root, "remove env");
    // Local-only settings with a secret, committed (AG202 + AG201).
    write(
        root,
        ".claude/settings.local.json",
        &format!(
            "{{\n  \"env\": {{\n    \"ANTHROPIC_API_KEY\": \"{}\"\n  }}\n}}\n",
            fake::anthropic()
        ),
    );
    // MCP config with inline env secret and hard-coded header (AG404 + AG403).
    write(
        root,
        ".cursor/mcp.json",
        &format!(
            "{{\n  \"mcpServers\": {{\n    \"slack\": {{\n      \"command\": \"slack-mcp\",\n      \"env\": {{ \"SLACK_BOT_TOKEN\": \"{}\" }}\n    }},\n    \"remote\": {{\n      \"url\": \"https://mcp.example.invalid/mcp\",\n      \"headers\": {{ \"Authorization\": \"Bearer {}\" }}\n    }}\n  }}\n}}\n",
            fake::slack(),
            fake::generic()
        ),
    );
    commit_all(root, "agent config");
    for (m, c) in manifests.iter().zip(saved) {
        write(root, m, &c);
    }
}

#[test]
fn vulnerable_fixture_triggers_every_rule() {
    let t = temp_fixture("vulnerable");
    arm_vulnerable(t.path());
    let m = mock();
    let fs = run(t.path(), Some(&m));
    let got = rule_set(&fs);
    let all: BTreeSet<&str> = RULES.iter().map(|r| r.id).collect();
    assert_eq!(
        got,
        all,
        "missing: {:?}",
        all.difference(&got).collect::<Vec<_>>()
    );

    // Spot-check a few specifics.
    let ag101 = fs.iter().find(|f| f.rule_id == "AG101").unwrap();
    assert_eq!(ag101.path, ".github/workflows/agent-review.yml");
    assert_eq!(ag101.line, 12);
    assert!(ag101.message.contains("AI agent"));
    let ag203 = fs.iter().find(|f| f.rule_id == "AG203").unwrap();
    assert_eq!(ag203.path, ".env");
    assert_eq!(ag203.line, 1);
    let ag301: BTreeSet<_> = fs
        .iter()
        .filter(|f| f.rule_id == "AG301")
        .map(|f| f.path.as_str())
        .collect();
    assert_eq!(
        ag301,
        ["package.json", "py/requirements.txt", "rs/Cargo.toml"]
            .into_iter()
            .collect()
    );
    let ag302 = fs.iter().find(|f| f.rule_id == "AG302").unwrap();
    assert!(ag302.message.contains("3 days"));
    assert_eq!(ag302.line, 9);

    // The settings.local.json secret is reported once (AG201), not again by AG203.
    assert_eq!(fs.iter().filter(|f| f.rule_id == "AG203").count(), 1);
    // The Slack token in MCP env is AG404, not duplicated as AG201.
    assert!(
        !fs.iter()
            .any(|f| f.rule_id == "AG201" && f.path == ".cursor/mcp.json")
    );
}

#[test]
fn secrets_never_appear_in_output() {
    let t = temp_fixture("vulnerable");
    arm_vulnerable(t.path());
    let fs = run(t.path(), None);
    let rendered = format!(
        "{}{}{}",
        agentguard::report::text::render(&fs, 0),
        agentguard::report::json::render(&fs, 0),
        agentguard::report::sarif::render(&fs)
    );
    for s in [
        fake::anthropic(),
        fake::openai(),
        fake::slack(),
        fake::generic(),
    ] {
        assert!(!rendered.contains(&s), "secret leaked into output");
        assert!(
            rendered.contains(&format!("{}…", &s[..4])),
            "redacted form missing"
        );
    }
}

#[test]
fn clean_fixture_has_no_findings() {
    let t = temp_fixture("clean");
    let m = mock();
    let fs = run(t.path(), Some(&m));
    assert!(fs.is_empty(), "{fs:#?}");
}

#[test]
fn no_network_skips_registry_and_notes() {
    let t = temp_fixture("vulnerable");
    let o = ScanOptions {
        no_network: true,
        ..opts()
    };
    let r = scan(t.path(), &o, None).unwrap();
    assert!(!r.findings.iter().any(|f| f.rule_id.starts_with("AG3")));
    assert!(r.notes.iter().any(|n| n.contains("--no-network")));
}

#[test]
fn only_added_dependencies_are_checked() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    git_init(root);
    write(
        root,
        "package.json",
        r#"{"dependencies": {"old-missing-a": "1"}}"#,
    );
    commit_all(root, "one");
    write(root, "README.md", "x");
    commit_all(root, "two");
    // Uncommitted addition relative to HEAD~1.
    write(
        root,
        "package.json",
        r#"{"dependencies": {"old-missing-a": "1", "new-missing-b": "1"}}"#,
    );
    let m = MockRegistry::new();
    let fs = run(root, Some(&m));
    let names: Vec<_> = fs.iter().map(|f| f.message.clone()).collect();
    assert_eq!(fs.len(), 1, "{names:?}");
    assert!(fs[0].message.contains("new-missing-b"));
    let calls = m.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
}

#[test]
fn base_ref_uses_merge_base() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    git_init(root);
    write(root, "requirements.txt", "requests\n");
    commit_all(root, "base");
    git(root, &["checkout", "-q", "-b", "feature"]);
    write(root, "requirements.txt", "requests\nfeature-one-missing\n");
    commit_all(root, "f1");
    write(
        root,
        "requirements.txt",
        "requests\nfeature-one-missing\nfeature-two-missing\n",
    );
    commit_all(root, "f2");
    let m = MockRegistry::new().with(Ecosystem::PyPI, "requests", Some(0));
    let o = ScanOptions {
        base: Some("main".into()),
        ..opts()
    };
    let fs = scan(root, &o, Some(&m)).unwrap().findings;
    assert_eq!(fs.iter().filter(|f| f.rule_id == "AG301").count(), 2);
    // Without --base only the last commit's addition counts.
    let fs = run(root, Some(&m));
    assert_eq!(fs.len(), 1);
    assert!(fs[0].message.contains("feature-two-missing"));
    assert_eq!(fs[0].line, 3);
}

#[test]
fn git_history_secret_committed_then_removed() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    git_init(root);
    write(root, "README.md", "hello\n");
    commit_all(root, "init");
    write(
        root,
        ".mcp.json",
        &format!(
            "{{\n  \"mcpServers\": {{\n    \"gh\": {{\n      \"command\": \"gh-mcp\",\n      \"env\": {{ \"GITHUB_TOKEN\": \"{}\" }}\n    }}\n  }}\n}}\n",
            fake::github()
        ),
    );
    commit_all(root, "add mcp config");
    write(root, ".mcp.json", "{\n  \"mcpServers\": {}\n}\n");
    commit_all(root, "remove token");

    let fs = run(root, None);
    assert_eq!(fs.len(), 1, "{fs:#?}");
    let f = &fs[0];
    assert_eq!(f.rule_id, "AG203");
    assert_eq!(f.severity, Severity::Error);
    assert_eq!(f.path, ".mcp.json");
    assert_eq!(f.line, 5);
    assert!(!f.message.contains(&fake::github()));
    assert!(!f.snippet.contains(&fake::github()));

    // Depth 1 only sees the removal commit.
    let o = ScanOptions {
        history_depth: 1,
        ..opts()
    };
    assert!(scan(root, &o, None).unwrap().findings.is_empty());
    // Depth 0 disables the check.
    let o = ScanOptions {
        history_depth: 0,
        ..opts()
    };
    assert!(scan(root, &o, None).unwrap().findings.is_empty());
}

#[test]
fn local_settings_tracked_vs_ignored() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    git_init(root);
    write(root, ".gitignore", ".claude/settings.local.json\n");
    write(root, ".claude/settings.local.json", "{}\n");
    commit_all(root, "init");
    assert!(run(root, None).is_empty());
    // Force-added despite .gitignore: still tracked, still reported.
    git(root, &["add", "-f", ".claude/settings.local.json"]);
    commit_all(root, "oops");
    let fs = run(root, None);
    assert_eq!(rule_set(&fs), ["AG202"].into_iter().collect());
    assert!(fs[0].message.contains("tracked by git"));

    // Not a git repo: presence is reported.
    let t2 = tempfile::tempdir().unwrap();
    write(t2.path(), ".claude/settings.local.json", "{}\n");
    let fs = run(t2.path(), None);
    assert_eq!(rule_set(&fs), ["AG202"].into_iter().collect());
    assert!(fs[0].message.contains("present"));
}

#[test]
fn inline_suppression() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let wf = "on: issues\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      # agentguard:ignore AG105\n      - run: echo \"${{ github.event.issue.title }}\"\n      - run: echo \"${{ github.event.issue.body }}\" # agentguard:ignore\n      - run: echo ok\n      - run: echo \"${{ github.event.comment.body }}\" # agentguard:ignore AG102\n";
    write(root, ".github/workflows/w.yml", wf);
    let fs = run(root, None);
    assert_eq!(fs.len(), 1, "{fs:#?}");
    assert_eq!(fs[0].rule_id, "AG105");
    assert_eq!(fs[0].line, 11);
}

#[test]
fn config_file_suppression() {
    let t = temp_fixture("vulnerable");
    let root = t.path();
    let before = run(root, None);
    assert!(before.iter().any(|f| f.rule_id == "AG105"));
    assert!(before.iter().any(|f| f.path == ".mcp.json"));
    write(
        root,
        ".agentguard.toml",
        "[ignore]\nrules = [\"AG105\"]\npaths = [\".mcp.json\", \".codex/**\"]\n",
    );
    let after = run(root, None);
    assert!(!after.iter().any(|f| f.rule_id == "AG105"));
    assert!(
        !after
            .iter()
            .any(|f| f.path == ".mcp.json" || f.path.starts_with(".codex/"))
    );
    assert!(after.iter().any(|f| f.rule_id == "AG101"));
}

#[test]
fn fingerprints_are_stable_across_line_shifts() {
    let t = temp_fixture("vulnerable");
    let root = t.path();
    let a = run(root, None);
    let wf = root.join(".github/workflows/agent-review.yml");
    let text = std::fs::read_to_string(&wf).unwrap();
    std::fs::write(&wf, format!("# extra\n# lines\n{text}")).unwrap();
    let b = run(root, None);
    let fa: BTreeSet<_> = a.iter().map(|f| f.fingerprint.clone()).collect();
    let fb: BTreeSet<_> = b.iter().map(|f| f.fingerprint.clone()).collect();
    assert_eq!(fa, fb);
    assert!(a.iter().zip(&b).any(|(x, y)| x.line != y.line));
}
