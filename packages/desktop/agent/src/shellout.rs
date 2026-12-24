//! Streaming wrapper around the `crab` CLI.
//!
//! Every write-side verb (`clone`, `add`, `push`, `hydrate`,
//! `dehydrate`) is routed through here. We spawn a detached child,
//! stream stdout+stderr line-by-line as JSON-RPC notifications, and
//! resolve with the final exit status.
//!
//! Progress lines: the `crab` CLI already emits structured
//! `indicatif` progress. We treat each line as an opaque string — the
//! desktop UI can render it verbatim or parse out percentages with a
//! regex. Keeping the agent dumb here avoids coupling desktop to the
//! exact progress format.

use std::io;
use std::process::{ExitStatus, Output, Stdio};
use std::sync::Arc;

use crab_auth::token_cache::ServerLogins;
use serde::Serialize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout, Command};
use tracing::{debug, warn};

use crate::{AgentError, Result, SharedStdout, notify};

pub(crate) fn git_command() -> Result<Command> {
    let mut command = Command::new("git");
    // The agent owns stdin for NDJSON. Git must never inherit that pipe;
    // commands that consume data supply their own stdin explicitly.
    command.stdin(Stdio::null());
    // Git 2.50 diff refreshes the index without checking optional locks.
    // Inspection must not compete with staging; explicit mutations retain
    // their mandatory locks.
    command
        .args(["-c", "diff.autoRefreshIndex=false"])
        .env("GIT_OPTIONAL_LOCKS", "0");
    // Status and diff can invoke clean filters too. Every Git child needs the
    // selected repository's credentials, without changing the process environment.
    crate::storage_auth::configure_command(&mut command)?;
    Ok(command)
}

pub(crate) fn remote_host(value: &str) -> Option<String> {
    let url = url::Url::parse(value).ok()?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = &url[url::Position::BeforeHost..url::Position::AfterPort];
    host.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b))
        .then(|| host.to_owned())
}

fn remote_hosts(config: &[u8]) -> std::collections::BTreeSet<String> {
    String::from_utf8_lossy(config)
        .split('\0')
        .filter_map(|entry| remote_host(entry.split_once('\n')?.1))
        .collect()
}

pub(crate) async fn signed_in(url: &str) -> Result<bool> {
    let Some(host) = remote_host(url) else {
        return Ok(false);
    };
    tokio::task::spawn_blocking(move || -> Result<bool> {
        Ok(ServerLogins::open()?.snapshot()?.contains_key(&host))
    })
    .await
    .map_err(io::Error::other)?
}

// Scope helpers to this Git child and exact HTTPS hosts. An empty helper
// resets inherited helpers so Git never saves the CLI token elsewhere.
pub(crate) async fn git_network_command(work_dir: &std::path::Path) -> Result<Command> {
    let mut command = git_command()?;
    let config = git_command()?
        .args([
            "config",
            "--null",
            "--get-regexp",
            r"^remote\..*\.(url|pushurl)$",
        ])
        .current_dir(work_dir)
        .output()
        .await?;
    if !matches!(config.status.code(), Some(0 | 1)) {
        return Err(AgentError::Cli {
            status: config.status.code().unwrap_or(-1),
            stderr: String::from_utf8_lossy(&config.stderr).into_owned(),
        });
    }
    configure_git_accounts(command.as_std_mut(), remote_hosts(&config.stdout)).await?;
    Ok(command)
}

pub(crate) async fn configure_git_accounts(
    command: &mut std::process::Command,
    hosts: std::collections::BTreeSet<String>,
) -> Result<bool> {
    if hosts.is_empty() {
        return Ok(false);
    }
    let accounts = tokio::task::spawn_blocking(move || -> Result<Vec<_>> {
        let accounts = ServerLogins::open()?.snapshot()?;
        Ok(accounts
            .into_iter()
            .filter(|(host, _)| hosts.contains(host))
            .map(|(host, login)| (host, login.generation))
            .collect())
    })
    .await
    .map_err(io::Error::other)??;
    if accounts.is_empty() {
        return Ok(false);
    }
    let bin = resolve_crab_bin();
    let executable = bin
        .to_str()
        .filter(|s| !s.contains(['\n', '\r']))
        .ok_or_else(|| AgentError::Other("Git requires a UTF-8 Crab executable path".into()))?;
    #[cfg(windows)]
    let executable = executable.replace('\\', "/");
    let executable = executable.replace('\'', "'\"'\"'");
    for (host, generation) in accounts {
        let key = format!("credential.https://{host}.helper");
        let helper = format!(
            "!'{executable}' auth git-credential --hostname '{host}' --generation {generation}"
        );
        command
            .arg("-c")
            .arg(format!("{key}="))
            .arg("-c")
            .arg(format!("{key}={helper}"))
            .arg("-c")
            .arg(format!("http.https://{host}.followRedirects=false"));
    }
    Ok(true)
}

