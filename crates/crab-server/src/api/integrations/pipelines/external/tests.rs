use std::{path::Path, process::Stdio};

use reqwest::Method;
use tokio::{io::AsyncBufReadExt, process::Command, time::timeout};

use super::*;
use crate::tests::http::Harness;

#[test]
fn replies_are_bound_to_the_dispatch_job_and_control_revision() {
    let dispatch = Uuid::now_v7();
    let adapter = External {
        client: reqwest::Client::new(),
        runs: "https://ci.example/v1/runs".into(),
        job: "checks".into(),
        revision: "pinned".into(),
        label: "Example".into(),
        token: "fixture".into(),
    };
    let reply = json!({
        "dispatch_id": dispatch, "job": "checks", "revision": "pinned",
        "run_id": "build-07e84a", "status": "completed", "conclusion": "success",
    });
    let verify = |value| adapter.verify(serde_json::from_value(value).unwrap(), dispatch);
    assert_eq!(
        verify(reply.clone()).ok().unwrap().id,
        BuildId::Opaque("build-07e84a".into())
    );
    for (field, invalid) in [
        ("dispatch_id", json!(Uuid::now_v7())),
        ("job", json!("wrong")),
        ("revision", json!("wrong")),
        ("run_id", json!("")),
        ("run_id", json!("a".repeat(129))),
        ("status", json!("queued")),
        ("details_url", json!("javascript:alert(1)")),
    ] {
        let mut value = reply.clone();
        value[field] = invalid;
        assert!(
            matches!(verify(value), Err(ProviderError::Rejected)),
            "{field}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "external provider qualification requires built UI, Playwright Chromium, Python 3.9+ and Git"]
async fn external_runner_tests_and_gates_the_exact_merge_candidate() {
    use super::super::tests::{PULL, SETTINGS, open_pull, require, required_check};

    // The connector knows only a pinned job command. That command tests Git
    // content before reporting the exact SHA through Crab's real CI transport.
    const JOB: &str = r#"
import os
from pathlib import Path
import tempfile
import time
from crab_ci import checkout, confirm

os.environ['CRAB_CI_TOKEN'] = Path(os.environ['CI_TOKEN_FILE']).read_text()
os.environ['CRAB_ORIGIN'] = Path(os.environ['CRAB_ORIGIN_FILE']).read_text()
with tempfile.TemporaryDirectory() as root:
    source = Path(root) / 'source'
    checkout(source, comparison=False)
    if (source / 'README.md').read_text() != 'base\nfeature\n':
        raise SystemExit('Unexpected checkout contents')
    # Keep both checks pending until the fixture observes the merge gate.
    deadline = time.monotonic() + 90
    while not Path(os.environ['ALLOW_CONFIRM']).exists():
        if time.monotonic() >= deadline:
            raise SystemExit('Candidate was never prepared')
        time.sleep(0.1)
    confirm()
"#;
    let root = tempfile::tempdir().unwrap();
    let connector_token = root.path().join("connector-token");
    let ci_token = root.path().join("ci-token");
    let origin = root.path().join("crab-origin");
    std::fs::write(&connector_token, "connector-fixture").unwrap();
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/ci");
    let python = if cfg!(windows) { "python" } else { "python3" };
    let mut provider = Command::new(python)
        .arg(example.join("external_connector.py"))
        .args([
            "--port",
            "0",
            "--job",
            "checkout",
            "--revision",
            "fixture-v1",
            "--token-file",
        ])
        .arg(&connector_token)
        .args(["--", python, "-c", JOB])
        .env("PYTHONPATH", example)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("ALLOW_CONFIRM", root.path().join("allow-confirm"))
        .env("CI_TOKEN_FILE", &ci_token)
        .env("CRAB_ORIGIN_FILE", &origin)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut output = tokio::io::BufReader::new(provider.stdout.take().unwrap());
    let mut port = String::new();
    timeout(Duration::from_secs(10), output.read_line(&mut port))
        .await
        .unwrap()
        .unwrap();
    let port: u16 = port.trim().parse().unwrap();
    let h = Harness::with_pipelines(|_| async { Pipelines::default() }).await;
    std::fs::write(origin, &h.origin).unwrap();
    let session = h.login().await;
    assert_eq!(h.json(SETTINGS, &session).await["pipelines"], json!([]));
    let poller = tokio::spawn(run(Arc::clone(&h.server)));
    let browser = Command::new("node")
        .arg(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../packages/ui/tests/qualification/configure-integration.mjs"),
        )
        .arg(&h.origin)
        .arg(format!("http://127.0.0.1:{port}"))
        .arg(&connector_token)
        .arg(&ci_token)
        .kill_on_drop(true)
        .status()
        .await
        .unwrap();
    assert!(
        browser.success(),
        "Browser could not configure the external runner"
    );
    let settings = h.json(SETTINGS, &session).await;
    let connection = Uuid::parse_str(settings["items"][0]["id"].as_str().unwrap()).unwrap();
    assert!(!settings.to_string().contains("connector-fixture"));
    let (_source, _write, head, base) = open_pull(&h, &session).await;
    require(&h, &session, connection, false).await;
    let repo = &h.server.repositories.values()[0];
    let candidate_route = format!("{PULL}/merge-candidate");
    let preview = h.json(&candidate_route, &session).await["preview"].clone();
    let prepared: Value = h
        .write(Method::POST, &candidate_route, &session, preview)
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let candidate = prepared["commit"].as_str().unwrap();
    assert_ne!(head, candidate);
    assert_eq!(
        h.json(&candidate_route, &session).await["candidate"]["promotion"],
        "pull_blocked"
    );
    std::fs::write(root.path().join("allow-confirm"), []).unwrap();
    timeout(Duration::from_secs(75), async {
        loop {
            let state = h.json(&candidate_route, &session).await["candidate"]["promotion"].clone();
            if state == "ready" {
                break;
            }
            assert!(
                matches!(state.as_str(), Some("pull_blocked" | "checks_pending")),
                "{state}"
            );
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .expect("external runner did not qualify the candidate");
    assert_eq!(required_check(&h, &session).await["state"], "success");
    let history = h
        .json(&format!("{SETTINGS}/{connection}/runs"), &session)
        .await;
    let runs = history.as_array().unwrap();
    assert_eq!(runs.len(), 2);
    for oid in [head.as_str(), candidate] {
        let run = runs.iter().find(|run| run["oid"] == oid).unwrap();
        assert_eq!(run["conclusion"], "success");
        assert!(Uuid::parse_str(run["build"].as_str().unwrap()).is_ok());
    }
    let version = h.json(PULL, &session).await["version"].clone();
    h.write(
        Method::POST,
        &format!("{PULL}/merge"),
        &session,
        json!({
            "request_id": Uuid::now_v7(), "method": "merge_commit", "version": version,
            "base_oid": base, "head_oid": head, "tested_candidate_oid": candidate,
        }),
    )
    .await
    .error_for_status()
    .unwrap();
    assert_eq!(
        repo.ref_oid("refs/heads/main").await.unwrap().as_deref(),
        Some(candidate)
    );
    provider.kill().await.unwrap();
    h.close().await;
    poller.await.unwrap().unwrap();
}
