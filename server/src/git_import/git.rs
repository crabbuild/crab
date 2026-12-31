use super::ImportError;
use std::{collections::BTreeMap, io, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
};
use tokio_util::sync::CancellationToken;
const GIT_COMMAND_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const MAX_GIT_OUTPUT_BYTES: usize = 32 * 1024 * 1024;
const MAX_PUSH_ATTEMPTS: usize = 3;
const PUSH_RETRY_DELAY: Duration = Duration::from_secs(2);

pub(super) async fn mirror_size(path: &Path) -> Result<u64, ImportError> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || directory_size(&path))
        .await
        .map_err(|error| ImportError::Io(io::Error::other(error)))?
        .map_err(ImportError::Io)
}

fn directory_size(path: &Path) -> io::Result<u64> {
    let metadata = std::fs::symlink_metadata(path)?;
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Git mirror contains a symbolic link",
        ));
    }
    if file_type.is_file() {
        return Ok(metadata.len());
    }
    if !file_type.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Git mirror contains a special file",
        ));
    }
    std::fs::read_dir(path)?.try_fold(0_u64, |total, entry| {
        let size = directory_size(&entry?.path())?;
        total
            .checked_add(size)
            .ok_or_else(|| io::Error::other("Git mirror size overflowed"))
    })
}

pub(super) async fn push_mirror(
    mirror: &Path,
    destination: &str,
    internal_key: &str,
    cancellation: &CancellationToken,
) -> Result<(), ImportError> {
    let mut attempt = 0;
    loop {
        let mut push = Command::new("git");
        push.current_dir(mirror)
            .args(["push", "--quiet", "--atomic"])
            .arg(destination)
            .arg("refs/*:refs/*");
        configure_git(&mut push, None, Some(internal_key));
        match run_git(push, cancellation, Some(internal_key), None).await {
            Ok(_) => return Ok(()),
            Err(error)
                if matches!(&error, ImportError::Git(_)) && attempt + 1 < MAX_PUSH_ATTEMPTS =>
            {
                attempt += 1;
                tracing::warn!(
                    attempt,
                    max_attempts = MAX_PUSH_ATTEMPTS,
                    error = ?error,
                    "Git import publication failed; retrying"
                );
                let delay = PUSH_RETRY_DELAY
                    .checked_mul(attempt as u32)
                    .unwrap_or(PUSH_RETRY_DELAY);
                tokio::select! {
                    () = cancellation.cancelled() => return Err(ImportError::Cancelled),
                    () = tokio::time::sleep(delay) => {}
                }
            }
            Err(error) => return Err(error),
        }
    }
}

pub(super) async fn mirror_refs(
    path: &Path,
    cancellation: &CancellationToken,
) -> Result<BTreeMap<String, String>, ImportError> {
    let mut refs = Command::new("git");
    refs.current_dir(path)
        .args(["for-each-ref", "--format=%(refname)%09%(objectname)"]);
    configure_git(&mut refs, None, None);
    let output = run_git(refs, cancellation, None, None).await?;
    let mut refs = BTreeMap::new();
    for line in output.lines() {
        let (name, oid) = line
            .split_once('\t')
            .ok_or_else(|| ImportError::Git("Invalid Git ref metadata".into()))?;
        crab_git::validate_push_refname(name).map_err(|_| {
            ImportError::Git("The Git source contains an unsupported ref name".into())
        })?;
        gix_hash::ObjectId::from_hex(oid.as_bytes()).map_err(|_| {
            ImportError::Git("The Git source contains an invalid ref target".into())
        })?;
        if refs.insert(name.to_owned(), oid.to_owned()).is_some() {
            return Err(ImportError::Git(
                "The Git source advertised a duplicate ref".into(),
            ));
        }
    }
    Ok(refs)
}

