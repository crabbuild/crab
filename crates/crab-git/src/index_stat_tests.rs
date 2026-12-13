use super::*;
use std::io::Write;
use std::process::Command;

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("--literal-pathspecs")
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("missing-global"))
        .current_dir(root)
        .output()
        .expect("Git runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("Git output")
}

fn repository() -> tempfile::TempDir {
    let directory = tempfile::tempdir().expect("repository");
    let root = directory.path();
    git(root, &["init", "--quiet"]);
    git(root, &["config", "user.name", "Fixture"]);
    git(root, &["config", "user.email", "test@example.invalid"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    std::fs::write(root.join("other.txt"), "original").expect("sibling");
    git(root, &["add", "--", "other.txt"]);
    git(root, &["commit", "--quiet", "-m", "fixture"]);
    directory
}

#[test]
fn index_size_matches_git_for_multiples_of_four_gibibytes() {
    let four_gib = 1_u64 << 32;
    assert_eq!(
        [0, 1, four_gib - 1, four_gib, four_gib + 7, 3 * four_gib].map(git_index_size),
        [0, 1, u32::MAX, 0x8000_0000, 7, 0x8000_0000]
    );
}

#[test]
fn publication_refresh_clears_filtered_status_and_keeps_sibling_staging() {
    let directory = repository();
    let root = directory.path();
    git(root, &["config", "filter.demo.clean", "printf pointer"]);
    git(root, &["config", "filter.demo.required", "true"]);
    std::fs::write(root.join(".gitattributes"), "*.bin filter=demo -text\n").expect("attributes");
    std::fs::write(root.join("model[1].bin"), "pointer").expect("pointer");
    git(root, &["add", "--", ".gitattributes", "model[1].bin"]);
    git(root, &["commit", "--quiet", "-m", "pointer"]);
    std::fs::write(root.join("other.txt"), "staged sibling").expect("sibling");
    git(root, &["add", "--", "other.txt"]);
    let entries = git(root, &["ls-files", "--stage"]);
    let mut temporary = tempfile::NamedTempFile::new_in(root).expect("output");
    temporary
        .write_all(&vec![7; 2 * 1024 * 1024])
        .expect("write");
    let update = IndexStatUpdate::from_file("model[1].bin".into(), temporary.as_file(), b"pointer")
        .expect("stat");
    temporary
        .persist(root.join("model[1].bin"))
        .expect("publish");
    assert!(git(root, &["status", "--porcelain", "--", "model[1].bin"]).contains(" M "));
    assert_eq!(refresh(root, &[update]).expect("refresh"), 1);
    assert_eq!(
        (
            git(root, &["status", "--porcelain", "--", "model[1].bin"]),
            git(root, &["ls-files", "--stage"])
        ),
        (String::new(), entries)
    );
}

#[test]
fn refresh_skips_a_replaced_index_identity() {
    for by_oid in [false, true] {
        let directory = repository();
        let root = directory.path();
        let file = std::fs::File::open(root.join("other.txt")).expect("file");
        let update = if by_oid {
            let oid = git(root, &["rev-parse", ":other.txt"]);
            IndexStatUpdate::from_file_oid("other.txt".into(), &file, oid.trim())
        } else {
            IndexStatUpdate::from_file("other.txt".into(), &file, b"original")
        }
        .expect("stat");
        std::fs::write(root.join("other.txt"), "replacement").expect("edit");
        git(root, &["add", "--", "other.txt"]);
        let before = std::fs::read(root.join(".git/index")).expect("index");
        assert_eq!(refresh(root, &[update]).expect("refresh"), 0);
        assert_eq!(
            std::fs::read(root.join(".git/index")).expect("index"),
            before
        );
    }
}

#[test]
fn refresh_retains_captured_stat_so_later_edits_stay_visible() {
    let directory = repository();
    let root = directory.path();
    let file = std::fs::File::open(root.join("other.txt")).expect("file");
    let update = IndexStatUpdate::from_file("other.txt".into(), &file, b"original").expect("stat");
    std::fs::write(root.join("other.txt"), "modified").expect("same-size edit");
    refresh(root, &[update]).expect("refresh");
    assert!(git(root, &["status", "--porcelain", "--", "other.txt"]).contains(" M "));
}

#[test]
fn occupied_index_lock_preserves_index_and_lock_owner() {
    let directory = repository();
    let root = directory.path();
    let before = std::fs::read(root.join(".git/index")).expect("index");
    std::fs::write(root.join(".git/index.lock"), "another writer").expect("lock");
    let file = std::fs::File::open(root.join("other.txt")).expect("file");
    let update = IndexStatUpdate::from_file("other.txt".into(), &file, b"original").expect("stat");
    assert!(refresh(root, &[update]).is_err());
    assert_eq!(
        (
            std::fs::read(root.join(".git/index")).expect("index"),
            std::fs::read(root.join(".git/index.lock")).expect("lock")
        ),
        (before, b"another writer".to_vec())
    );
}
