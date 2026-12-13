use super::*;

#[test]
fn canonical_input_resolves_client_relative_paths() {
    assert_eq!(
        MountSource::canonical_input(".").unwrap(),
        std::env::current_dir()
            .unwrap()
            .canonicalize()
            .unwrap()
            .to_str()
            .unwrap()
    );
}

// --- MountSource::parse ---

#[test]
fn parse_crab_url_is_remote() {
    let src = MountSource::parse("crab://my-bucket/ml-models").unwrap();
    assert_eq!(
        src,
        MountSource::Remote {
            url: "crab://my-bucket/ml-models".into()
        }
    );
}

#[test]
fn parse_s3_url_is_remote() {
    let src = MountSource::parse("s3://data-bucket/prefix/repo").unwrap();
    assert_eq!(
        src,
        MountSource::Remote {
            url: "s3://data-bucket/prefix/repo".into()
        }
    );
}

#[test]
fn parse_gs_url_is_remote() {
    let src = MountSource::parse("gs://gcs-bucket/repo").unwrap();
    assert_eq!(
        src,
        MountSource::Remote {
            url: "gs://gcs-bucket/repo".into()
        }
    );
}

#[test]
fn parse_az_url_is_remote() {
    let src = MountSource::parse("az://container/path").unwrap();
    assert_eq!(
        src,
        MountSource::Remote {
            url: "az://container/path".into()
        }
    );
}

#[test]
fn parse_case_insensitive_scheme() {
    let src = MountSource::parse("CRAB://Bucket/Repo").unwrap();
    // Preserves original casing in the stored URL.
    assert_eq!(
        src,
        MountSource::Remote {
            url: "CRAB://Bucket/Repo".into()
        }
    );
}

#[test]
fn parse_absolute_path_is_local() {
    let src = MountSource::parse("/home/user/my-repo").unwrap();
    assert_eq!(
        src,
        MountSource::Local {
            path: PathBuf::from("/home/user/my-repo")
        }
    );
}

#[test]
fn parse_relative_path_is_local() {
    let src = MountSource::parse("./my-repo").unwrap();
    match src {
        MountSource::Local { path } => {
            assert!(path.is_absolute(), "expected absolute path, got: {path:?}");
            assert!(
                path.to_string_lossy().ends_with("my-repo"),
                "expected path ending with my-repo, got: {path:?}"
            );
        }
        other @ MountSource::Remote { .. } => panic!("expected Local, got: {other:?}"),
    }
}

#[test]
fn parse_empty_input_errors() {
    let err = MountSource::parse("").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("cannot be empty"), "got: {msg}");
}

#[test]
fn parse_whitespace_only_errors() {
    let err = MountSource::parse("   ").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("cannot be empty"), "got: {msg}");
}

// --- validate_local ---

#[test]
fn validate_local_standard_repo() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_path = tmp.path();
    std::fs::create_dir(repo_path.join(".git")).unwrap();

    let git_dir = MountSource::validate_local(repo_path).unwrap();
    assert_eq!(git_dir, repo_path.join(".git"));
}

#[test]
fn validate_local_bare_repo() {
    let tmp = tempfile::tempdir().unwrap();
    let bare_path = tmp.path();
    std::fs::create_dir(bare_path.join("objects")).unwrap();

    let git_dir = MountSource::validate_local(bare_path).unwrap();
    assert_eq!(git_dir, bare_path);
}

#[test]
fn validate_local_worktree_git_file() {
    let tmp = tempfile::tempdir().unwrap();
    let worktree_path = tmp.path().join("worktree");
    std::fs::create_dir_all(&worktree_path).unwrap();

    // Create the actual git dir that the .git file points to.
    let actual_git_dir = tmp.path().join("actual-git-dir");
    std::fs::create_dir_all(&actual_git_dir).unwrap();

    // Write .git file with gitdir pointer.
    let git_file = worktree_path.join(".git");
    std::fs::write(&git_file, format!("gitdir: {}", actual_git_dir.display())).unwrap();

    let result = MountSource::validate_local(&worktree_path).unwrap();
    assert_eq!(result, actual_git_dir);
}

#[test]
fn validate_local_no_git_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let err = MountSource::validate_local(tmp.path()).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("not a git repository"), "got: {msg}");
}

// --- validate_remote ---

#[test]
fn validate_remote_crab_url() {
    let components = MountSource::validate_remote("crab://my-bucket/org/models").unwrap();
    assert_eq!(components.bucket, "my-bucket");
    assert_eq!(components.prefix, "org/models");
}

#[test]
fn validate_remote_s3_url() {
    let components = MountSource::validate_remote("s3://data-bucket/prefix/repo").unwrap();
    assert_eq!(components.bucket, "data-bucket");
    assert_eq!(components.prefix, "prefix/repo");
}

#[test]
fn validate_remote_gs_url() {
    let components = MountSource::validate_remote("gs://gcs-bucket/repo").unwrap();
    assert_eq!(components.bucket, "gcs-bucket");
    assert_eq!(components.prefix, "repo");
}

#[test]
fn validate_remote_az_url() {
    let components = MountSource::validate_remote("az://container/path/to/repo").unwrap();
    assert_eq!(components.bucket, "container");
    assert_eq!(components.prefix, "path/to/repo");
}

#[test]
fn validate_remote_normalizes_bucket_case() {
    let components = MountSource::validate_remote("s3://My-Bucket/Prefix").unwrap();
    assert_eq!(components.bucket, "my-bucket");
    // Prefix case is preserved (object keys are case-sensitive).
    assert_eq!(components.prefix, "Prefix");
}

#[test]
fn validate_remote_strips_trailing_slashes() {
    let components = MountSource::validate_remote("crab://bucket/repo/path/").unwrap();
    assert_eq!(components.prefix, "repo/path");
}

#[test]
fn validate_remote_missing_bucket_errors() {
    let err = MountSource::validate_remote("crab:///repo").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("include a bucket"), "got: {msg}");
}

#[test]
fn validate_remote_missing_prefix_errors() {
    let err = MountSource::validate_remote("s3://bucket/").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("repo prefix"), "got: {msg}");
}

#[test]
fn validate_remote_bucket_only_errors() {
    let err = MountSource::validate_remote("s3://bucket").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("missing repo path"), "got: {msg}");
}

#[test]
fn validate_remote_unsupported_scheme_errors() {
    let err = MountSource::validate_remote("https://bucket/repo").unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("unsupported repository URL scheme"),
        "got: {msg}"
    );
}

#[test]
fn validate_remote_missing_separator_errors() {
    let err = MountSource::validate_remote("crab:bucket/repo").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("missing scheme separator"), "got: {msg}");
}
