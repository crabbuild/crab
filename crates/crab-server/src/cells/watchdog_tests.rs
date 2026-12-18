use super::*;

#[test]
fn host_stop_rejects_ambiguous_targets_and_changed_identity() {
    let id = "a".repeat(64);
    let row = json!({"Id":id,"Labels":{"cellar.cell":"scope","cellar.class":CLASS},"ImageID":"image","State":"running"});
    assert_eq!(target(&json!([row]), "scope", "image").unwrap(), id);
    for rows in [json!([]), json!([row, row])] {
        assert!(target(&rows, "scope", "image").is_err());
    }
    for path in [
        "/Id",
        "/Labels/cellar.cell",
        "/Labels/cellar.class",
        "/ImageID",
        "/State",
    ] {
        let mut changed = row.clone();
        *changed.pointer_mut(path).unwrap() = json!("wrong");
        assert!(
            target(&json!([changed]), "scope", "image").is_err(),
            "{path}"
        );
    }
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the isolated Linux runsc qualification daemon"]
async fn host_stops_sandbox_without_guest_or_parent_progress() {
    use crate::tests::actions::image;
    use ed25519_dalek::{Signer, SigningKey};
    let key = SigningKey::from_bytes(&rand::random());
    let runner = image("crab-runsc-probe");
    let fence = image("crab-probe-fence");
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "amd64"
    };
    let guard = Watchdog::install("a".repeat(64), key.verifying_key(), &runner, &fence, arch)
        .await
        .unwrap();
    let scope = format!("ActionSandbox:{}", uuid::Uuid::now_v7());
    let docker = |args: &[&str]| {
        let output = std::process::Command::new("docker")
            .args(["--host", "unix:///var/run/docker.sock"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    // No collector or agent exists in this sandbox. Only the host can stop it.
    let id = docker(&[
        "run",
        "-d",
        "--network=none",
        "--cap-drop=ALL",
        "--runtime=runsc",
        "--label",
        "cellar.class=ActionSandbox",
        "--label",
        &format!("cellar.cell={scope}"),
        "--entrypoint",
        "/bin/sleep",
        &runner,
        "120",
    ]);
    let until = unix_now_ms().unwrap() + 4000;
    let sign = |scope: &str, until: i64| {
        let message = format!("crab/actions/lease/v1/{scope}/{until}");
        serde_json::to_vec(&(until, key.sign(message.as_bytes()).to_bytes().to_vec())).unwrap()
    };
    let wrong = guard.arm(&scope, &sign("another", until)).await;
    let armed = guard.arm(&scope, &sign(&scope, until)).await;
    let renewal = guard.arm(&scope, &sign(&scope, until + 4000)).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let running = docker(&["inspect", "--format", "{{.State.Running}}", &id]);
    tokio::time::sleep(Duration::from_secs(6)).await;
    let status = docker(&[
        "inspect",
        "--format",
        "{{.State.Running}} {{.State.ExitCode}}",
        &id,
    ]);
    docker(&["start", &id]);
    let mut worker = Command::new("/proc/self/exe")
        .args([
            "--exact",
            "cells::watchdog::tests::crashing_worker",
            "--ignored",
            "--nocapture",
        ])
        .env_clear()
        .env("CRAB_TEST_GUARD_ID", &id)
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut ready = BufReader::new(worker.stdout.take().unwrap());
    let mut ack = Vec::new();
    let started =
        tokio::time::timeout(Duration::from_secs(10), ready.read_until(6, &mut ack)).await;
    let before = docker(&["inspect", "--format", "{{.State.Running}}", &id]);
    let killed = worker.kill().await;
    let mut after = String::new();
    for _ in 0..50 {
        after = docker(&[
            "inspect",
            "--format",
            "{{.State.Running}} {{.State.ExitCode}}",
            &id,
        ]);
        if after == "false 137" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    docker(&["rm", "-f", &id]);
    started.unwrap().unwrap();
    assert_eq!(ack.last(), Some(&6));
    killed.unwrap();
    assert_eq!(before, "true");
    assert_eq!(after, "false 137");
    assert!(wrong.is_err());
    armed.unwrap();
    renewal.unwrap();
    assert_eq!(running, "true");
    assert_eq!(status, "false 137");
}

#[test]
#[ignore = "private subprocess of the Actions watchdog"]
fn guard_process() {
    let result = actions_guard();
    // The parent has closed its copy of the readiness pipe.
    std::process::exit(if result == std::process::ExitCode::SUCCESS {
        0
    } else {
        1
    });
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "private subprocess of the worker crash test"]
async fn crashing_worker() {
    use std::io::Write;
    let id = std::env::var("CRAB_TEST_GUARD_ID").unwrap();
    let _guard = guard(&id).await.unwrap();
    std::io::stdout().write_all(&[6]).unwrap();
    std::io::stdout().flush().unwrap();
    std::future::pending::<()>().await;
}