pub(crate) async fn piped<T>(
    command: &mut Command,
    exchange: impl AsyncFnOnce(Option<ChildStdin>, ChildStdout) -> Result<T>,
) -> Result<(ExitStatus, Result<T>, Vec<u8>)> {
    command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn()?;
    let input = child.stdin.take();
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("Command stdout unavailable"))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("Command stderr unavailable"))?;
    let (status, (result, bytes)) = {
        let wait = child.wait();
        let drain = async {
            let errors = async {
                let mut bytes = Vec::new();
                stderr.read_to_end(&mut bytes).await?;
                Ok::<_, io::Error>(bytes)
            };
            let (result, bytes) = tokio::join!(exchange(input, stdout), errors);
            Ok::<_, io::Error>((result, bytes?))
        };
        tokio::pin!(wait, drain);
        tokio::select! {
            result = &mut drain => (wait.await?, result?),
            status = &mut wait => (status?, tokio::time::timeout(std::time::Duration::from_secs(5), drain).await.map_err(io::Error::other)??),
        }
    };
    Ok((status, result, bytes))
}

pub fn command() -> Result<Command> {
    let mut command = Command::new(resolve_crab_bin());
    crate::storage_auth::configure_command(&mut command)?;
    Ok(command)
}

pub async fn run_json(
    cwd: Option<&std::path::Path>,
    args: &[&str],
    env_vars: &[(String, String)],
) -> Result<serde_json::Value> {
    let mut command = self::command()?;
    command
        .args(args)
        .envs(env_vars.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::null())
        .kill_on_drop(true);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let output = command.output().await?;
    json_reply(output)
}

fn json_reply(output: Output) -> Result<serde_json::Value> {
    let failed = || AgentError::Cli {
        status: output.status.code().unwrap_or(-1),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    };
    let mut envelope: serde_json::Value = match serde_json::from_slice(&output.stdout) {
        Ok(envelope) => envelope,
        // Argument parsing, startup and signals can end a process before it
        // emits JSON. Semantic CLI failures use its error envelope, not logs.
        Err(_) if !output.status.success() => return Err(failed()),
        Err(error) => return Err(error.into()),
    };
    if let Some(error) = envelope.get_mut("error") {
        return Err(command_error(
            output.status.code().unwrap_or(-1),
            error.take(),
        ));
    }
    if !output.status.success() {
        return Err(failed());
    }
    envelope
        .get_mut("data")
        .map(serde_json::Value::take)
        .ok_or_else(|| AgentError::Other("Crab returned no structured response data".into()))
}

pub(crate) fn command_error(status: i32, error: serde_json::Value) -> AgentError {
    match (error["code"].as_str(), error["message"].as_str()) {
        (Some(code), Some(message)) => AgentError::Command {
            status,
            code: code.into(),
            message: message.into(),
            details: error,
        },
        _ => AgentError::Other("Crab returned an invalid structured error".into()),
    }
}

pub async fn run_structured(
    op: &str,
    job_id: &str,
    cwd: &std::path::Path,
    args: &[String],
    event_method: &str,
    out: SharedStdout,
    cancel: Option<tokio_util::sync::WaitForCancellationFutureOwned>,
) -> Result<serde_json::Value> {
    let mut command = command()?;
    command
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = crab_git::process::OwnedChild::spawn(command.into_std())?;
    let stdout = child
        .take_stdout()
        .ok_or_else(|| AgentError::Other("Crab stdout unavailable".into()))?;
    let stdout = tokio::process::ChildStdout::from_std(stdout)?;
    let stderr = child
        .take_stderr()
        .map(tokio::process::ChildStderr::from_std)
        .transpose()?;
    let read = async {
        let mut lines = BufReader::new(stdout).lines();
        let mut terminal = None;
        while let Some(line) = lines.next_line().await? {
            let frame: serde_json::Value = serde_json::from_str(&line)?;
            let kind = frame["type"]
                .as_str()
                .ok_or_else(|| AgentError::Other("Crab JSONL frame has no type".into()))?;
            let data = &frame["data"];
            notify(
                &out,
                event_method,
                serde_json::json!({ "job_id": job_id, "event": kind, "schema": frame["schema"], "data": data }),
            )
            .await?;
            if kind == "result" && !data.is_null() {
                terminal = Some(data.clone());
            }
        }
        Ok::<_, AgentError>(terminal)
    };
    let wait = async {
        let cancellation = async {
            match cancel {
                Some(cancel) => cancel.await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::pin!(cancellation);
        let mut cancelled = false;
        loop {
            // Retain the process identity until tree cleanup and reaping.
            // SIGTERM lets the workflow supervisor stop its own child groups;
            // Windows uses the shared owner's job-object termination instead.
            if child.has_exited()? {
                return Ok::<_, AgentError>((child.stop()?, cancelled));
            }
            tokio::select! {
                _ = &mut cancellation, if !cancelled => { child.request_shutdown()?; cancelled = true; }
                _ = tokio::time::sleep(std::time::Duration::from_millis(10)) => {}
            }
        }
    };
    let ((status, cancelled), result, stderr) = tokio::try_join!(wait, read, async {
        Ok::<_, AgentError>(pump_stream(op, job_id, Stream::Stderr, stderr, Arc::clone(&out)).await)
    },)?;
    let code = status.code().unwrap_or(-1);
    notify(
        &out,
        "progress/complete",
        CompletionEvent {
            op,
            job_id,
            status: code,
        },
    )
    .await?;
    if cancelled {
        return Err(AgentError::OpCancelled {
            op_id: job_id.into(),
        });
    }
    if !status.success() {
        return Err(AgentError::Cli {
            status: code,
            stderr,
        });
    }
    result.ok_or_else(|| AgentError::Other("Crab exited without a terminal result".into()))
}

/// Which stream a progress line came from. Surfaced to the UI so
/// it can colour stderr differently (most crab progress bars go
/// through stderr).
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Stream {
    Stdout,
    Stderr,
}

#[derive(Debug, Serialize)]
pub struct ProgressEvent<'a> {
    pub op: &'a str,
    pub job_id: &'a str,
    pub stream: Stream,
    pub line: String,
}

#[derive(Debug, Serialize)]
pub struct CompletionEvent<'a> {
    pub op: &'a str,
    pub job_id: &'a str,
    pub status: i32,
}

