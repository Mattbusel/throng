//! End-to-end tests that run the compiled `agentguard` binary.

mod common;

use common::*;
use serde_json::Value;
use std::collections::BTreeSet;
use std::process::{Command, Output};

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_agentguard"))
}

fn run(args: &[&str]) -> Output {
    bin().args(args).output().expect("run agentguard")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// Validate the structural requirements of a SARIF 2.1.0 log.
fn validate_sarif(v: &Value) -> usize {
    assert_eq!(v["version"], "2.1.0");
    assert!(v["$schema"].as_str().unwrap().contains("sarif-2.1.0"));
    let runs = v["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1);
    let driver = &runs[0]["tool"]["driver"];
    assert_eq!(driver["name"], "agentguard");
    assert!(driver["version"].is_string());
    assert!(
        driver["informationUri"]
            .as_str()
            .unwrap()
            .starts_with("https://")
    );
    let rules = driver["rules"].as_array().unwrap();
    assert_eq!(rules.len(), agentguard::rules::RULES.len());
    let mut ids = Vec::new();
    for r in rules {
        let id = r["id"].as_str().unwrap();
        ids.push(id.to_string());
        assert!(r["name"].is_string());
        assert!(r["shortDescription"]["text"].is_string());
        assert!(r["fullDescription"]["text"].is_string());
        assert!(r["help"]["text"].is_string());
        assert!(
            r["help"]["markdown"]
                .as_str()
                .unwrap()
                .starts_with(&format!("# {id}"))
        );
        assert!(
            r["helpUri"]
                .as_str()
                .unwrap()
                .ends_with(&format!("docs/rules/{id}.md"))
        );
        assert!(matches!(
            r["defaultConfiguration"]["level"].as_str().unwrap(),
            "error" | "warning" | "note"
        ));
        assert!(!r["properties"]["tags"].as_array().unwrap().is_empty());
    }
    let results = runs[0]["results"].as_array().unwrap();
    for res in results {
        let rid = res["ruleId"].as_str().unwrap();
        let idx = res["ruleIndex"].as_u64().unwrap() as usize;
        assert!(
            ids.contains(&rid.to_string()),
            "ruleId {rid} not in driver.rules"
        );
        assert_eq!(ids[idx], rid);
        assert!(matches!(
            res["level"].as_str().unwrap(),
            "error" | "warning" | "note"
        ));
        assert!(!res["message"]["text"].as_str().unwrap().is_empty());
        let loc = &res["locations"][0]["physicalLocation"];
        let uri = loc["artifactLocation"]["uri"].as_str().unwrap();
        assert!(
            !uri.starts_with('/') && !uri.contains('\\') && !uri.contains(':'),
            "uri {uri}"
        );
        assert!(loc["region"]["startLine"].as_u64().unwrap() >= 1);
        let fp = res["partialFingerprints"].as_object().unwrap();
        assert!(!fp.is_empty());
    }
    results.len()
}

#[test]
fn sarif_output_is_valid_for_vulnerable_fixture() {
    let t = temp_fixture("vulnerable");
    write(
        t.path(),
        ".claude/settings.local.json",
        &format!(
            "{{\"env\": {{\"ANTHROPIC_API_KEY\": \"{}\"}}}}\n",
            fake::anthropic()
        ),
    );
    let o = run(&[
        "scan",
        t.path().to_str().unwrap(),
        "--format",
        "sarif",
        "--no-network",
    ]);
    assert_eq!(
        o.status.code(),
        Some(1),
        "stderr: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    let out = stdout(&o);
    assert!(!out.contains(&fake::anthropic()));
    let v: Value = serde_json::from_str(&out).unwrap();
    let n = validate_sarif(&v);
    assert!(n >= 15, "{n} results");
    let rule_ids: BTreeSet<&str> = v["runs"][0]["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["ruleId"].as_str().unwrap())
        .collect();
    for id in [
        "AG101", "AG102", "AG103", "AG104", "AG105", "AG201", "AG202", "AG401", "AG402", "AG403",
        "AG405",
    ] {
        assert!(rule_ids.contains(id), "{id} missing");
    }
    assert!(String::from_utf8_lossy(&o.stderr).contains("--no-network"));
}

#[test]
fn clean_fixture_exits_zero_with_valid_empty_sarif() {
    let t = temp_fixture("clean");
    let out_file = t.path().join("out.sarif");
    let o = run(&[
        "scan",
        t.path().to_str().unwrap(),
        "--format",
        "sarif",
        "--no-network",
        "--output",
        out_file.to_str().unwrap(),
    ]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&out_file).unwrap()).unwrap();
    assert_eq!(validate_sarif(&v), 0);
}

#[test]
fn clean_fixture_in_place_text() {
    let o = run(&["scan", fixture("clean").to_str().unwrap(), "--no-network"]);
    assert_eq!(o.status.code(), Some(0));
    assert!(stdout(&o).contains("0 findings"));
}

#[test]
fn fail_on_thresholds() {
    let t = tempfile::tempdir().unwrap();
    // Only a warning-level finding (AG105).
    write(
        t.path(),
        ".github/workflows/w.yml",
        "on: issues\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo \"${{ github.event.issue.title }}\"\n",
    );
    let p = t.path().to_str().unwrap();
    assert_eq!(run(&["scan", p, "--no-network"]).status.code(), Some(0));
    assert_eq!(
        run(&["scan", p, "--no-network", "--fail-on", "warning"])
            .status
            .code(),
        Some(1)
    );
    assert_eq!(
        run(&["scan", p, "--no-network", "--fail-on", "note"])
            .status
            .code(),
        Some(1)
    );
    assert_eq!(
        run(&["scan", p, "--no-network", "--fail-on", "none"])
            .status
            .code(),
        Some(0)
    );
}

#[test]
fn json_format() {
    let t = temp_fixture("vulnerable");
    let o = run(&[
        "scan",
        t.path().to_str().unwrap(),
        "--format",
        "json",
        "--no-network",
        "--fail-on",
        "none",
    ]);
    assert_eq!(o.status.code(), Some(0));
    let v: Value = serde_json::from_str(&stdout(&o)).unwrap();
    let findings = v["findings"].as_array().unwrap();
    assert_eq!(
        v["summary"]["total"].as_u64().unwrap() as usize,
        findings.len()
    );
    let f = &findings[0];
    for k in [
        "rule_id",
        "severity",
        "message",
        "path",
        "line",
        "snippet",
        "fingerprint",
    ] {
        assert!(f.get(k).is_some(), "{k}");
    }
    assert!(f.get("secret_hash").is_none());
}

#[test]
fn usage_errors_exit_two() {
    assert_eq!(run(&["scan", "--format", "xml"]).status.code(), Some(2));
    assert_eq!(run(&["bogus"]).status.code(), Some(2));
    assert_eq!(
        run(&["scan", "/definitely/not/a/real/path"]).status.code(),
        Some(2)
    );
    assert_eq!(run(&["explain", "AG999"]).status.code(), Some(2));
}

#[test]
fn rules_and_explain() {
    let o = run(&["rules"]);
    assert_eq!(o.status.code(), Some(0));
    let s = stdout(&o);
    for r in agentguard::rules::RULES {
        assert!(s.contains(r.id));
    }
    let o = run(&["explain", "ag104"]);
    assert_eq!(o.status.code(), Some(0));
    assert!(stdout(&o).starts_with("# AG104"));
}

#[test]
fn every_rule_has_a_doc_and_every_doc_has_a_rule() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/rules");
    let docs: BTreeSet<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".md"))
        .map(|n| n.trim_end_matches(".md").to_string())
        .collect();
    let rules: BTreeSet<String> = agentguard::rules::RULES
        .iter()
        .map(|r| r.id.to_string())
        .collect();
    assert_eq!(docs, rules);
    for r in agentguard::rules::RULES {
        let on_disk = std::fs::read_to_string(dir.join(format!("{}.md", r.id))).unwrap();
        assert_eq!(on_disk, r.doc, "{} embedded doc differs from file", r.id);
    }
}

#[test]
fn readme_lists_every_rule() {
    let readme =
        std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("README.md"))
            .unwrap();
    for r in agentguard::rules::RULES {
        assert!(
            readme.contains(&format!("[{}](docs/rules/{}.md)", r.id, r.id)),
            "{} missing from README",
            r.id
        );
    }
}

#[test]
fn self_scan_is_clean() {
    let root = env!("CARGO_MANIFEST_DIR");
    let o = run(&[
        "scan",
        root,
        "--no-network",
        "--history-depth",
        "0",
        "--fail-on",
        "warning",
    ]);
    assert_eq!(o.status.code(), Some(0), "{}", stdout(&o));
}
