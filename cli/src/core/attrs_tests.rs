use super::*;
use std::io::Write;

fn write_file(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut f = std::fs::File::create(path).unwrap();
    f.write_all(contents.as_bytes()).unwrap();
}

#[test]
fn detects_root_filter_crab() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(&tmp.path().join(".gitattributes"), "*.bin filter=crab\n");
    let r = AttrsReader::open(tmp.path()).unwrap();
    assert!(r.has_filter("model.bin", "crab"));
    assert!(r.has_filter("dir/model.bin", "crab"));
    assert!(!r.has_filter("notes.txt", "crab"));
}

#[test]
fn shared_reader_keeps_concurrent_filter_matches_independent() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        &tmp.path().join(".gitattributes"),
        "*.bin filter=crab\n*.mp4 filter=lfs\n",
    );
    let reader = &AttrsReader::open(tmp.path()).unwrap();
    std::thread::scope(|scope| {
        for (path, expected) in [
            ("data.bin", true),
            ("clip.mp4", false),
            ("missing.txt", false),
        ] {
            scope.spawn(move || {
                for _ in 0..256 {
                    assert_eq!(reader.has_filter(path, "crab"), expected);
                }
            });
        }
    });
}

#[test]
fn filter_lfs_is_distinct_from_filter_crab() {
    let tmp = tempfile::tempdir().unwrap();
    write_file(
        &tmp.path().join(".gitattributes"),
        "*.bin filter=lfs\n*.safetensors filter=crab\n",
    );
    let r = AttrsReader::open(tmp.path()).unwrap();
    assert!(r.has_filter("a.bin", "lfs"));
    assert!(!r.has_filter("a.bin", "crab"));
    assert!(r.has_filter("a.safetensors", "crab"));
    assert!(!r.has_filter("a.safetensors", "lfs"));
}

#[test]
fn nested_gitattributes_override_root() {
    let tmp = tempfile::tempdir().unwrap();
    // Root says everything under data/ is crab.
    write_file(
        &tmp.path().join(".gitattributes"),
        "data/**/*.bin filter=crab\n",
    );
    // Nested cancels it for archive.
    write_file(
        &tmp.path().join("data/archive/.gitattributes"),
        "*.bin -filter\n",
    );
    let r = AttrsReader::open(tmp.path()).unwrap();
    assert!(r.has_filter("data/current.bin", "crab"));
    assert!(!r.has_filter("data/archive/old.bin", "crab"));
}

#[test]
fn missing_gitattributes_is_harmless() {
    let tmp = tempfile::tempdir().unwrap();
    let r = AttrsReader::open(tmp.path()).unwrap();
    assert!(!r.has_filter("anything.bin", "crab"));
}

#[test]
fn worktree_stack_config_root_matches_input() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = worktree_stack_config(tmp.path());
    assert_eq!(cfg.repo_root, tmp.path());
}

#[test]
fn worktree_stack_config_platform_case_default() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = worktree_stack_config(tmp.path());
    if cfg!(target_os = "macos") || cfg!(target_os = "windows") {
        assert_eq!(cfg.case, Case::Fold, "expected case-fold on macOS/Windows");
        assert!(cfg.ignore_case_fs);
    } else {
        assert_eq!(
            cfg.case,
            Case::Sensitive,
            "expected case-sensitive on Linux"
        );
        assert!(!cfg.ignore_case_fs);
    }
}

#[test]
fn worktree_stack_config_discovers_sparse_checkout() {
    let tmp = tempfile::tempdir().unwrap();

    // No file → None.
    let cfg = worktree_stack_config(tmp.path());
    assert!(cfg.sparse_checkout_file.is_none());

    // Present → Some(path).
    let info_dir = tmp.path().join(".git").join("info");
    std::fs::create_dir_all(&info_dir).unwrap();
    let sparse = info_dir.join("sparse-checkout");
    std::fs::write(&sparse, "src/*\n").unwrap();
    let cfg = worktree_stack_config(tmp.path());
    assert_eq!(cfg.sparse_checkout_file.as_deref(), Some(sparse.as_path()));
}

#[test]
fn worktree_stack_config_uses_linked_worktree_private_git_info() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let linked = tmp.path().join("linked");
    let init = std::process::Command::new("git")
        .args(["init", "-q", repo.to_str().unwrap()])
        .output()
        .unwrap();
    if !init.status.success() {
        eprintln!("SKIP: git init failed");
        return;
    }
    std::fs::write(repo.join("a.txt"), b"a\n").unwrap();
    std::process::Command::new("git")
        .args(["config", "user.email", "attrs@crab.dev"])
        .current_dir(&repo)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.name", "crab-attrs"])
        .current_dir(&repo)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["add", "a.txt"])
        .current_dir(&repo)
        .output()
        .unwrap();
    let commit = std::process::Command::new("git")
        .args(["commit", "-qm", "init"])
        .current_dir(&repo)
        .output()
        .unwrap();
    if !commit.status.success() {
        eprintln!("SKIP: git commit failed");
        return;
    }
    let add = std::process::Command::new("git")
        .args([
            "worktree",
            "add",
            "-q",
            "--detach",
            linked.to_str().unwrap(),
            "HEAD",
        ])
        .current_dir(&repo)
        .output()
        .unwrap();
    if !add.status.success() {
        eprintln!("SKIP: git worktree add failed");
        return;
    }

    let main_info = repo.join(".git").join("info");
    std::fs::create_dir_all(&main_info).unwrap();
    std::fs::write(main_info.join("sparse-checkout"), "main/**\n").unwrap();

    let ctx = crate::git::worktree::WorktreeContext::resolve_from_path(&linked).unwrap();
    let linked_info = ctx.per_worktree_git_dir.join("info");
    std::fs::create_dir_all(&linked_info).unwrap();
    let linked_sparse = linked_info.join("sparse-checkout");
    std::fs::write(&linked_sparse, "linked/**\n").unwrap();

    let cfg = worktree_stack_config(&linked);
    assert_eq!(
        cfg.sparse_checkout_file.as_deref(),
        Some(linked_sparse.as_path())
    );
}