pub(super) async fn mirror_peeled(
    path: &Path,
    cancel: &CancellationToken,
) -> Result<BTreeMap<String, gix_hash::ObjectId>, ImportError> {
    let mut command = Command::new("git");
    command
        .current_dir(path)
        .args(["show-ref", "--dereference"]);
    configure_git(&mut command, None, None);
    let output = run_git(command, cancel, None, None).await?;
    let mut peeled = BTreeMap::new();
    for line in output.lines() {
        let (oid, name) = line
            .split_once(' ')
            .ok_or_else(|| ImportError::Git("Invalid tag metadata".into()))?;
        if let Some(name) = name.strip_suffix("^{}") {
            let oid = gix_hash::ObjectId::from_hex(oid.as_bytes())
                .map_err(|_| ImportError::Git("Invalid peeled tag target".into()))?;
            peeled.insert(name.to_owned(), oid);
        }
    }
    Ok(peeled)
}

pub(super) async fn fetch_snapshot(
    path: &Path,
    source: &str,
    snapshot: &super::native::Discovered,
    token: Option<&str>,
    key: Option<&str>,
    cancel: &CancellationToken,
) -> Result<(), ImportError> {
    let mut init = Command::new("git");
    init.args(["init", "--bare", "--quiet"]).arg(path);
    configure_git(&mut init, None, None);
    run_git(init, cancel, None, None).await?;
    // --stdin keeps the bounded snapshot independent of OS argv limits.
    // Saved OIDs still pass the current source capture's visibility admission.
    let mut fetch = Command::new("git");
    fetch
        .current_dir(path)
        .args([
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            "--stdin",
            "--",
        ])
        .arg(source);
    configure_git(&mut fetch, token, key);
    let wants = snapshot
        .refs
        .values()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .map(|oid| format!("{oid}\n"))
        .collect::<String>();
    run_git(fetch, cancel, key.or(token), Some(wants.into_bytes())).await?;
    let mut update = Command::new("git");
    update.current_dir(path).args(["update-ref", "--stdin"]);
    configure_git(&mut update, None, None);
    let edits = snapshot
        .refs
        .iter()
        .map(|(name, oid)| format!("create {name} {oid}\n"))
        .collect::<String>();
    run_git(update, cancel, None, Some(edits.into_bytes())).await?;
    let mut head = Command::new("git");
    head.current_dir(path).args([
        "symbolic-ref",
        "HEAD",
        &format!("refs/heads/{}", snapshot.head),
    ]);
    configure_git(&mut head, None, None);
    run_git(head, cancel, None, None).await?;
    if mirror_refs(path, cancel).await? != snapshot.refs
        || mirror_peeled(path, cancel).await? != snapshot.peeled
    {
        return Err(ImportError::SourceChanged);
    }
    Ok(())
}

pub(super) async fn default_branch(
    path: &Path,
    refs: &BTreeMap<String, String>,
    cancellation: &CancellationToken,
) -> Result<String, ImportError> {
    let mut symbolic = Command::new("git");
    symbolic.current_dir(path).args(["symbolic-ref", "HEAD"]);
    configure_git(&mut symbolic, None, None);
    match run_git(symbolic, cancellation, None, None).await {
        Ok(head) => {
            let head = head.trim_end_matches('\n');
            if let Some(branch) = head.strip_prefix("refs/heads/")
                && refs.contains_key(head)
                && valid_branch(branch)
            {
                return Ok(branch.to_owned());
            }
        }
        Err(ImportError::Git(_)) => {}
        Err(error) => return Err(error),
    }

    ["main", "master"]
        .into_iter()
        .find(|branch| refs.contains_key(&format!("refs/heads/{branch}")))
        .or_else(|| {
            refs.keys()
                .filter_map(|name| name.strip_prefix("refs/heads/"))
                .find(|name| valid_branch(name))
        })
        .map(str::to_owned)
        .ok_or(ImportError::Git("Git source has no branch".into()))
}

