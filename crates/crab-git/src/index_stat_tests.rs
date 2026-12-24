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

#[test]
fn refresh_preserves_racy_sibling_edits() {
    for content in [b"modified".as_slice(), b""] {
        let directory = repository();
        let root = directory.path();
        git(root, &["config", "core.trustctime", "false"]);
        git(root, &["config", "core.checkStat", "minimal"]);
        std::fs::write(root.join("verified.txt"), b"verified").expect("verified file");
        git(root, &["add", "verified.txt"]);
        git(root, &["commit", "--quiet", "-m", "verified"]);
        let entries = git(root, &["ls-files", "--stage"]);
        std::fs::write(root.join("other.txt"), content).expect("sibling edit");

        // Reproduce an edit whose stat aliases the staged file, while the
        // old index timestamp still forces Git to inspect its actual bytes.
        let repo = crate::facade::open_at(root).expect("repository");
        let mut index = repo.open_index().expect("index");
        let sibling = std::fs::File::options()
            .read(true)
            .write(true)
            .open(root.join("other.txt"))
            .expect("sibling");
        sibling
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(2))
            .expect("sibling timestamp");
        let metadata = gix::index::fs::Metadata::from_file(&sibling).expect("metadata");
        let stat = gix::index::entry::Stat::from_fs(&metadata).expect("stat");
        for (entry, path) in index.entries_mut_with_paths() {
            if path == "other.txt" {
                entry.stat = stat;
            }
        }
        let mut temporary =
            tempfile::NamedTempFile::new_in(root.join(".git")).expect("index temporary");
        index
            .write_to(temporary.as_file_mut(), Default::default())
            .expect("write index");
        drop(index);
        drop(sibling);
        temporary.persist(repo.index_path()).expect("publish index");
        std::fs::File::options()
            .write(true)
            .open(repo.index_path())
            .expect("index timestamp")
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
            .expect("racy index");
        let status = || {
            git(
                root,
                &[
                    "--no-optional-locks",
                    "status",
                    "--porcelain",
                    "--",
                    "other.txt",
                ],
            )
        };
        let before = status();
        assert_eq!(before, " M other.txt\n");

        let output = std::fs::File::open(root.join("verified.txt")).expect("verified file");
        let update = IndexStatUpdate::from_file("verified.txt".into(), &output, b"verified")
            .expect("verified stat");
        refresh(root, &[update]).expect("refresh");
        assert_eq!(
            (status(), git(root, &["ls-files", "--stage"])),
            (before, entries)
        );
    }
}
