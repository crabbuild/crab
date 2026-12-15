use super::*;
use std::io::Write;
use std::process::Command;

fn init_repo(dir: &Path) -> crate::test::git_repo::CleanGitEnvGuard {
    // Git environment overrides are process-global and other unit tests
    // temporarily set them while running shell-based repository checks.
    // Keep the guard alive through config writes and resolution so this
    // test always operates on the repository passed to it.
    let git_env = crate::test::git_repo::CleanGitEnvGuard::new();
    assert!(
        Command::new("git")
            .current_dir(dir)
            .args(["init", "--quiet"])
            .status()
            .unwrap()
            .success()
    );
    git_env
}

#[test]
fn defaults_are_correct() {
    let config = LfsConfig::default();
    assert_eq!(config.concurrent_transfers, 8);
    assert_eq!(config.fetch_recent_refs_days, 7);
    assert_eq!(config.fetch_recent_commits_days, 0);
    assert_eq!(config.prune_offset_days, 3);
    assert!(config.fetch_include.is_none());
    assert!(config.fetch_exclude.is_none());
    assert_eq!(config.transfer_max_retries, 8);
    assert_eq!(config.transfer_max_retry_delay, 10);
    assert!(!config.skip_download_errors);
    assert!(config.lfs_dir.is_none());
    assert_eq!(config.transfer_max_bandwidth, 0);
}

#[test]
fn resolve_with_no_config_files_returns_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let config = LfsConfig::resolve(dir.path()).unwrap();
    assert_eq!(config, LfsConfig::default());
}

#[test]
fn lfsconfig_overrides_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let lfsconfig = dir.path().join(".lfsconfig");
    let mut f = std::fs::File::create(&lfsconfig).unwrap();
    writeln!(f, "[lfs]").unwrap();
    writeln!(f, "    concurrenttransfers = 4").unwrap();
    writeln!(f, "    fetchrecentrefsdays = 14").unwrap();
    writeln!(f, "    skipdownloaderrors = true").unwrap();
    writeln!(f, "    fetchinclude = *.bin").unwrap();
    drop(f);

    let config = LfsConfig::resolve(dir.path()).unwrap();
    assert_eq!(config.concurrent_transfers, 4);
    assert_eq!(config.fetch_recent_refs_days, 14);
    assert!(config.skip_download_errors);
    assert_eq!(config.fetch_include.as_deref(), Some("*.bin"));
}

#[test]
fn gitconfig_overrides_lfsconfig() {
    let dir = tempfile::tempdir().unwrap();
    let _git_env = init_repo(dir.path());

    // Create .git/config with one value.
    let gitconfig = dir.path().join(".git/config");
    let mut f = std::fs::File::create(&gitconfig).unwrap();
    writeln!(f, "[lfs]").unwrap();
    writeln!(f, "    concurrenttransfers = 2").unwrap();
    writeln!(f, "    pruneoffsetdays = 10").unwrap();
    drop(f);

    // `.lfsconfig` has lower precedence than the effective Git config.
    let lfsconfig = dir.path().join(".lfsconfig");
    let mut f = std::fs::File::create(&lfsconfig).unwrap();
    writeln!(f, "[lfs]").unwrap();
    writeln!(f, "    concurrenttransfers = 16").unwrap();
    drop(f);

    let config = LfsConfig::resolve(dir.path()).unwrap();
    assert_eq!(config.concurrent_transfers, 2);
    assert_eq!(config.prune_offset_days, 10);
}

#[test]
fn transfer_subsection_parsing() {
    let dir = tempfile::tempdir().unwrap();
    let lfsconfig = dir.path().join(".lfsconfig");
    let mut f = std::fs::File::create(&lfsconfig).unwrap();
    writeln!(f, "[lfs \"transfer\"]").unwrap();
    writeln!(f, "    maxretries = 12").unwrap();
    writeln!(f, "    maxretrydelay = 30").unwrap();
    drop(f);

    let config = LfsConfig::resolve(dir.path()).unwrap();
    assert_eq!(config.transfer_max_retries, 12);
    assert_eq!(config.transfer_max_retry_delay, 30);
}

#[test]
fn concurrent_transfers_out_of_range_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let lfsconfig = dir.path().join(".lfsconfig");
    let mut f = std::fs::File::create(&lfsconfig).unwrap();
    writeln!(f, "[lfs]").unwrap();
    writeln!(f, "    concurrenttransfers = 200").unwrap();
    drop(f);

    let err = LfsConfig::resolve(dir.path()).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("out of range"), "unexpected error: {msg}");
}

#[test]
fn invalid_integer_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let lfsconfig = dir.path().join(".lfsconfig");
    let mut f = std::fs::File::create(&lfsconfig).unwrap();
    writeln!(f, "[lfs]").unwrap();
    writeln!(f, "    concurrenttransfers = abc").unwrap();
    drop(f);

    let err = LfsConfig::resolve(dir.path()).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("invalid integer"), "unexpected error: {msg}");
}

