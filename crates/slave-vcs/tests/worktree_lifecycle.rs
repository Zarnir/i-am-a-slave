//! End-to-end tests against a real tempdir-backed git repo.
//!
//! Each test initialises a fresh repo via `git init -b main`, configures a
//! committer, lands an initial commit, then exercises the public API. Tests
//! require `git` on PATH (Apple Git 2.x or upstream 2.40+).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use slave_vcs::{
    changed_files, repo::Repo, worktree, MergeOutcome, SerializedMerger, VcsError,
};
use tempfile::TempDir;

fn git(cwd: &Path, args: &[&str]) {
    let out = Command::new("git").args(args).current_dir(cwd).output().unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed in {:?}: {}",
        args,
        cwd,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn write(p: &Path, s: &str) {
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, s).unwrap();
}

fn init_test_repo() -> (TempDir, Repo) {
    let td = TempDir::new().unwrap();
    let p = td.path();
    git(p, &["init", "-q", "-b", "main"]);
    git(p, &["config", "user.email", "test@example.com"]);
    git(p, &["config", "user.name", "Test"]);
    git(p, &["config", "commit.gpgsign", "false"]);
    // initial commit so HEAD resolves
    write(&p.join("README.md"), "# test\n");
    git(p, &["add", "README.md"]);
    git(p, &["commit", "-q", "-m", "init"]);
    let r = Repo::open(p).unwrap();
    (td, r)
}

#[tokio::test]
async fn worktree_add_list_remove_cycle() {
    let (td, repo) = init_test_repo();
    let wt_dir = td.path().parent().unwrap().join(format!(
        "{}-wt",
        td.path().file_name().unwrap().to_string_lossy()
    ));
    // ensure clean
    let _ = fs::remove_dir_all(&wt_dir);

    worktree::add(&repo, "feat-x", &wt_dir).await.unwrap();
    let entries = worktree::list(&repo).await.unwrap();
    assert!(
        entries.iter().any(|e| e.branch == "feat-x"),
        "feat-x not in worktree list: {entries:#?}"
    );

    worktree::remove(&repo, &wt_dir).await.unwrap();
    worktree::prune(&repo).await.unwrap();
    let entries = worktree::list(&repo).await.unwrap();
    assert!(
        !entries.iter().any(|e| e.branch == "feat-x"),
        "feat-x still in worktree list after remove: {entries:#?}"
    );

    let _ = fs::remove_dir_all(&wt_dir);
}

#[tokio::test]
async fn changed_files_clean_then_dirty() {
    let (td, _repo) = init_test_repo();
    let p = td.path();

    let clean = changed_files(p).await.unwrap();
    assert!(clean.is_empty(), "fresh repo should have no changes, got {clean:?}");

    write(&p.join("new.txt"), "hello\n");
    let dirty = changed_files(p).await.unwrap();
    assert!(
        dirty.contains(&PathBuf::from("new.txt")),
        "expected new.txt in changed_files, got {dirty:?}"
    );

    // Modify the tracked README — should also show up.
    write(&p.join("README.md"), "# test\nchanged\n");
    let dirty2 = changed_files(p).await.unwrap();
    assert!(dirty2.contains(&PathBuf::from("new.txt")));
    assert!(dirty2.contains(&PathBuf::from("README.md")));
    // sorted + deduped
    let mut sorted = dirty2.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted, dirty2);
}

#[tokio::test]
async fn serialized_merge_succeeds_for_disjoint_changes() {
    let (td, repo) = init_test_repo();
    let p = td.path();

    // branch A touches a.txt
    git(p, &["checkout", "-q", "-b", "feat-a"]);
    write(&p.join("a.txt"), "A\n");
    git(p, &["add", "a.txt"]);
    git(p, &["commit", "-q", "-m", "add a"]);

    // branch B touches b.txt (off main)
    git(p, &["checkout", "-q", "main"]);
    git(p, &["checkout", "-q", "-b", "feat-b"]);
    write(&p.join("b.txt"), "B\n");
    git(p, &["add", "b.txt"]);
    git(p, &["commit", "-q", "-m", "add b"]);

    // back to main, merge A then B
    git(p, &["checkout", "-q", "main"]);
    let m = SerializedMerger::new();
    let out_a: MergeOutcome = m.merge(&repo, "feat-a", "main").await.unwrap();
    assert!(out_a.merged);
    assert_eq!(out_a.commit_sha.len(), 40);

    let out_b: MergeOutcome = m.merge(&repo, "feat-b", "main").await.unwrap();
    assert!(out_b.merged);
    assert_ne!(out_a.commit_sha, out_b.commit_sha);

    // both files now exist on main
    assert!(p.join("a.txt").exists());
    assert!(p.join("b.txt").exists());
}

#[tokio::test]
async fn serialized_merge_surfaces_conflict() {
    let (td, repo) = init_test_repo();
    let p = td.path();

    // common base file
    write(&p.join("c.txt"), "base\n");
    git(p, &["add", "c.txt"]);
    git(p, &["commit", "-q", "-m", "base c"]);

    git(p, &["checkout", "-q", "-b", "feat-c1"]);
    write(&p.join("c.txt"), "from c1\n");
    git(p, &["add", "c.txt"]);
    git(p, &["commit", "-q", "-m", "c1"]);

    git(p, &["checkout", "-q", "main"]);
    git(p, &["checkout", "-q", "-b", "feat-c2"]);
    write(&p.join("c.txt"), "from c2\n");
    git(p, &["add", "c.txt"]);
    git(p, &["commit", "-q", "-m", "c2"]);

    git(p, &["checkout", "-q", "main"]);
    let m = SerializedMerger::new();
    // first merge succeeds
    m.merge(&repo, "feat-c1", "main").await.unwrap();
    // second merge conflicts on c.txt
    let err = m.merge(&repo, "feat-c2", "main").await.unwrap_err();
    match err {
        VcsError::MergeConflict { files } => {
            assert!(
                files.iter().any(|f| f == Path::new("c.txt")),
                "expected c.txt in conflict files, got {files:?}"
            );
        }
        other => panic!("expected MergeConflict, got {other:?}"),
    }

    // worktree should be clean again after abort
    let dirty = changed_files(p).await.unwrap();
    assert!(dirty.is_empty(), "expected clean worktree after merge --abort, got {dirty:?}");
}
