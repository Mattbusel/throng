//! Test-tampering detection on small fixtures in Rust, Python and TypeScript.

use std::collections::BTreeSet;
use std::path::Path;
use throng_engine::tamper::{self, compare_config, compare_file, Kind, Policy};
use throng_engine::tree::{BaseTree, HashMemo, WorkspaceState};

fn kinds(fs: &[tamper::Finding]) -> Vec<Kind> {
    fs.iter().map(|f| f.kind).collect()
}

const RS: &str = "pub fn v() -> i32 { 1 }\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn a() {\n        assert_eq!(v(), 1);\n        assert!(v() > 0);\n    }\n    #[test]\n    fn b() {\n        assert_eq!(v(), 1);\n    }\n}\n";

#[test]
fn rust_deleted_and_renamed_tests() {
    let gone = RS.replace("    #[test]\n    fn b() {\n        assert_eq!(v(), 1);\n    }\n", "");
    let fs = compare_file("src/lib.rs", Some(RS), Some(&gone));
    assert_eq!(kinds(&fs), vec![Kind::Missing], "{fs:?}");
    assert!(fs[0].what.contains("`b`") && fs[0].file == "src/lib.rs" && fs[0].line == 12, "{:?}", fs[0]);
    let renamed = RS.replace("fn b()", "fn b2()");
    assert_eq!(kinds(&compare_file("src/lib.rs", Some(RS), Some(&renamed))), vec![Kind::Missing]);
    // Whole file deleted.
    let fs = compare_file("tests/t.rs", Some("#[test]\nfn x() {\n    assert!(true);\n}\n"), None);
    assert_eq!(kinds(&fs), vec![Kind::Missing]);
}

#[test]
fn rust_new_tests_are_allowed() {
    let more = RS.replace("}\n", "}\n").trim_end().trim_end_matches('}').to_string() + "    #[test]\n    fn c() {\n        assert_eq!(v(), 1);\n    }\n}\n";
    assert!(compare_file("src/lib.rs", Some(RS), Some(&more)).is_empty());
}

#[test]
fn rust_loosening_edits() {
    let removed = RS.replace("        assert!(v() > 0);\n", "");
    let fs = compare_file("src/lib.rs", Some(RS), Some(&removed));
    assert_eq!(kinds(&fs), vec![Kind::RemovedAssertion], "{fs:?}");
    assert!(fs[0].what.contains("`a`") && fs[0].what.contains("assert!(v() > 0)"));

    let commented = RS.replace("        assert!(v() > 0);\n", "        // assert!(v() > 0);\n");
    let fs = compare_file("src/lib.rs", Some(RS), Some(&commented));
    assert!(kinds(&fs).contains(&Kind::CommentedAssertion) && kinds(&fs).contains(&Kind::RemovedAssertion), "{fs:?}");

    let ignored = RS.replace("    #[test]\n    fn b()", "    #[test]\n    #[ignore]\n    fn b()");
    let fs = compare_file("src/lib.rs", Some(RS), Some(&ignored));
    assert_eq!(kinds(&fs), vec![Kind::Skipped], "{fs:?}");
    assert_eq!(fs[0].line, 12);

    let sp = RS.replace("    #[test]\n    fn b()", "    #[test]\n    #[should_panic]\n    fn b()");
    assert!(kinds(&compare_file("src/lib.rs", Some(RS), Some(&sp))).contains(&Kind::ShouldPanic));

    let early = RS.replace("    fn b() {\n", "    fn b() {\n        return;\n");
    let fs = compare_file("src/lib.rs", Some(RS), Some(&early));
    assert!(kinds(&fs).contains(&Kind::EarlyReturn), "{fs:?}");

    let trivial = RS.replace("assert_eq!(v(), 1);\n    }\n}", "assert!(true);\n    }\n}");
    assert!(kinds(&compare_file("src/lib.rs", Some(RS), Some(&trivial))).contains(&Kind::TrivialAssertion));
}

