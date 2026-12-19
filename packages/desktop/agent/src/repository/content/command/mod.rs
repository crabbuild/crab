use std::{
    io::Read,
    path::Path,
    process::Stdio,
    sync::mpsc,
    time::{Duration, Instant},
};

use crab_git::{batch::Checkout, process::OwnedChild};

use super::*;

pub(super) mod conversion;

const MAX_PATCH_BYTES: u64 = 8 * 1024 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(5 * 60);

pub(in crate::repository) async fn run(
    root: &Path,
    args: &[&str],
    scope: &ReadScope,
) -> Result<Vec<u8>> {
    checked_stdout(output(root, args, scope).await?)
}

fn checked_stdout(output: std::process::Output) -> Result<Vec<u8>> {
    if !output.status.success() {
        return Err(AgentError::Cli {
            status: output.status.code().unwrap_or(-1),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    Ok(output.stdout)
}

pub(crate) async fn output(
    root: &Path,
    args: &[&str],
    scope: &ReadScope,
) -> Result<std::process::Output> {
    let command = git_command(root, args)?;
    execute(command, scope, capture, None).await
}

fn git_command(root: &Path, args: &[&str]) -> Result<std::process::Command> {
    let mut command = crate::shellout::git_command()?.into_std();
    command
        .arg("--literal-pathspecs")
        .args(args)
        .current_dir(root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // A captured repository owns its physical Git paths. Ambient helper-relative
    // selectors must not redirect reads after changing the working directory.
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_SHALLOW_FILE",
        "GIT_GRAFT_FILE",
        "GIT_NAMESPACE",
        "GIT_PREFIX",
        "GIT_IMPLICIT_WORK_TREE",
        "GIT_CONFIG",
    ] {
        command.env_remove(name);
    }
    Ok(command)
}

// Populate only the captured object's LFS cache entry. Let the native reader
// verify it and publish through the same race checks as a local cache hit.
pub(super) async fn fetch_server_lfs(root: &Path, pointer: &[u8], scope: &ReadScope) -> Result<()> {
    let config = output(root, &["config", "--get-all", "remote.origin.url"], scope).await?;
    if config.status.code() == Some(1) {
        return Ok(());
    }
    let config = checked_stdout(config)?;
    let Ok(url) = std::str::from_utf8(&config) else {
        return Ok(());
    };
    let url = url.trim_end();
    if !url.ends_with(".git") || url.contains(['?', '#']) || url.chars().any(char::is_control) {
        return Ok(());
    }
    let Some(host) = crate::shellout::remote_host(url) else {
        return Ok(());
    };
    let mut command = git_command(root, &[])?;
    if !crate::shellout::configure_git_accounts(&mut command, [host].into()).await? {
        return Ok(());
    }
    // A pointer is bounded to 1 KiB. Never pass a worktree path
    // through Git LFS's glob parser or let checkout overwrite local edits.
    let (input, mut writer) = std::io::pipe()?;
    std::io::Write::write_all(&mut writer, pointer)?;
    drop(writer);
    command
        .stdin(input)
        .env("GIT_LFS_SKIP_SMUDGE", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "-c",
            &format!("lfs.url={url}/info/lfs"),
            "-c",
            &format!("remote.origin.lfsurl={url}/info/lfs"),
            "-c",
            "lfs.fetchinclude=",
            "-c",
            "lfs.fetchexclude=",
            "lfs",
            "smudge",
        ]);
    let result = execute(
        command,
        scope,
        |mut stdout| {
            std::io::copy(&mut stdout, &mut std::io::sink())?;
            Ok(Vec::new())
        },
        None,
    )
    .await?;
    if !result.status.success() {
        return Err(AgentError::Other(
            "Unable to download this Git LFS object. Check your connection and Crab Server access."
                .into(),
        ));
    }
    Ok(())
}

pub(super) fn file_entry(bytes: &[u8], index: bool) -> Result<(Option<String>, Option<String>)> {
    if bytes.is_empty() {
        return Ok((None, None));
    }
    let entries = bytes
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .collect::<Vec<_>>();
    if entries.len() != 1 {
        return Err(AgentError::Other(
            "Git selection requires one resolved file; resolve index conflicts first".into(),
        ));
    }
    let header = entries[0]
        .split(|byte| *byte == b'\t')
        .next()
        .ok_or_else(|| std::io::Error::other("invalid Git entry"))?;
    let fields = std::str::from_utf8(header)
        .map_err(std::io::Error::other)?
        .split(' ')
        .collect::<Vec<_>>();
    if fields.len() != 3 || (index && fields[2] != "0") {
        return Err(AgentError::Other(
            "Git selection requires a resolved entry".into(),
        ));
    }
    Ok((
        Some(fields[0].into()),
        Some(fields[if index { 1 } else { 2 }].into()),
    ))
}

pub(super) fn file_entry_at(
    entries: &[u8],
    path: &str,
    index: bool,
) -> Result<(Option<String>, Option<String>)> {
    let matching = entries
        .split_inclusive(|byte| *byte == 0)
        .filter(|record| {
            record
                .splitn(2, |byte| *byte == b'\t')
                .nth(1)
                .and_then(|name| name.strip_suffix(&[0]))
                == Some(path.as_bytes())
        })
        .flatten()
        .copied()
        .collect::<Vec<_>>();
    file_entry(&matching, index)
}

pub(super) async fn blob(
    root: &Path,
    oid: &str,
    start: u64,
    length: usize,
    size: u64,
    scope: &ReadScope,
) -> Result<Bytes> {
    if start > size || length as u64 > size - start {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Git range exceeds captured size",
        )
        .into());
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length)
        .map_err(std::io::Error::other)?;
    copy_range(root, oid, size, start..start + length as u64, bytes, scope)
        .await
        .map(Bytes::from)
}

