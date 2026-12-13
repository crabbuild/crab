use super::*;
use std::path::Path;

struct TempGitRepo {
    _git_env: crate::test::git_repo::CleanGitEnvGuard,
    dir: tempfile::TempDir,
}

impl TempGitRepo {
    fn path(&self) -> &Path {
        self.dir.path()
    }
}

fn default_options() -> LfsLsFilesOptions {
    LfsLsFilesOptions {
        refs: Vec::new(),
        all: false,
        long: false,
        name_only: false,
        size: false,
        debug: false,
        deleted: false,
        include: None,
        exclude: None,
        json: false,
    }
}

fn entry(filename: &str) -> LfsFileEntry {
    LfsFileEntry {
        filename: filename.to_owned(),
        pointer: LfsPointer {
            oid: [9; 32],
            size: 12,
            extensions: Vec::new(),
        },
        oid_hex: hex_encode(&[9; 32]),
    }
}

fn temp_git_repo() -> TempGitRepo {
    let git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "--initial-branch=main"]);
    git(
        dir.path(),
        &["config", "user.email", "crab@example.invalid"],
    );
    git(dir.path(), &["config", "user.name", "Crab Test"]);
    TempGitRepo {
        _git_env: git_env,
        dir,
    }
}

fn git(root: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
}

fn commit_pointer(root: &Path, path: &str, oid_byte: u8, size: u64, message: &str) {
    let pointer = LfsPointer {
        oid: [oid_byte; 32],
        size,
        extensions: Vec::new(),
    };
    std::fs::write(root.join(path), pointer.serialize()).unwrap();
    git(root, &["add", path]);
    git(root, &["commit", "-m", message]);
}

#[test]
fn validate_options_rejects_all_with_ref() {
    let mut options = default_options();
    options.all = true;
    options.refs.push("HEAD".to_owned());

    assert!(validate_options(&options).is_err());
}

#[test]
fn validate_options_accepts_reference_range() {
    let mut options = default_options();
    options.refs.push("HEAD~1".to_owned());
    options.refs.push("HEAD".to_owned());

    assert!(validate_options(&options).is_ok());
}

#[test]
fn validate_options_rejects_more_than_two_refs() {
    let mut options = default_options();
    options.refs.push("HEAD~2".to_owned());
    options.refs.push("HEAD~1".to_owned());
    options.refs.push("HEAD".to_owned());

    assert!(validate_options(&options).is_err());
}

#[test]
fn validate_options_rejects_deleted_with_reference_range() {
    let mut options = default_options();
    options.deleted = true;
    options.refs.push("HEAD~1".to_owned());
    options.refs.push("HEAD".to_owned());

    assert!(validate_options(&options).is_err());
}

#[test]
fn apply_path_filters_uses_include_and_exclude() {
    let mut entries = vec![
        entry("assets/a.bin"),
        entry("assets/b.dat"),
        entry("notes/c.bin"),
    ];

    apply_path_filters(&mut entries, Some("assets/*"), Some("*.dat")).unwrap();

    let filenames: Vec<&str> = entries
        .iter()
        .map(|entry| entry.filename.as_str())
        .collect();
    assert_eq!(filenames, vec!["assets/a.bin"]);
}

#[test]
fn format_size_bytes() {
    assert_eq!(format_size(0), "0 B");
    assert_eq!(format_size(512), "512 B");
    assert_eq!(format_size(1023), "1023 B");
}

#[test]
fn format_size_kilobytes() {
    assert_eq!(format_size(1024), "1.0 KB");
    assert_eq!(format_size(1536), "1.5 KB");
}

#[test]
fn format_size_megabytes() {
    assert_eq!(format_size(1_048_576), "1.0 MB");
    assert_eq!(format_size(10_485_760), "10.0 MB");
}

#[test]
fn format_size_gigabytes() {
    assert_eq!(format_size(1_073_741_824), "1.0 GB");
}

#[test]
fn parse_ls_tree_output_extracts_blobs() {
    let output = b"100644 blob abc123def456\tpath/to/file.bin\n\
                        040000 tree deadbeef1234\tsome/dir\n\
                        100644 blob 789abc012345\tanother.txt\n";
    let result = parse_ls_tree_output(output);
    assert_eq!(result.len(), 2);
    assert_eq!(
        result[0],
        ("abc123def456".to_owned(), "path/to/file.bin".to_owned())
    );
    assert_eq!(
        result[1],
        ("789abc012345".to_owned(), "another.txt".to_owned())
    );
}

#[test]
fn parse_ls_tree_output_handles_empty() {
    let result = parse_ls_tree_output(b"");
    assert!(result.is_empty());
}

#[test]
fn parse_rev_list_objects_output_keeps_paths_with_spaces() {
    let output = b"abc123 path/with spaces.bin\n\
                       def456\n\
                       789abc plain.dat\n";
    let entries = parse_rev_list_objects_output(output);
    assert_eq!(
        entries,
        vec![
            ("abc123".to_owned(), "path/with spaces.bin".to_owned()),
            ("789abc".to_owned(), "plain.dat".to_owned()),
        ]
    );
}

#[test]
fn collect_lfs_entries_deleted_scans_history() {
    let repo = temp_git_repo();
    commit_pointer(repo.path(), "a.dat", 1, 11, "add a");
    git(repo.path(), &["rm", "a.dat"]);
    git(repo.path(), &["commit", "-m", "remove a"]);

    let mut options = default_options();
    options.deleted = true;
    let entries = collect_lfs_entries_in(&options, Some(repo.path())).unwrap();

    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].filename, "a.dat");
}

#[test]
fn collect_lfs_entries_reference_range_keeps_modified_versions() {
    let repo = temp_git_repo();
    commit_pointer(repo.path(), "b.dat", 1, 11, "add b");
    git(repo.path(), &["tag", "base"]);
    commit_pointer(repo.path(), "c.dat", 2, 22, "add c");
    commit_pointer(repo.path(), "c.dat", 3, 33, "modify c");
    git(repo.path(), &["tag", "tip"]);

    let mut options = default_options();
    options.refs = vec!["base".to_owned(), "tip".to_owned()];
    let entries = collect_lfs_entries_in(&options, Some(repo.path())).unwrap();

    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|entry| entry.filename == "c.dat"));
}
