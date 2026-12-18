//! Local Git inputs exercise CLI routing without a server or storage account.
use std::path::Path;
use std::process::Command;

fn run(root: &Path, executable: &str, args: &[&str]) -> Vec<u8> {
    let result = Command::new(executable)
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_AUTHOR_NAME", "Read test")
        .env("GIT_AUTHOR_EMAIL", "read@example.invalid")
        .env("GIT_COMMITTER_NAME", "Read test")
        .env("GIT_COMMITTER_EMAIL", "read@example.invalid")
        .env("CRAB_NO_KEYCHAIN", "1")
        .env("HOME", root)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}

#[test]
fn local_clone_and_pull_follow_the_fetch_upstream_without_loading_storage_policy() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("team/models");
    let reader = root.path().join("reader");
    let crab = env!("CARGO_BIN_EXE_crab");
    run(root.path(), "git", &["init", "-b", "main", "team/models"]);
    run(&source, "git", &["commit", "--allow-empty", "-m", "empty"]);
    let summary = run(
        root.path(),
        crab,
        &["clone", "team/models", "reader", "--json"],
    );
    let clone: serde_json::Value = serde_json::from_slice(&summary).unwrap();
    assert_eq!(clone["data"]["url"], "team/models");
    assert!(!reader.join(".crab").exists());

    run(&reader, "git", &["remote", "rename", "origin", "source"]);
    run(
        &reader,
        "git",
        &["remote", "add", "origin", "crab://unused/other"],
    );
    run(
        &reader,
        "git",
        &["config", "branch.main.pushRemote", "origin"],
    );
    run(&reader, "git", &["branch", "-m", "local"]);
    std::fs::write(reader.join("crab.toml"), "[malformed").unwrap();
    std::fs::write(source.join("code.rs"), "fn main() {}\n").unwrap();
    run(&source, "git", &["add", "code.rs"]);
    run(&source, "git", &["commit", "-m", "code"]);
    let result = run(&reader, crab, &["pull", "--json"]);
    let pull: serde_json::Value = serde_json::from_slice(&result).unwrap();
    assert_eq!(pull["schema"], "pull");
    assert_eq!(pull["data"]["remote"], "source");
    assert_eq!(pull["data"]["changed_files"], 1);
    assert_eq!(
        run(&reader, "git", &["rev-parse", "HEAD"]),
        run(&source, "git", &["rev-parse", "HEAD"])
    );
}