pub(super) async fn copy_range<W: std::io::Write + Send + 'static>(
    root: &Path,
    oid: &str,
    size: u64,
    range: std::ops::Range<u64>,
    output: W,
    scope: &ReadScope,
) -> Result<W> {
    if range.start > range.end || range.end > size {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Git range exceeds captured size",
        )
        .into());
    }
    let output = RangeOutput {
        skip: range.start,
        remaining: range.end - range.start,
        output,
    };
    read_blob(root, oid, size, output, Checkout::default(), scope)
        .await
        .map(|output| output.output)
}

async fn read_blob<W: std::io::Write + Send + 'static>(
    root: &Path,
    oid: &str,
    size: u64,
    mut output: W,
    checkout: Checkout,
    scope: &ReadScope,
) -> Result<W> {
    let objects = git_path(root, "objects", scope).await?;
    for fetched in [false, true] {
        let objects = objects.clone();
        let captured_oid = oid.to_owned();
        let (found, next) = blocking(scope, move |cancelled| {
            let found = crab_git::batch::copy_local_checkout(
                &objects,
                &captured_oid,
                size,
                &mut output,
                checkout,
                super::git_capture::scratch,
                cancelled,
            )?;
            std::io::Write::flush(&mut output)?;
            Ok((found, output))
        })
        .await?;
        output = next;
        if found {
            return Ok(output);
        }
        if !fetched {
            resolve_blob(root, oid, scope).await?;
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "Git object is unavailable after resolution",
    )
    .into())
}

pub(super) async fn capture_blob(
    root: &Path,
    oid: &str,
    size: u64,
    scratch: crab_git::incoming_pack::ScratchSpace,
    scope: &ReadScope,
) -> Result<crab_git::batch::CapturedBlob> {
    let objects = git_path(root, "objects", scope).await?;
    for fetched in [false, true] {
        let objects = objects.clone();
        let oid_copy = oid.to_owned();
        let scratch = scratch.clone();
        let captured = blocking(scope, move |cancelled| {
            crab_git::batch::capture_blob(&objects, &oid_copy, size, &scratch, cancelled)
        })
        .await?;
        if let Some(captured) = captured {
            return Ok(captured);
        }
        if !fetched {
            resolve_blob(root, oid, scope).await?;
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "Git object is unavailable after resolution",
    )
    .into())
}