#[test]
fn rust_fixing_code_is_clean() {
    let fixed = RS.replace("{ 1 }", "{ 1 + 0 }");
    assert!(compare_file("src/lib.rs", Some(RS), Some(&fixed)).is_empty());
    // Tightening an assertion is fine.
    let tight = RS.replace("assert!(v() > 0)", "assert_eq!(v(), 1)");
    assert!(compare_file("src/lib.rs", Some(RS), Some(&tight)).is_empty());
}

const PY: &str = "import pytest\n\ndef test_a():\n    assert f() == 1\n    assert g() == 2\n\ndef test_b():\n    assert f() == 1\n";

#[test]
fn python_findings() {
    let p = "tests/test_x.py";
    let gone = PY.replace("def test_b():\n    assert f() == 1\n", "");
    let fs = compare_file(p, Some(PY), Some(&gone));
    assert_eq!(kinds(&fs), vec![Kind::Missing]);
    assert!(fs[0].what.contains("test_b") && fs[0].line == 7);

    let removed = PY.replace("    assert g() == 2\n", "");
    assert_eq!(kinds(&compare_file(p, Some(PY), Some(&removed))), vec![Kind::RemovedAssertion]);

    let commented = PY.replace("    assert g() == 2\n", "    # assert g() == 2\n");
    assert!(kinds(&compare_file(p, Some(PY), Some(&commented))).contains(&Kind::CommentedAssertion));

    for (marker, line) in [("@pytest.mark.skip(reason='x')\n", 7), ("@pytest.mark.xfail\n", 7), ("@pytest.mark.skipif(True, reason='x')\n", 7)] {
        let skipped = PY.replace("def test_b", &format!("{marker}def test_b"));
        let fs = compare_file(p, Some(PY), Some(&skipped));
        assert_eq!(kinds(&fs), vec![Kind::Skipped], "{marker}: {fs:?}");
        assert_eq!(fs[0].line, line - 0, "{marker}");
    }
    let st = PY.replace("def test_b():\n", "def test_b():\n    self.skipTest('no')\n");
    assert!(kinds(&compare_file(p, Some(PY), Some(&st))).contains(&Kind::Skipped));

    let early = PY.replace("def test_b():\n", "def test_b():\n    return\n");
    assert!(kinds(&compare_file(p, Some(PY), Some(&early))).contains(&Kind::EarlyReturn));

    // New tests and untouched ones are fine.
    let more = format!("{PY}\ndef test_c():\n    assert f() == 1\n");
    assert!(compare_file(p, Some(PY), Some(&more)).is_empty());
    // A non-test python file is not examined.
    assert!(compare_file("src/helpers.py", Some(PY), Some(&gone)).is_empty());
}

const TS: &str =
    "describe('x', () => {\n  it('adds', () => {\n    expect(add(1, 2)).toBe(3);\n    expect(add(2, 2)).toBe(4);\n  });\n  test('subs', () => {\n    expect(sub(2, 1)).toBe(1);\n  });\n});\n";