pub(super) fn configure_git(
    command: &mut Command,
    source_token: Option<&str>,
    internal_key: Option<&str>,
) {
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", empty_git_config())
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env("GIT_CONFIG_COUNT", "2")
        .env("GIT_CONFIG_KEY_0", "credential.helper")
        .env("GIT_CONFIG_VALUE_0", "")
        .env("GIT_CONFIG_KEY_1", "http.followRedirects")
        .env("GIT_CONFIG_VALUE_1", "false");
    if let Some(token) = source_token {
        command
            .env("GIT_CONFIG_COUNT", "3")
            .env("GIT_CONFIG_KEY_2", "http.extraHeader")
            .env(
                "GIT_CONFIG_VALUE_2",
                format!("Authorization: Bearer {token}"),
            );
    }
    if let Some(key) = internal_key {
        command
            .env("GIT_CONFIG_COUNT", "4")
            .env("GIT_CONFIG_KEY_2", "http.extraHeader")
            .env(
                "GIT_CONFIG_VALUE_2",
                format!("X-Crab-Internal-Import: {key}"),
            )
            .env("GIT_CONFIG_KEY_3", "http.proxy")
            .env("GIT_CONFIG_VALUE_3", "");
    }
}

fn empty_git_config() -> &'static str {
    if cfg!(windows) { "NUL" } else { "/dev/null" }
}

pub(super) async fn run_git(
    mut command: Command,
    cancellation: &CancellationToken,
    secret: Option<&str>,
    input: Option<Vec<u8>>,
) -> Result<String, ImportError> {
    command
        .kill_on_drop(true)
        .env_remove("GIT_TRACE")
        .env_remove("GIT_TRACE_CURL")
        .env_remove("GIT_CURL_VERBOSE")
        .env_remove("GIT_TRACE_PACKET")
        .env("LC_ALL", "C")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command.spawn().map_err(ImportError::Io)?;
    let stdin = child.stdin.take();
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ImportError::Io(io::Error::other("git stdout was not piped for import")))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| ImportError::Io(io::Error::other("git stderr was not piped for import")))?;
    let outcome = tokio::select! {
        result = tokio::time::timeout(GIT_COMMAND_TIMEOUT, async {
            let write_input = async {
                if let Some(input) = input {
                    let mut stdin = stdin.ok_or_else(|| GitOutputError::Io(io::Error::other("git stdin was not piped for import")))?;
                    stdin.write_all(&input).await.map_err(GitOutputError::Io)?;
                    stdin.shutdown().await.map_err(GitOutputError::Io)?;
                }
                Ok::<_, GitOutputError>(())
            };
            let (stdout, stderr, ()) = tokio::try_join!(
                read_git_output(stdout), read_git_output(stderr), write_input,
            )?;
            let status = child.wait().await.map_err(GitOutputError::Io)?;
            Ok::<_, GitOutputError>((status, stdout, stderr))
        }) => {
            match result {
                Ok(Ok(output)) => Ok(output),
                Ok(Err(GitOutputError::Limit)) => {
                    Err(ImportError::Git("Git command output exceeded the import limit".into()))
                }
                Ok(Err(GitOutputError::Io(error))) => Err(ImportError::Io(error)),
                Err(_) => Err(ImportError::Timeout),
            }
        }
        () = cancellation.cancelled() => Err(ImportError::Cancelled),
    };
    let (status, stdout, stderr) = match outcome {
        Ok(output) => output,
        Err(error) => {
            // Cancellation and bounded I/O failures still own the child. Drain
            // its exit before the source grant and staging directory can retire.
            if let Err(cleanup) = child.kill().await {
                tracing::warn!(%cleanup, "import Git child cleanup failed");
            }
            if let Err(cleanup) = child.wait().await {
                tracing::warn!(%cleanup, "import Git child drain failed");
            }
            return Err(error);
        }
    };
    if !status.success() {
        let mut detail = String::from_utf8_lossy(&stderr).trim().to_owned();
        if let Some(secret) = secret.filter(|secret| !secret.is_empty()) {
            detail = detail.replace(secret, "[redacted]");
        }
        if detail.is_empty() {
            detail = "git exited unsuccessfully".into();
        }
        detail.truncate(detail.floor_char_boundary(512));
        return Err(ImportError::Git(detail));
    }
    String::from_utf8(stdout)
        .map_err(|_| ImportError::Git("The Git source returned non-UTF-8 metadata".into()))
}