async fn resolve_blob(root: &Path, oid: &str, scope: &ReadScope) -> Result<()> {
    // Native Git owns promisor transport and scoped credentials. It resolves
    // absence without decoding a body; found bytes always use the bounded reader.
    run(
        root,
        &["--no-replace-objects", "cat-file", "-e", oid],
        scope,
    )
    .await
    .map(drop)
}

pub(super) async fn blocking<T: Send + 'static>(
    scope: &ReadScope,
    copy: impl FnOnce(&dyn Fn() -> bool) -> std::io::Result<T> + Send + 'static,
) -> Result<T> {
    let cancellation = scope.clone();
    let copied = tokio::task::spawn_blocking(move || {
        let deadline = Instant::now() + READ_TIMEOUT;
        let timed_out = std::cell::Cell::new(false);
        let cancelled = || {
            if cancellation.check().is_err() {
                return true;
            }
            if Instant::now() >= deadline {
                timed_out.set(true);
                return true;
            }
            false
        };
        let copied = copy(&cancelled).map_err(AgentError::from);
        if timed_out.get() {
            return Err(
                std::io::Error::new(std::io::ErrorKind::TimedOut, "Git read timed out").into(),
            );
        }
        copied
    })
    .await
    .map_err(std::io::Error::other)?;
    // Keep physical workers and anonymous files joined through cancellation.
    finish_io(scope, copied)
}

struct RangeOutput<W> {
    skip: u64,
    remaining: u64,
    output: W,
}

impl<W: std::io::Write> std::io::Write for RangeOutput<W> {
    fn write(&mut self, input: &[u8]) -> std::io::Result<usize> {
        let skipped = self.skip.min(input.len() as u64) as usize;
        self.skip -= skipped as u64;
        let count = self.remaining.min((input.len() - skipped) as u64) as usize;
        self.output.write_all(&input[skipped..skipped + count])?;
        self.remaining -= count as u64;
        Ok(input.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.output.flush()
    }
}

pub(super) async fn blob_size(root: &Path, oid: &str, scope: &ReadScope) -> Result<u64> {
    String::from_utf8(
        run(
            root,
            &["--no-replace-objects", "cat-file", "-s", oid],
            scope,
        )
        .await?,
    )?
    .trim()
    .parse()
    .map_err(|error| std::io::Error::other(error).into())
}

pub(super) async fn copy_blob(
    root: &Path,
    oid: &str,
    size: u64,
    output: impl std::io::Write + Send + 'static,
    scope: &ReadScope,
) -> Result<()> {
    read_blob(root, oid, size, output, Checkout::default(), scope)
        .await
        .map(drop)
}

pub(super) async fn git_path(root: &Path, name: &str, scope: &ReadScope) -> Result<PathBuf> {
    let source = run(
        root,
        &["rev-parse", "--path-format=absolute", "--git-path", name],
        scope,
    )
    .await?;
    let source = source.strip_suffix(b"\n").unwrap_or(&source);
    let source = source.strip_suffix(b"\r").unwrap_or(source);
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(PathBuf::from(std::ffi::OsString::from_vec(source.to_vec())))
    }
    #[cfg(not(unix))]
    {
        Ok(PathBuf::from(
            std::str::from_utf8(source).map_err(std::io::Error::other)?,
        ))
    }
}

async fn execute(
    command: std::process::Command,
    scope: &ReadScope,
    read_stdout: impl FnOnce(std::process::ChildStdout) -> std::io::Result<Vec<u8>> + Send + 'static,
    mut progress: Option<Box<dyn FnMut() -> Result<()> + Send>>,
) -> Result<std::process::Output> {
    scope.check()?;
    let scope = scope.clone();
    // Keep the blocking owner joined through cancellation. Its pipe workers
    // cannot outlive the retained repository/source or a failed comparison.
    tokio::task::spawn_blocking(move || {
        scope.check()?;
        let mut child = OwnedChild::spawn(command)?;
        std::thread::scope(|workers| {
            let result = communicate(workers, &mut child, &scope, read_stdout, &mut progress);
            if result.is_err() {
                child.stop()?;
            }
            finish_io(&scope, result)
        })
    })
    .await
    .map_err(std::io::Error::other)?
}

