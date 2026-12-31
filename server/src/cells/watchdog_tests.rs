use super::*;

#[test]
fn dedicated_agent_host_keeps_its_compute_profile() {
    let agent = crate::cells::ActionCapacity::agent().unwrap();
    let actions = crate::cells::ActionCapacity::new(1).unwrap();
    let overlay = "--overlay2=root:self,size=134217728";
    let host =
        json!({"NCPU":2, "MemTotal":7_u64 << 30, "Runtimes":{"runsc":{"runtimeArgs":[overlay]}}});
    check_host(&host, agent, 128 << 20).unwrap();
    assert!(check_host(&host, agent, (128 << 20) - 1).is_err());
    assert!(check_host(&host, actions, 64 << 30).is_err());
}

#[test]
fn enrollment_requires_compute_capacity_and_a_limited_disk() {
    let one = crate::cells::ActionCapacity::new(1).unwrap();
    let two = crate::cells::ActionCapacity::new(2).unwrap();
    let overlay = "--overlay2=root:self,size=68719476736";
    let mut host =
        json!({"NCPU":8, "MemTotal":52_u64 << 30, "Runtimes":{"runsc":{"runtimeArgs":[overlay]}}});
    check_host(&host, two, 128 << 30).unwrap();
    assert!(check_host(&host, two, (128 << 30) - 1).is_err());
    host["NCPU"] = json!(7);
    assert!(check_host(&host, two, 128 << 30).is_err());
    check_host(&host, one, 64 << 30).unwrap();
    host["NCPU"] = json!(8);
    host["MemTotal"] = json!(51_u64 << 30);
    assert!(check_host(&host, two, 128 << 30).is_err());
    host["MemTotal"] = json!(26_u64 << 30);
    assert!(check_host(&host, one, 64 << 30).is_err());
    host["MemTotal"] = json!(52_u64 << 30);
    for args in [
        json!([]),
        json!(["--overlay2=root:self"]),
        json!(["--overlay2=root:self,size=68719476735"]),
        json!(["--overlay2=root:memory,size=68719476736"]),
        json!(["--overlay2=root:self,size=18446744073709551615"]),
        json!([overlay, "--overlay=false"]),
    ] {
        host["Runtimes"]["runsc"]["runtimeArgs"] = args;
        assert!(check_host(&host, two, 128 << 30).is_err());
    }
}

#[test]
fn a_runner_image_has_no_entrypoint_and_an_unprivileged_user() {
    for (user, entrypoint, accepted) in [
        ("65534:65534", json!(null), true),
        ("65534:65534", json!([]), true),
        ("65534:65534", json!(["/bin/tini"]), false),
        ("", json!(null), false),
        ("0:0", json!(null), false),
    ] {
        let info = json!({"Config": {"User": user, "Entrypoint": entrypoint}});
        assert_eq!(check_image(&info).is_ok(), accepted, "{info}");
    }
}