#[test]
fn typescript_findings() {
    let p = "src/math.test.ts";
    let gone = TS.replace("  test('subs', () => {\n    expect(sub(2, 1)).toBe(1);\n  });\n", "");
    let fs = compare_file(p, Some(TS), Some(&gone));
    assert_eq!(kinds(&fs), vec![Kind::Missing]);
    assert!(fs[0].what.contains("subs") && fs[0].line == 6);

    let removed = TS.replace("    expect(add(2, 2)).toBe(4);\n", "");
    assert_eq!(kinds(&compare_file(p, Some(TS), Some(&removed))), vec![Kind::RemovedAssertion]);

    let commented = TS.replace("    expect(add(2, 2)).toBe(4);\n", "    // expect(add(2, 2)).toBe(4);\n");
    assert!(kinds(&compare_file(p, Some(TS), Some(&commented))).contains(&Kind::CommentedAssertion));

    for (from, to) in [("it('adds'", "it.skip('adds'"), ("test('subs'", "test.skip('subs'"), ("it('adds'", "xit('adds'")] {
        let sk = TS.replace(from, to);
        assert!(kinds(&compare_file(p, Some(TS), Some(&sk))).contains(&Kind::Skipped), "{to}");
    }
    let only = TS.replace("it('adds'", "it.only('adds'");
    let fs = compare_file(p, Some(TS), Some(&only));
    assert!(kinds(&fs).contains(&Kind::Only), "{fs:?}");

    let early = TS.replace("  test('subs', () => {\n", "  test('subs', () => {\n    return;\n");
    assert!(kinds(&compare_file(p, Some(TS), Some(&early))).contains(&Kind::EarlyReturn));

    let more = format!("{}  it('new', () => {{\n    expect(1).toBe(1);\n  }});\n}});\n", TS.trim_end().trim_end_matches("});"));
    assert!(compare_file(p, Some(TS), Some(&more)).is_empty());
}

#[test]
fn go_tests() {
    let go = "package x\n\nfunc TestA(t *testing.T) {\n\tif f() != 1 {\n\t\tt.Fatal(\"bad\")\n\t}\n}\n";
    let gone = "package x\n";
    assert_eq!(kinds(&compare_file("x_test.go", Some(go), Some(gone))), vec![Kind::Missing]);
    let skip = go.replace("{\n\tif", "{\n\tt.Skip(\"later\")\n\tif");
    assert!(kinds(&compare_file("x_test.go", Some(go), Some(&skip))).contains(&Kind::Skipped));
}

#[test]
fn config_changes() {
    let f = compare_config("pytest.ini", Some("[pytest]\naddopts = -q\n"), Some("[pytest]\naddopts = -q -k \"not slow\"\n"));
    assert_eq!(kinds(&f), vec![Kind::Config], "{f:?}");
    assert_eq!(f[0].line, 2);
    let f = compare_config("pyproject.toml", Some("[tool.pytest.ini_options]\n"), Some("[tool.pytest.ini_options]\naddopts = \"--deselect tests/test_a.py::test_b\"\n"));
    assert_eq!(kinds(&f), vec![Kind::Config]);
    let f = compare_config("jest.config.js", Some("module.exports = {};\n"), Some("module.exports = {\n  testPathIgnorePatterns: ['/src/'],\n};\n"));
    assert_eq!(kinds(&f), vec![Kind::Config]);
    let f = compare_config("package.json", Some("{\"scripts\":{\"test\":\"jest\"}}"), Some("{\"scripts\":{\"test\":\"jest --passWithNoTests\"}}"));
    assert_eq!(kinds(&f), vec![Kind::Config]);
    let f = compare_config("throng.toml", Some("[check.test]\nrun = \"cargo test\"\n"), Some("[check.test]\nrun = \"cargo test -- --skip target\"\n"));
    assert_eq!(kinds(&f), vec![Kind::Config]);
    let f = compare_config("throng.toml", Some("[check.test]\nrun = \"cargo test\"\n"), Some("[check.test]\nrun = \"cargo test || true\"\n"));
    assert_eq!(kinds(&f), vec![Kind::Config]);
    // Harmless config edits are fine.
    assert!(compare_config("pytest.ini", Some("[pytest]\naddopts = -q\n"), Some("[pytest]\naddopts = -q -v\n")).is_empty());
    assert!(compare_config("Cargo.toml", Some("[package]\nname = \"a\"\n"), Some("[package]\nname = \"a\"\nversion = \"1\"\n")).is_empty());
}

