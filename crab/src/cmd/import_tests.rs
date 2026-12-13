use super::*;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use tempfile::TempDir;

fn base_args(from: &str, to: &str) -> ImportArgs {
    ImportArgs {
        source: None,
        from: Some(from.into()),
        to: Some(to.into()),
        bucket: None,
        name: None,
        into: None,
        dest_prefix: None,
        include: Vec::new(),
        exclude: Vec::new(),
        branch: "main".into(),
        message: None,
        track: Vec::new(),
        versions: VersionsMode::Auto,
        window: None,
        at: None,
        since: None,
        until: None,
        author_template: None,
        dry_run: false,
        estimate: false,
        resume: false,
        jobs: None,
        fail_fast: false,
        force: false,
        lfs_source: None,
        lfs_objects: None,
        allow_lfs_import: false,
        lfs_store: None,
        yes: false,
        source_profile: None,
        target_profile: None,
        json: false,
        jsonl: false,
    }
}

fn file_url(path: &Path) -> String {
    format!("file://{}", path.display())
}

#[test]
fn positional_source_bucket_name_and_dest_prefix_parse() {
    let args = ImportArgs::parse_from([
        "import",
        "./large-files",
        "--bucket",
        "crab",
        "--name",
        "import-demo",
        "--dest-prefix",
        "crab/large-files",
    ]);
    assert_eq!(args.source.as_deref(), Some("./large-files"));
    assert_eq!(args.bucket.as_deref(), Some("crab"));
    assert_eq!(args.name.as_deref(), Some("import-demo"));
    assert_eq!(args.dest_prefix.as_deref(), Some("crab/large-files"));
}

#[test]
fn lfs_source_mode_defaults_to_fail() {
    let args = ImportArgs::parse_from([
        "import",
        "--from",
        "s3://src-bucket/data",
        "--to",
        "s3://dst-bucket/repo",
    ]);
    assert_eq!(args.effective_lfs_source(), LfsSourceMode::Fail);
    assert_eq!(args.effective_lfs_objects(), None);
}

#[test]
fn lfs_source_skip_parses() {
    let args = ImportArgs::parse_from([
        "import",
        "--from",
        "s3://src-bucket/data",
        "--to",
        "s3://dst-bucket/repo",
        "--lfs-source",
        "skip",
    ]);
    assert_eq!(args.effective_lfs_source(), LfsSourceMode::Skip);
}

#[test]
fn lfs_source_resolve_uses_new_object_root() {
    let args = ImportArgs::parse_from([
        "import",
        "--from",
        "s3://src-bucket/data",
        "--to",
        "s3://dst-bucket/repo",
        "--lfs-source",
        "resolve",
        "--lfs-objects",
        "s3://src-bucket/lfs",
    ]);
    assert_eq!(args.effective_lfs_source(), LfsSourceMode::Resolve);
    assert_eq!(args.effective_lfs_objects(), Some("s3://src-bucket/lfs"));
}

#[test]
fn shipped_lfs_import_aliases_still_map_to_resolve() {
    let args = ImportArgs::parse_from([
        "import",
        "--from",
        "s3://src-bucket/data",
        "--to",
        "s3://dst-bucket/repo",
        "--allow-lfs-import",
        "--lfs-store",
        "s3://src-bucket/lfs",
    ]);
    assert_eq!(args.effective_lfs_source(), LfsSourceMode::Resolve);
    assert_eq!(args.effective_lfs_objects(), Some("s3://src-bucket/lfs"));
}

#[test]
fn resume_cli_accepts_into_without_urls() {
    let args = ImportArgs::parse_from(["import", "--into", "repo", "--resume"]);
    assert_eq!(args.from, None);
    assert_eq!(args.to, None);
    assert_eq!(args.into, Some(PathBuf::from("repo")));
    assert!(args.resume);
}

fn init_empty_repo_with_identity(path: &Path) {
    fs::create_dir_all(path).unwrap();
    let status = Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("git init");
    assert!(status.success(), "git init failed");

    for (key, val) in [
        ("user.name", "Crab Import"),
        ("user.email", "import@crab.dev"),
    ] {
        let status = Command::new("git")
            .args(["config", "--local", key, val])
            .current_dir(path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("git config");
        assert!(status.success(), "git config {key} failed");
    }
}

#[tokio::test]
async fn missing_urls_without_resume_is_rejected() {
    let mut args = base_args("s3://src-bucket/data", "s3://dst-bucket/repo");
    args.from = None;
    args.to = None;
    let cancel = CancellationToken::new();
    let err = run_import(&args, &cancel).await.unwrap_err();
    assert!(
        err.to_string().contains("SOURCE or --from"),
        "unexpected error: {err:?}"
    );
}

#[tokio::test]
async fn raw_s3_from_with_raw_az_to_is_rejected() {
    // Cross-cloud raw target must surface as a scheme mismatch
    // before the pipeline kicks off. Users who genuinely want
    // cross-cloud imports have to write --to as crab://.
    let args = base_args("s3://src-bucket/data", "az://dst-container/repo");
    let cancel = CancellationToken::new();
    let err = run_import(&args, &cancel).await.unwrap_err();
    assert!(
        matches!(err, CrabError::ImportSchemeMismatch { .. }),
        "expected ImportSchemeMismatch, got {err:?}"
    );
}

#[tokio::test]
async fn local_raw_import_dry_run_reaches_real_pipeline() {
    let _git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    let tmp = TempDir::new().unwrap();
    let source = tmp.path().join("source");
    let target = tmp.path().join("target");
    let into = tmp.path().join("repo");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(&target).unwrap();
    fs::write(source.join("large.bin"), b"not actually large, just real").unwrap();
    init_empty_repo_with_identity(&into);

    let mut args = base_args(&file_url(&source), &file_url(&target));
    args.into = Some(into);
    args.dry_run = true;
    let cancel = CancellationToken::new();
    run_import(&args, &cancel)
        .await
        .expect("local dry-run should reach the import plan");
}

#[tokio::test]
async fn crab_from_is_rejected() {
    // `crab://` on --from is a wrong-command signal; the
    // correct command is `crab clone`.
    let args = base_args("crab://src-bucket/repo", "s3://dst-bucket/repo");
    let cancel = CancellationToken::new();
    let err = run_import(&args, &cancel).await.unwrap_err();
    assert!(
        matches!(err, CrabError::ImportSourceMustBeRaw { .. }),
        "expected ImportSourceMustBeRaw, got {err:?}"
    );
}
