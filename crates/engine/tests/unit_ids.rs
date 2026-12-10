//! Unit ids must be unique per package and target in a workspace.

use std::path::Path;
use throng_engine::rust::{is_multi_package, make_unit_id, package_name, parse_artifacts, unit_id_for, RustModel, UnitKind};
use throng_engine::tree::{BaseTree, HashMemo, WorkspaceState};

fn art(pkg: &str, kind: &str, name: &str) -> String {
    format!(
        r#"{{"reason":"compiler-artifact","package_id":"{pkg}","target":{{"kind":["{kind}"],"name":"{name}","src_path":"/nonexistent/src/x.rs"}},"profile":{{"test":true}},"filenames":["/t/{name}.exe"],"executable":"/t/{name}.exe"}}"#
    )
}

const HARNESS: &str = "path+file:///C:/x/crates/harness#throng-harness@0.1.0";
const ENGINE: &str = "path+file:///C:/x/crates/engine#throng-engine@0.1.0";

#[test]
fn parses_all_package_id_formats() {
    assert_eq!(package_name(HARNESS), "throng-harness");
    assert_eq!(package_name("path+file:///C:/x/foo#0.1.0"), "foo");
    assert_eq!(package_name("tiny 0.1.0 (path+file:///C:/x/tiny)"), "tiny");
}

fn ids(lines: &[String]) -> Vec<String> {
    let arts = parse_artifacts(lines);
    let multi = is_multi_package(&arts);
    arts.iter().filter_map(|a| unit_id_for(a, multi)).map(|x| x.0).collect()
}

#[test]
fn workspace_libs_are_distinct() {
    let lines = vec![art(ENGINE, "lib", "throng_engine"), art(HARNESS, "lib", "throng_harness")];
    assert_eq!(ids(&lines), vec!["lib:throng-engine", "lib:throng-harness"]);
    let arts = parse_artifacts(&lines);
    let dir = tempfile::tempdir().unwrap();
    let base = BaseTree::index(dir.path(), &HashMemo::default()).unwrap();
    let state = WorkspaceState::new(base);
    let m = RustModel::from_build(&arts, Path::new("/nonexistent"), &state);
    assert_eq!(m.units.iter().filter(|u| u.kind == UnitKind::Lib).count(), 2);
}

#[test]
fn single_package_ids_unchanged() {
    let p = "path+file:///C:/x/foo#0.1.0";
    let lines = vec![art(p, "lib", "foo"), art(p, "bin", "foo"), art(p, "test", "it")];
    assert_eq!(ids(&lines), vec!["lib", "bin:foo", "test:it"]);
}

#[test]
fn colliding_targets_are_distinct() {
    let lines = vec![
        art(ENGINE, "test", "it"),
        art(HARNESS, "test", "it"),
        art(ENGINE, "bin", "cli"),
        art(HARNESS, "bin", "cli"),
    ];
    let v = ids(&lines);
    assert_eq!(v, vec!["test:throng-engine:it", "test:throng-harness:it", "bin:throng-engine:cli", "bin:throng-harness:cli"]);
    assert_eq!(make_unit_id(&UnitKind::Doc, "p", "t", true), "doc");
}