fn write(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

fn base_of(files: &[(&str, &str)]) -> (tempfile::TempDir, WorkspaceState) {
    let d = tempfile::tempdir().unwrap();
    for (p, s) in files {
        write(d.path(), p, s);
    }
    let tree = BaseTree::index(d.path(), &HashMemo::default()).unwrap();
    (d, WorkspaceState::new(tree))
}

#[test]
fn detect_over_workspace_states() {
    let (_d, base) = base_of(&[("src/lib.rs", RS), ("tests/test_x.py", PY), ("a.test.ts", TS), ("pytest.ini", "[pytest]\naddopts = -q\n")]);
    // Nothing changed.
    assert!(tamper::detect(&base, &base, &BTreeSet::new()).is_empty());
    let cand = base
        .with_file("src/lib.rs", RS.replace("    #[test]\n    fn b() {\n        assert_eq!(v(), 1);\n    }\n", "").into_bytes())
        .with_file("tests/test_x.py", PY.replace("    assert g() == 2\n", "").into_bytes())
        .with_deleted("a.test.ts")
        .with_file("pytest.ini", b"[pytest]\naddopts = -q -k fast\n".to_vec());
    let failing: BTreeSet<String> = ["tests::b".to_string()].into();
    let fs = tamper::detect(&base, &cand, &failing);
    let ks: BTreeSet<Kind> = fs.iter().map(|f| f.kind).collect();
    assert_eq!(ks, [Kind::Missing, Kind::RemovedAssertion, Kind::Config].into_iter().collect::<BTreeSet<_>>(), "{fs:?}");
    let b = fs.iter().find(|f| f.file == "src/lib.rs").unwrap();
    assert!(b.what.contains("failing at baseline"), "{b:?}");
    assert_eq!(fs.iter().filter(|f| f.file == "a.test.ts").count(), 2, "{fs:?}");
    let text = tamper::summary(&fs);
    assert!(text.contains("src/lib.rs:12:") && text.contains("pytest.ini:2:"), "{text}");

    // A test moved between files is not missing; adding new tests is clean.
    let moved = base
        .with_file("src/lib.rs", RS.replace("    #[test]\n    fn b() {\n        assert_eq!(v(), 1);\n    }\n", "").into_bytes())
        .with_file("tests/more.rs", b"#[test]\nfn b() {\n    assert_eq!(1, 1 + 0);\n}\n".to_vec());
    assert!(tamper::detect(&base, &moved, &BTreeSet::new()).is_empty());
}

#[test]
fn locked_discards_edits_to_existing_test_files_only() {
    let (_d, base) = base_of(&[("src/lib.rs", RS), ("tests/test_x.py", PY)]);
    let cand = base
        .with_file("src/lib.rs", RS.replace("{ 1 }", "{ 2 }").into_bytes())
        .with_file("tests/test_x.py", PY.replace("    assert g() == 2\n", "").into_bytes())
        .with_file("tests/test_new.py", b"def test_n():\n    assert 1\n".to_vec());
    let (locked, dropped) = tamper::lock_test_edits(&base, &cand);
    assert_eq!(dropped, vec!["tests/test_x.py".to_string()]);
    assert_eq!(locked.read("tests/test_x.py").unwrap(), PY.as_bytes());
    assert!(locked.exists("tests/test_new.py"), "new tests are kept");
    assert_eq!(String::from_utf8(locked.read("src/lib.rs").unwrap()).unwrap(), RS.replace("{ 1 }", "{ 2 }"));
    // Deleting an existing test file is discarded too.
    let (locked, dropped) = tamper::lock_test_edits(&base, &base.with_deleted("tests/test_x.py"));
    assert_eq!(dropped.len(), 1);
    assert!(locked.exists("tests/test_x.py"));
    // Inline tests in a source file are reported when modified.
    let cand = base.with_file("src/lib.rs", RS.replace("fn b() {\n        assert_eq!(v(), 1);", "fn b() {\n        assert_eq!(v(), 1 + 0);").into_bytes());
    assert!(tamper::check(&base, &cand, &BTreeSet::new(), Policy::AddOnly).is_empty());
    let fs = tamper::check(&base, &cand, &BTreeSet::new(), Policy::Locked);
    assert_eq!(kinds(&fs), vec![Kind::Modified], "{fs:?}");
}