#[test]
fn invalid_boolean_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let lfsconfig = dir.path().join(".lfsconfig");
    let mut f = std::fs::File::create(&lfsconfig).unwrap();
    writeln!(f, "[lfs]").unwrap();
    writeln!(f, "    skipdownloaderrors = maybe").unwrap();
    drop(f);

    let err = LfsConfig::resolve(dir.path()).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("invalid boolean"), "unexpected error: {msg}");
}

#[test]
fn lfs_dir_override() {
    let dir = tempfile::tempdir().unwrap();
    let _git_env = init_repo(dir.path());
    let lfsconfig = dir.path().join(".git/config");
    let mut f = std::fs::File::create(&lfsconfig).unwrap();
    writeln!(f, "[lfs]").unwrap();
    writeln!(f, "    lfsdir = /custom/lfs/path").unwrap();
    drop(f);

    let config = LfsConfig::resolve(dir.path()).unwrap();
    assert_eq!(config.lfs_dir, Some(PathBuf::from("/custom/lfs/path")));
}

#[test]
fn standard_lfs_storage_override() {
    let dir = tempfile::tempdir().unwrap();
    let _git_env = init_repo(dir.path());
    let lfsconfig = dir.path().join(".git/config");
    let mut f = std::fs::File::create(&lfsconfig).unwrap();
    writeln!(f, "[lfs]").unwrap();
    writeln!(f, "    storage = relative-lfs-cache").unwrap();
    drop(f);

    let config = LfsConfig::resolve(dir.path()).unwrap();

    assert_eq!(config.lfs_dir, Some(PathBuf::from("relative-lfs-cache")));
    assert_eq!(
        config.storage_dir(Path::new("/repo/.git")),
        PathBuf::from("/repo/.git/relative-lfs-cache")
    );
}

#[test]
fn resolve_storage_dir_uses_repository_lfs_storage() {
    let dir = tempfile::tempdir().unwrap();
    let _git_env = init_repo(dir.path());
    let gitconfig = dir.path().join(".git/config");
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(gitconfig)
        .unwrap();
    writeln!(file, "[lfs]").unwrap();
    writeln!(file, "    storage = custom-lfs-cache").unwrap();

    assert_eq!(
        LfsConfig::resolve_storage_dir(dir.path()).unwrap(),
        dir.path()
            .canonicalize()
            .unwrap()
            .join(".git/custom-lfs-cache")
    );
}

#[test]
fn tracked_lfsconfig_cannot_redirect_storage() {
    let dir = tempfile::tempdir().unwrap();
    let lfsconfig = dir.path().join(".lfsconfig");
    let mut f = std::fs::File::create(&lfsconfig).unwrap();
    writeln!(f, "[lfs]").unwrap();
    writeln!(f, "    storage = /outside/repository").unwrap();
    drop(f);

    let config = LfsConfig::resolve(dir.path()).unwrap();

    assert!(config.lfs_dir.is_none());
}

#[test]
fn comments_and_empty_lines_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let lfsconfig = dir.path().join(".lfsconfig");
    let mut f = std::fs::File::create(&lfsconfig).unwrap();
    writeln!(f, "# This is a comment").unwrap();
    writeln!(f, "").unwrap();
    writeln!(f, "[lfs]").unwrap();
    writeln!(f, "; another comment").unwrap();
    writeln!(f, "    concurrenttransfers = 5").unwrap();
    writeln!(f, "").unwrap();
    drop(f);

    let config = LfsConfig::resolve(dir.path()).unwrap();
    assert_eq!(config.concurrent_transfers, 5);
}

#[test]
fn non_lfs_sections_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let lfsconfig = dir.path().join(".lfsconfig");
    let mut f = std::fs::File::create(&lfsconfig).unwrap();
    writeln!(f, "[core]").unwrap();
    writeln!(f, "    autocrlf = true").unwrap();
    writeln!(f, "[lfs]").unwrap();
    writeln!(f, "    concurrenttransfers = 3").unwrap();
    writeln!(f, "[remote \"origin\"]").unwrap();
    writeln!(f, "    url = https://example.com").unwrap();
    drop(f);

    let config = LfsConfig::resolve(dir.path()).unwrap();
    assert_eq!(config.concurrent_transfers, 3);
}

#[test]
fn parse_bool_variants() {
    assert!(parse_bool("true", "k", "o").unwrap());
    assert!(parse_bool("yes", "k", "o").unwrap());
    assert!(parse_bool("on", "k", "o").unwrap());
    assert!(parse_bool("1", "k", "o").unwrap());
    assert!(!parse_bool("false", "k", "o").unwrap());
    assert!(!parse_bool("no", "k", "o").unwrap());
    assert!(!parse_bool("off", "k", "o").unwrap());
    assert!(!parse_bool("0", "k", "o").unwrap());
    assert!(parse_bool("maybe", "k", "o").is_err());
}
