use super::*;
use crate::stage::{Cmd, Dep, Out, OutKind, Stage, StageName};
use tempfile::TempDir;

fn test_stage() -> Stage {
    let mut stage = Stage::new(
        StageName::parse("prep").unwrap(),
        Cmd::Shell("cat input.txt > output.txt".to_owned()),
    );
    stage.hermetic = true;
    stage.deps.push(Dep::Path(PathBuf::from("input.txt")));
    stage
        .outs
        .push(Out::new(PathBuf::from("output.txt"), OutKind::File));
    stage
}

#[test]
fn profile_allows_declared_dep_and_out_without_repo_read_access() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("input.txt"), b"ok").unwrap();
    let workflow_root = tmp.path().join(".crab/workflow");
    std::fs::create_dir_all(&workflow_root).unwrap();

    let policy = HermeticSandboxPolicy::for_stage(
        &test_stage(),
        Some(tmp.path()),
        Some(tmp.path()),
        &workflow_root,
    )
    .unwrap();
    let profile = policy.profile();

    assert!(profile.contains("input.txt"));
    assert!(profile.contains("output.txt"));
    assert!(!profile.contains(&format!(
        "(allow file-read-data (subpath {}))",
        quoted(tmp.path())
    )));
}

#[test]
fn parses_permission_denied_path_relative_to_cwd() {
    let tmp = TempDir::new().unwrap();
    let workflow_root = tmp.path().join(".crab/workflow");
    std::fs::create_dir_all(&workflow_root).unwrap();
    let policy = HermeticSandboxPolicy::for_stage(
        &test_stage(),
        Some(tmp.path()),
        Some(tmp.path()),
        &workflow_root,
    )
    .unwrap();

    let path = policy
        .violation_path("cat: secret.txt: Operation not permitted")
        .unwrap();

    assert_eq!(
        path,
        std::fs::canonicalize(tmp.path())
            .unwrap()
            .join("secret.txt")
    );
}

#[cfg(target_os = "macos")]
#[test]
fn sandbox_exec_denies_undeclared_repo_reads() {
    if !Path::new(SANDBOX_EXEC).is_file() {
        return;
    }

    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("input.txt"), b"ok").unwrap();
    std::fs::write(tmp.path().join("secret.txt"), b"secret").unwrap();
    let workflow_root = tmp.path().join(".crab/workflow");
    std::fs::create_dir_all(&workflow_root).unwrap();
    let policy = HermeticSandboxPolicy::for_stage(
        &test_stage(),
        Some(tmp.path()),
        Some(tmp.path()),
        &workflow_root,
    )
    .unwrap();

    let output = std::process::Command::new(SANDBOX_EXEC)
        .arg("-p")
        .arg(policy.profile())
        .arg("--")
        .arg("/bin/sh")
        .arg("-c")
        .arg("cat input.txt > output.txt")
        .current_dir(tmp.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let output = std::process::Command::new(SANDBOX_EXEC)
        .arg("-p")
        .arg(policy.profile())
        .arg("--")
        .arg("/bin/sh")
        .arg("-c")
        .arg("cat secret.txt >/dev/null")
        .current_dir(tmp.path())
        .output()
        .unwrap();
    assert!(!output.status.success());
}
