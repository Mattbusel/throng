//! The built-in `secrets` gate profile scans only the lines a change adds.

use std::path::Path;
use throng_engine::gate;
use throng_engine::secrets::scan_added;
use throng_engine::tree::{BaseTree, HashMemo, WorkspaceState};

fn base_with(files: &[(&str, &str)]) -> (tempfile::TempDir, WorkspaceState) {
    let d = tempfile::tempdir().unwrap();
    for (p, c) in files {
        let f = d.path().join(p);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, c).unwrap();
    }
    let t = BaseTree::index(Path::new(d.path()), &HashMemo::default()).unwrap();
    (d, WorkspaceState::new(t))
}

const KEY: &str = "sk-proj-Ab3dE5gH7jK9mN1pQ3sT5vX7zB";

#[test]
fn added_hardcoded_key_fails_with_file_and_line() {
    let (_d, base) = base_with(&[("src/lib.rs", "pub fn a() {}\n")]);
    let st = base.with_file("src/lib.rs", format!("pub fn a() {{}}\nconst K: &str = \"{KEY}\";\n").into_bytes());
    let f = scan_added(&base, &st);
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!((f[0].file.as_str(), f[0].line), ("src/lib.rs", 2));
    assert!(f[0].kind.contains("openai-key"), "{}", f[0].kind);
    let r = tokio::runtime::Runtime::new().unwrap().block_on(gate::run_security("secrets", &base, &st));
    assert!(!r.ok && r.summary.contains("src/lib.rs:2"), "{r:?}");
}

#[test]
fn key_already_present_at_base_does_not_fail() {
    let src = format!("const K: &str = \"{KEY}\";\n");
    let (_d, base) = base_with(&[("src/lib.rs", &src)]);
    let st = base.with_file("src/lib.rs", format!("{src}pub fn b() {{}}\n").into_bytes());
    assert!(scan_added(&base, &st).is_empty());
}

#[test]
fn entropy_rule_flags_random_literal_assigned_to_secret_name() {
    let (_d, base) = base_with(&[("a.py", "x = 1\n")]);
    let st = base.with_file("a.py", b"x = 1\napi_token = \"q8Zr2LkP0vXw9TnB4mYc7HdS\"\n".to_vec());
    let f = scan_added(&base, &st);
    assert_eq!(f.len(), 1, "{f:?}");
    assert!(f[0].kind.contains("high-entropy") && f[0].line == 2, "{f:?}");
}

#[test]
fn normal_code_and_marked_fixtures_are_clean() {
    let (_d, base) = base_with(&[("a.rs", "fn a() {}\n")]);
    let code = "fn token_count() -> usize { 3 }\nlet password = \"hunter2\";\nlet key = \"OPENAI_API_KEY\";\nlet secret_name = \"database_connection_string\";\nlet url = \"https://example.com/a/very/long/path/segment\";\nconst T: &str = \"sk-proj-Ab3dE5gH7jK9mN1pQ3sT5vX7zB\"; // throng: allow-secret\nlet api_key = \"q8Zr2LkP0vXw9TnB4mYc7HdS\"; // throng: allow-secret\n";
    let st = base.with_file("a.rs", format!("fn a() {{}}\n{code}").into_bytes());
    let f = scan_added(&base, &st);
    assert!(f.is_empty(), "{f:?}");
}