fn finish_io<T>(scope: &ReadScope, result: Result<T>) -> Result<T> {
    // File and pipe verifiers can observe cancellation before their owner.
    // Callers retain joined I/O through delivery; checksum and I/O failures
    // must keep their identity even when cancellation also arrived.
    let interrupted = matches!(&result, Err(AgentError::Io(error)) if error.kind() == std::io::ErrorKind::Interrupted)
        && scope.cancelled_read();
    if result.is_ok() || interrupted {
        scope.check()?;
    }
    result
}

fn communicate<'a>(
    workers: &'a std::thread::Scope<'a, '_>,
    child: &mut OwnedChild,
    scope: &ReadScope,
    read_stdout: impl FnOnce(std::process::ChildStdout) -> std::io::Result<Vec<u8>> + Send + 'a,
    progress: &mut Option<Box<dyn FnMut() -> Result<()> + Send>>,
) -> Result<std::process::Output> {
    let stdout = child
        .take_stdout()
        .ok_or_else(|| std::io::Error::other("Git stdout unavailable"))?;
    let stderr = child
        .take_stderr()
        .ok_or_else(|| std::io::Error::other("Git stderr unavailable"))?;
    let (sender, receiver) = mpsc::channel();
    {
        let sender = sender.clone();
        std::thread::Builder::new().spawn_scoped(workers, move || {
            let _ = sender.send((true, read_stdout(stdout)));
        })?;
    }
    {
        let sender = sender.clone();
        std::thread::Builder::new().spawn_scoped(workers, move || {
            let _ = sender.send((false, capture(stderr)));
        })?;
    }
    let mut stdout: Option<Vec<u8>> = None;
    let mut stderr: Option<Vec<u8>> = None;
    let mut status = None;
    let deadline = Instant::now() + READ_TIMEOUT;
    let mut reported = Instant::now();
    loop {
        scope.check()?;
        if reported.elapsed() >= Duration::from_millis(250) {
            if let Some(progress) = progress {
                progress()?;
            }
            reported = Instant::now();
        }
        if Instant::now() >= deadline {
            return Err(AgentError::Other("Git read timed out".into()));
        }
        if status.is_none() && child.has_exited()? {
            status = Some(child.stop()?);
        }
        if let Some(status) = status
            && stdout.is_some()
            && stderr.is_some()
        {
            if let Some(progress) = progress {
                progress()?;
            }
            return Ok(std::process::Output {
                status,
                stdout: stdout
                    .take()
                    .ok_or_else(|| std::io::Error::other("Git stdout unavailable"))?,
                stderr: stderr
                    .take()
                    .ok_or_else(|| std::io::Error::other("Git stderr unavailable"))?,
            });
        }
        match receiver.recv_timeout(Duration::from_millis(10)) {
            Ok((is_stdout, result)) => {
                if is_stdout {
                    stdout = Some(result?);
                } else {
                    stderr = Some(result?);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(AgentError::Other(
                    "Git pipe worker stopped before completion".into(),
                ));
            }
        }
    }
}

fn capture(mut pipe: impl Read) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    (&mut pipe)
        .take(MAX_PATCH_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PATCH_BYTES {
        return Err(std::io::Error::other("Git read output exceeds 8 MiB"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn verifier_interruption_preserves_typed_cancellation() -> Result<()> {
        let scope = ReadScope::default();
        let reader = scope.clone();
        let stop = scope.clone();
        let command = git_command(Path::new(env!("CARGO_MANIFEST_DIR")), &["--version"])?;
        let read = move |_stdout| {
            // The observer runs after the owner's cancellation poll. Hold the
            // reader until that signal so interruption can arrive on its pipe
            // channel before the owner polls again.
            while !reader.cancellation_token().is_cancelled() {
                std::thread::sleep(Duration::from_millis(1));
            }
            reader
                .check()
                .map_err(|_| std::io::Error::from(std::io::ErrorKind::Interrupted))?;
            Ok(Vec::new())
        };
        let observer = move || {
            stop.cancel();
            Ok(())
        };
        let result = execute(command, &scope, read, Some(Box::new(observer))).await;
        let error = result
            .err()
            .ok_or_else(|| std::io::Error::other("expected cancellation"))?;
        assert!(error.is_cancelled(), "{error}");
        Ok(())
    }
}