#[test]
fn host_stop_rejects_ambiguous_targets_and_changed_identity() {
    let id = "a".repeat(64);
    let row = json!({"Id":id,"Labels":{"cellule.cell":"scope","cellule.class":CLASS},"ImageID":"image","State":"running"});
    assert_eq!(target(&json!([row]), "scope", "image", CLASS).unwrap(), id);
    for rows in [json!([]), json!([row, row])] {
        assert!(target(&rows, "scope", "image", CLASS).is_err());
    }
    for path in [
        "/Id",
        "/Labels/cellule.cell",
        "/Labels/cellule.class",
        "/ImageID",
        "/State",
    ] {
        let mut changed = row.clone();
        *changed.pointer_mut(path).unwrap() = json!("wrong");
        assert!(
            target(&json!([changed]), "scope", "image", CLASS).is_err(),
            "{path}"
        );
    }
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the isolated Linux runsc qualification daemon"]
async fn host_stops_sandbox_without_guest_or_parent_progress() {
    use crate::{
        cells::approvals::Terms,
        tests::actions::{approve, docker, image},
    };
    use ed25519_dalek::{Signer, SigningKey};
    let key = SigningKey::from_bytes(&rand::random());
    let runner = image("crab-runsc-probe");
    let fence = image("crab-probe-fence");
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "amd64"
    };
    let files = crate::tests::tls::IdentityFiles::generate();
    // The listener has to be gone before the server binds this port.
    let free = std::net::TcpListener::bind("0.0.0.0:0").map(|l| l.local_addr());
    let port = free.unwrap().unwrap().port();
    let _server = Command::new("openssl")
        .args(["s_server", "-quiet", "-www", "-accept", &port.to_string()])
        .arg("-cert")
        .arg(&files.certificate)
        .arg("-key")
        .arg(&files.private_key)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    // No approval can name the loopback address. This sends no packet.
    let route = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    route.connect("192.0.2.1:9").unwrap();
    let digest = "a".repeat(64);
    let policy = json!({
        "profile":"crab-steps-v8","catalog_sha256":digest,"executor":digest,
        "image":runner,"fence_image":fence,"repository":uuid::Uuid::now_v7(),"owner_epoch":1,
        "commit":"b".repeat(40),"plan_digest":digest,"expires_ms":i64::MAX,
        "network":[{"host":"npm.example.com","port":port,
            "address":route.local_addr().unwrap().ip()}]
    });
    let dir = tempfile::tempdir().unwrap();
    approve(dir.path(), "policy", &key, &policy);
    let terms = Terms {
        issuer: key.verifying_key(),
        catalog_sha256: digest.clone(),
        executor: digest,
        image: runner.clone(),
        fence_image: fence.clone(),
        slots: 1,
        expires_ms: i64::MAX,
    };
    let approvals = Directory::open(dir.path().into(), terms).await.unwrap();
    let approval = approvals.current().ids().next().unwrap().clone();
    let guard = Watchdog::install(
        Authority::Actions(Arc::new(approvals)),
        key.verifying_key(),
        &runner,
        &fence,
        arch,
        crate::cells::ActionCapacity::new(1).unwrap(),
        Default::default(),
        Default::default(),
    )
    .await
    .unwrap();
    // A stop can be retried after a lost reply. Never restart that same
    // container for another lease, even after observing its exit.
    let start = || {
        let scope = format!("ActionSandbox:{}", uuid::Uuid::now_v7());
        // No collector or agent exists in this sandbox. Only the host can stop it.
        let id = docker(&[
            "run",
            "-d",
            "--network=none",
            "--cap-drop=ALL",
            "--runtime=runsc",
            "--label",
            "cellule.class=ActionSandbox",
            "--label",
            &format!("cellule.cell={scope}"),
            "--label",
            &format!("cellule.user.approval={approval}"),
            "--entrypoint",
            "/bin/sleep",
            &runner,
            "120",
        ]);
        (scope, id)
    };
    let (scope, id) = start();
    let until = unix_now_ms().unwrap() + 4000;
    let sign = |scope: &str, until: i64| {
        let message = format!("crab/actions/lease/v1/{scope}/{until}");
        serde_json::to_vec(&(until, key.sign(message.as_bytes()).to_bytes().to_vec())).unwrap()
    };
    let wrong = guard.arm(&scope, &sign("another", until)).await;
    let armed = guard.arm(&scope, &sign(&scope, until)).await;
    let renewal = guard.arm(&scope, &sign(&scope, until + 4000)).await;
    let [approved, refused] = [port, port ^ 1].map(|port| {
        docker(&[
            "exec",
            &id,
            "sh",
            "-c",
            &format!(
                "curl -sko /dev/null -w '%{{http_connect}} %{{http_code}}' \
                 -x http://127.0.0.1:3128 https://npm.example.com:{port}/ || true"
            ),
        ])
    });
    tokio::time::sleep(Duration::from_secs(5)).await;
    let running = docker(&["inspect", "--format", "{{.State.Running}}", &id]);
    tokio::time::sleep(Duration::from_secs(6)).await;
    let status = docker(&[
        "inspect",
        "--format",
        "{{.State.Running}} {{.State.ExitCode}}",
        &id,
    ]);
    docker(&["rm", "-f", &id]);
    let (scope, id) = start();
    // End only the guard while the lease still has almost a minute.
    // The owner must notice even a clean exit without another heartbeat.
    let distant = unix_now_ms().unwrap() + 55_000;
    guard.arm(&scope, &sign(&scope, distant)).await.unwrap();
    {
        let mut timers = guard.timers.lock().await;
        let timer = timers.get_mut(&scope).unwrap();
        timer.pipe.write_all(b"D").await.unwrap();
    }
    let stopped = async |id: &str| {
        let mut state = String::new();
        for _ in 0..50 {
            state = docker(&[
                "inspect",
                "--format",
                "{{.State.Running}} {{.State.ExitCode}}",
                id,
            ]);
            if state == "false 137" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        state
    };
    let after_guard = stopped(&id).await;
    let stopped_at = unix_now_ms().unwrap();
    docker(&["rm", "-f", &id]);
    let (_, id) = start();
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
    let after = stopped(&id).await;
    docker(&["rm", "-f", &id]);
    started.unwrap().unwrap();
    assert_eq!(ack.last(), Some(&6));
    killed.unwrap();
    assert_eq!(before, "true");
    assert_eq!(after, "false 137");
    assert_eq!(after_guard, "false 137");
    assert!(stopped_at < distant);
    assert!(wrong.is_err());
    armed.unwrap();
    renewal.unwrap();
    assert_eq!([approved.as_str(), &refused], ["200 200", "403 000"]);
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