/// Run `crab <args>` in `cwd`, streaming every output line as a
/// `progress` notification tagged with `op` + `job_id`. Returns the
/// exit status on completion; a non-zero status is returned as
/// [`AgentError::Cli`] with the full captured stderr.
pub async fn run_streaming(
    op: &str,
    job_id: &str,
    cwd: Option<&std::path::Path>,
    args: &[&str],
    out: SharedStdout,
) -> Result<i32> {
    run_streaming_with_env(op, job_id, cwd, args, &[], out).await
}

/// Run `crab <args>` with additional environment variables injected.
/// Request-scoped provider credentials are applied by `command`; callers may
/// add operation-specific variables without modifying the agent environment.
pub async fn run_streaming_with_env(
    op: &str,
    job_id: &str,
    cwd: Option<&std::path::Path>,
    args: &[&str],
    env_vars: &[(&str, &str)],
    out: SharedStdout,
) -> Result<i32> {
    let bin = resolve_crab_bin();
    debug!(op, job_id, bin = %bin.display(), "spawning crab");

    let mut cmd = command()?;
    cmd.args(args);
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd.stdin(Stdio::null());
    cmd.kill_on_drop(true);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    for (key, value) in env_vars {
        cmd.env(key, value);
    }

    let mut child = cmd.spawn().map_err(AgentError::Io)?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let stdout_task = pump_stream(op, job_id, Stream::Stdout, stdout, Arc::clone(&out));
    let stderr_task = pump_stream(op, job_id, Stream::Stderr, stderr, Arc::clone(&out));

    let (status, captured_stderr, _) = tokio::join!(
        async { child.wait().await.map_err(AgentError::Io) },
        stderr_task,
        stdout_task,
    );
    let status = status?;
    let code = status.code().unwrap_or(-1);
    let stderr_text = captured_stderr;

    let _ = notify(
        &out,
        "progress/complete",
        CompletionEvent {
            op,
            job_id,
            status: code,
        },
    )
    .await;

    if !status.success() {
        return Err(AgentError::Cli {
            status: code,
            stderr: stderr_text,
        });
    }
    Ok(code)
}

async fn pump_stream<R: tokio::io::AsyncRead + Unpin + Send + 'static>(
    op: &str,
    job_id: &str,
    stream: Stream,
    reader: Option<R>,
    out: SharedStdout,
) -> String {
    let Some(reader) = reader else {
        return String::new();
    };
    let mut captured = String::new();
    let mut lines = BufReader::new(reader).lines();
    loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                if matches!(stream, Stream::Stderr) {
                    if !captured.is_empty() {
                        captured.push('\n');
                    }
                    captured.push_str(&line);
                }
                let event = ProgressEvent {
                    op,
                    job_id,
                    stream,
                    line,
                };
                if let Err(e) = notify(&out, "progress/line", event).await {
                    warn!(error = %e, "failed to emit progress line");
                    break;
                }
            }
            Ok(None) => break,
            Err(e) => {
                warn!(error = %e, "stream read error");
                break;
            }
        }
    }
    captured
}

/// Resolve the selected CLI, preferring the runtime shipped beside this agent.
pub fn resolve_crab_bin() -> std::path::PathBuf {
    if let Some(explicit) = std::env::var_os("CRAB_BIN") {
        return explicit.into();
    }
    let name = if cfg!(windows) { "crab.exe" } else { "crab" };
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(name);
        if sibling.is_file() {
            return sibling;
        }
    }
    name.into()
}

#[cfg(test)]
pub(crate) fn test_exit_status(code: u8) -> ExitStatus {
    // Unix stores an exit code in wait-status bits; Windows stores the code directly.
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        ExitStatus::from_raw(i32::from(code) << 8)
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::ExitStatusExt;
        ExitStatus::from_raw(u32::from(code))
    }
}

#[cfg(test)]
#[path = "shellout_tests.rs"]
mod tests;
