//! Evolve's edit application: model replies that are right in substance but
//! off in form (line endings, trailing spaces, indentation, divider variants,
//! a bare fenced program) still apply; wrong or ambiguous edits still fail.

use throng_harness::evolve::archive::Files;
use throng_harness::evolve::{apply_reply, replace_unique};

fn one(t: &str) -> Files {
    [("p.py".to_string(), t.to_string())].into()
}

#[test]
fn crlf_file_matches_lf_search_and_keeps_crlf() {
    let r = apply_reply(&one("a = 1\r\nb = 2\r\n"), "<<<<<<< SEARCH\na = 1\nb = 2\n=======\na = 3\nb = 4\n>>>>>>> REPLACE").unwrap();
    assert_eq!(r["p.py"], "a = 3\r\nb = 4\r\n");
}

#[test]
fn trailing_spaces_do_not_block_a_match() {
    // The model's SEARCH text has trailing spaces the file does not.
    let r = replace_unique("def f():\n    return 1\n", "def f():  \n    return 1   ", "def f():\n    return 2").unwrap();
    assert_eq!(r, "def f():\n    return 2\n");
}

#[test]
fn indentation_drift_is_matched_and_replacement_reindented() {
    let file = "class A:\n    def f(self):\n        x = 1\n        return x\n";
    let r = replace_unique(file, "def f(self):\n    x = 1\n    return x", "def f(self):\n    x = 2\n    return x * 2").unwrap();
    assert_eq!(r, "class A:\n    def f(self):\n        x = 2\n        return x * 2\n");
}

#[test]
fn divider_variants_are_accepted() {
    let r = apply_reply(&one("x = 1\n"), "<<<<<<< SEARCH\nx = 1\n=========\nx = 7\n>>>>>>> REPLACE").unwrap();
    assert_eq!(r["p.py"], "x = 7\n");
}

#[test]
fn bare_fenced_program_replaces_a_short_single_file() {
    let old = "import json\n\ndef main():\n    print(json.dumps([1]))\n\nmain()\n";
    let reply = "Here is the improved program:\n```python\nimport json\n\ndef main():\n    print(json.dumps([1, 2]))\n\nmain()\n```\nThis is better.";
    let r = apply_reply(&one(old), reply).unwrap();
    assert_eq!(r["p.py"], "import json\n\ndef main():\n    print(json.dumps([1, 2]))\n\nmain()\n");
}

#[test]
fn a_small_snippet_is_not_taken_as_the_whole_file() {
    let old = "a\nb\nc\nd\ne\nf\ng\nh\n";
    assert!(apply_reply(&one(old), "Try this:\n```\nx = 1\n```").is_err());
}

#[test]
fn ambiguous_and_missing_still_fail() {
    assert!(replace_unique("x = 1\nx = 1\n", "x = 1", "y").unwrap_err().contains("unique"));
    assert!(replace_unique("  x = 1\n    x = 1\n", "x = 1", "y").unwrap_err().contains("unique"));
    assert!(replace_unique("x = 1\n", "z = 9", "y").unwrap_err().contains("not found"));
}

#[test]
fn local_context_window_fits_the_prompt() {
    use throng_harness::evolve::context_for;
    use throng_harness::llm::Message;
    assert_eq!(context_for(&[Message::user("hi")], 1024), 8192);
    let big = "x".repeat(60_000); // ~20k tokens
    let n = context_for(&[Message::system("s"), Message::user(big)], 4096);
    assert!(n >= 20_000 + 4096 && n % 2048 == 0 && n <= 65536, "{n}");
    assert_eq!(context_for(&[Message::user("y".repeat(1_000_000))], 4096), 65536);
}