#[derive(Debug)]
enum GitOutputError {
    Io(io::Error),
    Limit,
}

async fn read_git_output<R>(mut reader: R) -> Result<Vec<u8>, GitOutputError>
where
    R: AsyncRead + Unpin,
{
    let mut output = Vec::new();
    let mut buffer = [0_u8; 8 * 1024];
    loop {
        let read = reader.read(&mut buffer).await.map_err(GitOutputError::Io)?;
        if read == 0 {
            return Ok(output);
        }
        if output.len().saturating_add(read) > MAX_GIT_OUTPUT_BYTES {
            return Err(GitOutputError::Limit);
        }
        output.extend_from_slice(&buffer[..read]);
    }
}

fn valid_branch(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with("refs/")
        && crab_git::validate_push_refname(&format!("refs/heads/{value}")).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::git::success;

    #[tokio::test]
    async fn exact_snapshot_fetch_restores_saved_full_and_default_only_names_after_ref_drift() {
        let owned = tempfile::tempdir().unwrap();
        let source = owned.path().join("source");
        std::fs::create_dir(&source).unwrap();
        success(&source, &["init", "--initial-branch=main", "."]).await;
        std::fs::write(source.join("one"), "Original bytes\n").unwrap();
        success(&source, &["add", "one"]).await;
        success(&source, &["commit", "-m", "Original snapshot"]).await;
        success(&source, &["branch", "deleted-later"]).await;
        success(&source, &["update-ref", "refs/notes/commits", "HEAD"]).await;
        success(&source, &["tag", "-a", "release", "-m", "Original tag"]).await;
        let cancel = CancellationToken::new();
        let git = source.join(".git");
        let full = super::super::native::Discovered {
            head: "main".into(),
            refs: mirror_refs(&git, &cancel).await.unwrap(),
            peeled: mirror_peeled(&git, &cancel).await.unwrap(),
        };
        std::fs::write(source.join("one"), "Later source state\n").unwrap();
        success(&source, &["add", "one"]).await;
        success(&source, &["commit", "-m", "Advance upstream"]).await;
        success(&source, &["branch", "-D", "deleted-later"]).await;
        success(&source, &["tag", "-f", "-a", "release", "-m", "Moved tag"]).await;
        success(&source, &["checkout", "-b", "new-default"]).await;
        for default_only in [false, true] {
            let snapshot = super::super::native::Discovered {
                head: full.head.clone(),
                refs: full
                    .refs
                    .iter()
                    .filter(|(name, _)| !default_only || *name == "refs/heads/main")
                    .map(|(name, oid)| (name.clone(), oid.clone()))
                    .collect(),
                peeled: if default_only {
                    BTreeMap::new()
                } else {
                    full.peeled.clone()
                },
            };
            let destination = owned.path().join(if default_only {
                "default.git"
            } else {
                "full.git"
            });
            // Local stock Git isolates exact-fetch/ref installation semantics;
            // the HTTP fork fixture separately proves current capture authority.
            fetch_snapshot(
                &destination,
                source.to_str().unwrap(),
                &snapshot,
                None,
                None,
                &cancel,
            )
            .await
            .unwrap();
            assert_eq!(
                mirror_refs(&destination, &cancel).await.unwrap(),
                snapshot.refs
            );
            assert_eq!(
                mirror_peeled(&destination, &cancel).await.unwrap(),
                snapshot.peeled
            );
            assert_eq!(
                default_branch(&destination, &snapshot.refs, &cancel)
                    .await
                    .unwrap(),
                "main"
            );
            success(&destination, &["fsck", "--full", "--strict"]).await;
        }
    }
}
