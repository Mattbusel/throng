//! `throng check` snapshots the repository before checking it; installed
//! node_modules are not copied but must be reachable from the snapshot, or a
//! test runner that lives in node_modules (vitest) fails in every slot.

#[test]
fn a_snapshot_links_the_repositorys_node_modules() {
    let repo = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::write(repo.path().join("package.json"), "{}").unwrap();
    std::fs::create_dir_all(repo.path().join("node_modules/vitest")).unwrap();
    std::fs::write(repo.path().join("node_modules/vitest/index.js"), "x").unwrap();
    let dest = throng_harness::repo::snapshot(repo.path(), data.path()).unwrap();
    assert_eq!(std::fs::read_to_string(dest.join("node_modules/vitest/index.js")).unwrap(), "x");
    // Snapshotting again keeps working with the link in place.
    let again = throng_harness::repo::snapshot(repo.path(), data.path()).unwrap();
    assert_eq!(std::fs::read_to_string(again.join("node_modules/vitest/index.js")).unwrap(), "x");
}
