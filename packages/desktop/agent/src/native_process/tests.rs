use super::*;

fn output() -> SharedStdout {
    Arc::new(Mutex::new(tokio::io::stdout()))
}

async fn open(service: &NativeProcesses, root: &std::path::Path, command: &str) -> (String, u32) {
    let id = uuid::Uuid::new_v4().to_string();
    let value = service
        .open(
            Open {
                task_id: None,
                process_id: id.clone(),
                executable: "/bin/sh".into(),
                args: vec!["-c".into(), command.into()],
                cwd: root.to_path_buf(),
            },
            output(),
        )
        .await
        .unwrap();
    (id, value["pid"].as_u64().unwrap() as u32)
}

async fn until(mut ready: impl AsyncFnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(15), async {
        while !ready().await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn stdin_acknowledges_real_bytes_and_release_requires_physical_close() {
    let root = tempfile::tempdir().unwrap();
    let service = NativeProcesses::default();
    let (id, pid) = open(&service, root.path(), "cat > received.bin").await;
    let bytes = [0, 255, b'\n', 128, b'x'];
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    service
        .write(Write {
            process_id: id.clone(),
            bytes_b64: encoded,
        })
        .await
        .unwrap();
    assert!(
        service
            .release(Target {
                process_id: id.clone()
            })
            .await
            .is_err()
    );
    service
        .close_input(Target {
            process_id: id.clone(),
        })
        .await
        .unwrap();
    let process = service.process(&id).await.unwrap();
    let exit = tokio::time::timeout(Duration::from_secs(15), wait_closed(process.closed.clone()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            exit.code,
            group_exists(pid).await.unwrap(),
            tokio::fs::read(root.path().join("received.bin"))
                .await
                .unwrap()
        ),
        (Some(0), false, bytes.to_vec())
    );
    service.release(Target { process_id: id }).await.unwrap();
    service.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn output_credit_bounds_both_streams_until_exact_acknowledgement() {
    let root = tempfile::tempdir().unwrap();
    let service = NativeProcesses::default();
    let (id, _) = open(&service, root.path(), "printf stdout; printf stderr >&2").await;
    let process = service.process(&id).await.unwrap();
    until(async || {
        process.credit[0].pending.lock().await.is_some()
            && process.credit[1].pending.lock().await.is_some()
    })
    .await;
    assert!(process.closed.borrow().is_none());
    assert!(
        service
            .ack(Ack {
                process_id: id.clone(),
                stream: Stream::Stdout,
                sequence: 2
            })
            .await
            .is_err()
    );
    for stream in [Stream::Stdout, Stream::Stderr] {
        service
            .ack(Ack {
                process_id: id.clone(),
                stream,
                sequence: 1,
            })
            .await
            .unwrap();
        assert!(
            service
                .ack(Ack {
                    process_id: id.clone(),
                    stream,
                    sequence: 1
                })
                .await
                .is_err()
        );
    }
    let exit = tokio::time::timeout(Duration::from_secs(15), wait_closed(process.closed.clone()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(exit.code, Some(0));
    service.release(Target { process_id: id }).await.unwrap();
    service.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_retires_descendants_and_rejects_new_spawns() {
    let root = tempfile::tempdir().unwrap();
    let service = NativeProcesses::default();
    let (_, pid) = open(
        &service,
        root.path(),
        "sleep 120 & echo $! > descendant.pid; wait",
    )
    .await;
    until(async || {
        tokio::fs::try_exists(root.path().join("descendant.pid"))
            .await
            .unwrap()
    })
    .await;
    let descendant: u32 = tokio::fs::read_to_string(root.path().join("descendant.pid"))
        .await
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    service.shutdown().await.unwrap();
    assert!(!group_exists(pid).await.unwrap());
    // Signal zero against a PID distinguishes a still-running descendant
    // from merely seeing the leader's closed stdio.
    // SAFETY: signal zero only queries the descendant created by this fixture.
    assert_eq!(unsafe { libc::kill(descendant as i32, 0) }, -1);
    assert!(
        service
            .open(
                Open {
                    task_id: None,
                    process_id: uuid::Uuid::new_v4().to_string(),
                    executable: "/bin/sh".into(),
                    args: vec![],
                    cwd: root.path().to_path_buf()
                },
                output()
            )
            .await
            .is_err()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_escalates_a_term_resistant_group_before_acknowledging_closure() {
    let root = tempfile::tempdir().unwrap();
    let service = NativeProcesses::default();
    let (id, pid) = open(
        &service,
        root.path(),
        "trap '' TERM; sleep 120 & echo ready > ready; wait",
    )
    .await;
    until(async || {
        tokio::fs::try_exists(root.path().join("ready"))
            .await
            .unwrap()
    })
    .await;
    let stopped = tokio::time::timeout(
        Duration::from_secs(15),
        service.stop(Stop {
            process_id: id.clone(),
            force: false,
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        (stopped["signal"].as_i64(), group_exists(pid).await.unwrap()),
        (Some(i64::from(libc::SIGKILL)), false)
    );
    service.release(Target { process_id: id }).await.unwrap();
    service.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn force_stop_does_not_wait_for_the_term_grace_period() {
    let root = tempfile::tempdir().unwrap();
    let service = NativeProcesses::default();
    let (id, _) = open(
        &service,
        root.path(),
        "trap '' TERM; echo ready > ready; sleep 120",
    )
    .await;
    until(async || {
        tokio::fs::try_exists(root.path().join("ready"))
            .await
            .unwrap()
    })
    .await;
    let started = tokio::time::Instant::now();
    let stopped = service
        .stop(Stop {
            process_id: id.clone(),
            force: true,
        })
        .await
        .unwrap();
    assert_eq!(
        (stopped["signal"].as_i64(), started.elapsed() < GRACE),
        (Some(i64::from(libc::SIGKILL)), true)
    );
    service.release(Target { process_id: id }).await.unwrap();
    service.shutdown().await.unwrap();
}
