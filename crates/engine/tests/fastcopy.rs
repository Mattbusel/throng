use std::fs;
use throng_engine::fastcopy::{clone_file, clone_tree, CloneKind};
use throng_engine::tree::{BaseTree, HashMemo, WorkspaceState};

fn setup() -> (tempfile::TempDir, WorkspaceState) {
    let d = tempfile::tempdir().unwrap();
    fs::create_dir_all(d.path().join("sub")).unwrap();
    fs::write(d.path().join("a.txt"), b"alpha").unwrap();
    fs::write(d.path().join("b.txt"), b"bravo").unwrap();
    fs::write(d.path().join("sub/c.txt"), b"charlie").unwrap();
    let base = BaseTree::index(d.path(), &HashMemo::default()).unwrap();
    (d, WorkspaceState::new(base))
}

fn names(st: &WorkspaceState) -> Vec<String> {
    st.files().into_iter().map(|f| f.0).collect()
}

#[test]
fn identical_overlay_wins_and_deletes() {
    let (_d, st) = setup();
    let st = st.with_file("b.txt", b"BRAVO2".to_vec()).with_file("new.txt", b"n".to_vec()).with_deleted("sub/c.txt");
    let out = tempfile::tempdir().unwrap();
    let stats = clone_tree(&st.base.root, out.path(), &st, &names(&st)).unwrap();
    assert_eq!(fs::read(out.path().join("a.txt")).unwrap(), b"alpha");
    assert_eq!(fs::read(out.path().join("b.txt")).unwrap(), b"BRAVO2");
    assert_eq!(fs::read(out.path().join("new.txt")).unwrap(), b"n");
    assert!(!out.path().join("sub/c.txt").exists());
    assert_eq!(stats.written, 2);
    assert_eq!(stats.cloned + stats.copied, 1);
}

#[test]
fn byte_identical_tree() {
    let (_d, st) = setup();
    let out = tempfile::tempdir().unwrap();
    let stats = clone_tree(&st.base.root, out.path(), &st, &names(&st)).unwrap();
    assert_eq!(stats.cloned + stats.copied, 3);
    for (rel, _) in st.files() {
        assert_eq!(fs::read(out.path().join(&rel)).unwrap(), fs::read(st.base.root.join(&rel)).unwrap());
    }
}

#[test]
fn editing_clone_never_changes_source() {
    let (d, st) = setup();
    let out = tempfile::tempdir().unwrap();
    clone_tree(&st.base.root, out.path(), &st, &names(&st)).unwrap();
    fs::write(out.path().join("a.txt"), b"EDITED").unwrap();
    {
        use std::io::Write;
        let mut f = fs::OpenOptions::new().append(true).open(out.path().join("b.txt")).unwrap();
        f.write_all(b"++").unwrap();
    }
    assert_eq!(fs::read(d.path().join("a.txt")).unwrap(), b"alpha");
    assert_eq!(fs::read(d.path().join("b.txt")).unwrap(), b"bravo");
}

#[test]
fn clone_file_reports_kind_and_replaces() {
    let d = tempfile::tempdir().unwrap();
    fs::write(d.path().join("s"), b"data").unwrap();
    fs::write(d.path().join("d"), b"old").unwrap();
    let kind = clone_file(&d.path().join("s"), &d.path().join("d")).unwrap();
    println!("clone kind on this filesystem: {kind:?}");
    assert!(matches!(kind, CloneKind::Cloned | CloneKind::Copied));
    assert_eq!(fs::read(d.path().join("d")).unwrap(), b"data");
    fs::write(d.path().join("d"), b"changed").unwrap();
    assert_eq!(fs::read(d.path().join("s")).unwrap(), b"data");
}
