use super::*;
use std::ffi::OsStr;

#[cfg(unix)]
#[test]
fn structured_failures_preserve_semantic_error_details_instead_of_tracing_logs() {
    use std::os::unix::process::ExitStatusExt;
    let error = serde_json::json!({
        "code": "CRAB-E0020", "message": "captured output differs", "retryable": false,
        "details": { "path": "model.bin" }, "source_chain": [{ "message": "verified cause" }],
    });
    for status in [0, 4] {
        let output = Output {
            status: ExitStatus::from_raw(status << 8),
            stdout: serde_json::to_vec(&serde_json::json!({ "error": error })).unwrap(),
            stderr: b"structured tracing diagnostics".to_vec(),
        };
        let AgentError::Command {
            code,
            message,
            details,
            ..
        } = json_reply(output).unwrap_err()
        else {
            panic!("a CLI error envelope must never become success or tracing text");
        };
        assert_eq!(
            (code.as_str(), message.as_str(), &details),
            ("CRAB-E0020", "captured output differs", &error)
        );
    }
}

#[cfg(unix)]
#[test]
fn failed_processes_without_error_envelopes_preserve_diagnostics_and_never_return_data() {
    use std::os::unix::process::ExitStatusExt;
    for stdout in [Vec::new(), br#"{"data":{"partial":true}}"#.to_vec()] {
        let output = Output {
            status: ExitStatus::from_raw(2 << 8),
            stdout,
            stderr: b"startup failed".to_vec(),
        };
        assert!(
            matches!(json_reply(output), Err(AgentError::Cli { status: 2, stderr }) if stderr == "startup failed")
        );
    }
}

#[tokio::test]
async fn inspection_keeps_index_bytes_unchanged_after_a_metadata_change() {
    async fn git(root: &std::path::Path, args: &[&str]) -> Vec<u8> {
        let output = git_command()
            .expect("command")
            .args(args)
            .current_dir(root)
            .output()
            .await
            .expect("Git runs");
        assert!(output.status.success(), "{:?}", output);
        output.stdout
    }
    let directory = tempfile::tempdir().expect("repository");
    let root = directory.path();
    git(root, &["init", "--quiet"]).await;
    git(root, &["config", "user.name", "Fixture"]).await;
    git(root, &["config", "user.email", "test@example.invalid"]).await;
    git(root, &["config", "diff.autoRefreshIndex", "true"]).await;
    std::fs::write(root.join("file.txt"), "original\n").expect("file");
    git(root, &["add", "file.txt"]).await;
    git(
        root,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--quiet",
            "-m",
            "fixture",
        ],
    )
    .await;
    let before = std::fs::read(root.join(".git/index")).expect("index");
    // Same bytes with a different inode require a stat-cache refresh.
    std::fs::rename(root.join("file.txt"), root.join("previous.txt")).expect("replace");
    std::fs::write(root.join("file.txt"), "original\n").expect("replacement");
    let status = git(root, &["status", "--porcelain", "--", "file.txt"]).await;
    let diff = crate::git_hunks::diff_index_patch(root, Some("file.txt"), false)
        .await
        .expect("diff");
    assert_eq!(
        (
            status,
            diff,
            std::fs::read(root.join(".git/index")).expect("index")
        ),
        (Vec::new(), serde_json::json!({ "patch": "" }), before)
    );
}

#[tokio::test]
async fn git_commands_carry_scoped_storage_without_leaking_to_siblings() {
    let connection: crate::storage_auth::Connection = serde_json::from_value(serde_json::json!({
        "bucket": "fixture-bucket", "region": "us-east-1", "endpoint": "http://127.0.0.1:9",
        "credentials": { "provider": "s3", "access_key_id": "fixture-access", "secret_access_key": "fixture-secret", "session_token": null }
    })).expect("fixture connection");
    crate::storage_auth::scope(Some(connection), async {
        let command = git_command().expect("scoped command");
        let overrides = command
            .as_std()
            .get_envs()
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(
            (
                overrides.get(OsStr::new("AWS_ACCESS_KEY_ID")),
                overrides.get(OsStr::new("AWS_ENDPOINT_URL")),
                overrides.get(OsStr::new("AWS_SESSION_TOKEN"))
            ),
            (
                Some(&Some(OsStr::new("fixture-access"))),
                Some(&Some(OsStr::new("http://127.0.0.1:9"))),
                Some(&None)
            ),
        );
    })
    .await;
    let command = git_command().expect("unscoped command");
    assert!(
        !command
            .as_std()
            .get_envs()
            .any(|(name, _)| name == "AWS_ACCESS_KEY_ID")
    );
}

#[test]
fn credential_hosts_include_only_distinct_https_fetch_and_push_destinations() {
    let config = b"remote.origin.url\nhttps://HOST.example:443/org/one.git\0\
        remote.second.url\nhttps://host.example/org/two.git\0\
        remote.origin.pushurl\nhttps://host.example:8443/org/one.git\0\
        remote.ssh.url\ngit@forge.example:org/two.git\0\
        remote.auth.url\nhttps://user@other.example/org/three.git\0\
        remote.local.url\nhttp://localhost/org/test.git\0";
    assert_eq!(
        remote_hosts(config).into_iter().collect::<Vec<_>>(),
        ["host.example", "host.example:8443"]
    );
}
