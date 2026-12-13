//! Post-fetch connectivity checker.
//!
//! Walks the commit graph from ref tips and verifies that every referenced
//! commit, tree, and blob exists in the local `.git/objects/` directory
//! (loose or packed). Uses Git's streaming object enumeration and the issue
//! taxonomy from [`crate::cmd::fsck`].

use std::collections::BTreeSet;
use std::io::{BufRead, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use gix_hash::ObjectId;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::core::error::{CrabError, Result};

/// Outcome of a connectivity check.
#[derive(Debug, Clone)]
pub struct ConnectivityResult {
    /// Total objects checked (commits + trees + blobs).
    pub objects_checked: u64,
    /// Hex OIDs of objects referenced but missing from the local ODB.
    pub missing: Vec<String>,
    /// `true` if the walk completed; `false` if cancelled early.
    pub complete: bool,
}

/// Check that all objects reachable from `ref_tips` exist locally.
///
/// Opens the git ODB at `git_dir/objects` and streams the commit → tree → blob
/// graph from `git rev-list`. Missing objects are collected but do not cause an
/// error — the caller decides how to surface them.
///
/// # Cancellation
///
/// The token is checked between objects. If cancelled, the function returns
/// an incomplete result (`complete = false`) with whatever was checked so far.
///
/// # Errors
///
/// Returns [`CrabError::Io`] if the objects directory is missing, or
/// [`CrabError::Internal`] when Git cannot enumerate the requested graph.
pub async fn check_connectivity(
    git_dir: &Path,
    ref_tips: &[String],
    cancel: &CancellationToken,
) -> Result<ConnectivityResult> {
    check_connectivity_with_frontier(git_dir, ref_tips, &[], cancel).await
}

/// Check connectivity for objects reachable from `ref_tips`, excluding a
/// trusted remote frontier.
///
/// `frontier_ref_tips` must contain commit tips whose reachable objects are
/// already durable on the remote. When present, the checker enumerates only
/// `ref_tips ^frontier_ref_tips` and validates those local objects; when
/// empty, the same streaming checker walks the full graph.
pub async fn check_connectivity_with_frontier(
    git_dir: &Path,
    ref_tips: &[String],
    frontier_ref_tips: &[String],
    cancel: &CancellationToken,
) -> Result<ConnectivityResult> {
    let git_dir = git_dir.to_path_buf();
    let tips: Vec<String> = ref_tips.to_vec();
    let frontier: Vec<String> = frontier_ref_tips.to_vec();
    let token = cancel.clone();

    tokio::task::spawn_blocking(move || check_connectivity_sync(&git_dir, &tips, &frontier, &token))
        .await
        .map_err(|e| CrabError::Internal(format!("connectivity check join error: {e}")))?
}

/// Check connectivity while suppressing output for objects Git found.
///
/// Git still walks the same graph and emits every missing object with
/// `--missing=print`; only the present-object stream is suppressed. This is
/// appropriate after an authenticated pack admission already proves the
/// selected object set, where the caller needs a fail-closed missing-object
/// result but not a second copy of every present OID. `objects_checked` is
/// zero because the quiet Git mode does not expose the present-object count.
pub async fn check_connectivity_with_frontier_quiet(
    git_dir: &Path,
    ref_tips: &[String],
    frontier_ref_tips: &[String],
    cancel: &CancellationToken,
) -> Result<ConnectivityResult> {
    let git_dir = git_dir.to_path_buf();
    let tips = ref_tips.to_vec();
    let frontier = frontier_ref_tips.to_vec();
    let token = cancel.clone();

    tokio::task::spawn_blocking(move || {
        check_connectivity_quiet_sync(&git_dir, &tips, &frontier, &token)
    })
    .await
    .map_err(|e| CrabError::Internal(format!("quiet connectivity check join error: {e}")))?
}

/// Check a complete cold clone with Git's native connectivity-only walker.
///
/// Unlike the streaming `rev-list` path, this does not enumerate every
/// present object through a pipe. Git still verifies that each reachable
/// commit, tree, and blob exists, while avoiding the large textual OID stream
/// that dominates a cold clone with a pre-indexed pack.
/// Explicit tips define its roots; the caller's unfinished ref database is isolated.
pub async fn check_connectivity_with_fsck(
    git_dir: &Path,
    ref_tips: &[String],
    cancel: &CancellationToken,
) -> Result<ConnectivityResult> {
    let git_dir = git_dir.to_path_buf();
    let tips = ref_tips.to_vec();
    let token = cancel.clone();
    tokio::task::spawn_blocking(move || check_connectivity_fsck_sync(&git_dir, &tips, &token))
        .await
        .map_err(|e| CrabError::Internal(format!("connectivity fsck join error: {e}")))?
}

/// Synchronous implementation of the connectivity walk.
pub(crate) fn check_connectivity_sync(
    git_dir: &Path,
    ref_tips: &[String],
    frontier_ref_tips: &[String],
    cancel: &CancellationToken,
) -> Result<ConnectivityResult> {
    check_connectivity_sync_mode(git_dir, ref_tips, frontier_ref_tips, cancel, true)
}

fn check_connectivity_quiet_sync(
    git_dir: &Path,
    ref_tips: &[String],
    frontier_ref_tips: &[String],
    cancel: &CancellationToken,
) -> Result<ConnectivityResult> {
    check_connectivity_sync_mode(git_dir, ref_tips, frontier_ref_tips, cancel, false)
}

fn check_connectivity_fsck_sync(
    git_dir: &Path,
    ref_tips: &[String],
    cancel: &CancellationToken,
) -> Result<ConnectivityResult> {
    if cancel.is_cancelled() {
        return Ok(ConnectivityResult {
            objects_checked: 0,
            missing: Vec::new(),
            complete: false,
        });
    }

    let tips = ref_tips
        .iter()
        .filter(|tip| ObjectId::from_hex(tip.as_bytes()).is_ok())
        .collect::<Vec<_>>();
    if tips.is_empty() {
        return Ok(ConnectivityResult {
            objects_checked: 0,
            missing: Vec::new(),
            complete: true,
        });
    }

    // Native clone's refdb is unfinished while its helper runs. Check the
    // installed object graph in a private refdb, never reading or rewriting HEAD.
    let workspace = tempfile::Builder::new()
        .prefix("crab-fetch-connectivity-")
        .tempdir()?;
    gix::create::into(
        workspace.path().to_owned(),
        gix::create::Kind::Bare,
        gix::create::Options::default(),
    )
    .map_err(|error| CrabError::Io(std::io::Error::other(error)))?;
    let objects_dir = dunce::canonicalize(git_dir.join("objects"))?;
    let mut command = crab_git::raw_object_command(workspace.path());
    command
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_NAMESPACE")
        .env("GIT_OBJECT_DIRECTORY", objects_dir)
        .args([
            "fsck",
            "--full",
            "--connectivity-only",
            "--no-dangling",
            "--no-progress",
            "--no-reflogs",
        ])
        .args(tips);
    // Retain the refdb until the supervisor has drained every Git child and
    // pipe, including cancellation during refs/commit-graph verification.
    let output = match super::process::run(
        command,
        cancel,
        None::<fn(std::process::ChildStdin) -> Result<()>>,
        |stdout| {
            Ok(super::process::capture_output(
                stdout,
                super::process::MAX_CAPTURE_BYTES,
            )?)
        },
    ) {
        Err(CrabError::Cancelled) => {
            return Ok(ConnectivityResult {
                objects_checked: 0,
                missing: Vec::new(),
                complete: false,
            });
        }
        result => result?,
    };
    let stdout = String::from_utf8(output.stdout)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    let stderr = String::from_utf8(output.stderr)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    let missing = parse_fsck_missing(&stdout, &stderr);
    if !output.status.success() && missing.is_empty() {
        return Err(CrabError::Internal(format!(
            "git fsck failed: {}",
            stderr.trim()
        )));
    }
    Ok(ConnectivityResult {
        objects_checked: 0,
        missing,
        complete: true,
    })
}

fn parse_fsck_missing(stdout: &str, stderr: &str) -> Vec<String> {
    stdout
        .lines()
        .chain(stderr.lines())
        .filter_map(|line| {
            let mut fields = line.split_ascii_whitespace();
            (fields.next() == Some("missing")).then(|| fields.nth(1).unwrap_or_default())
        })
        .filter(|oid| oid.len() == 40 && oid.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(str::to_owned)
        .collect()
}

fn check_connectivity_sync_mode(
    git_dir: &Path,
    ref_tips: &[String],
    frontier_ref_tips: &[String],
    cancel: &CancellationToken,
    count_present_objects: bool,
) -> Result<ConnectivityResult> {
    let objects_dir = git_dir.join("objects");
    if !objects_dir.is_dir() {
        return Err(CrabError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("git objects directory not found: {}", objects_dir.display()),
        )));
    }

    let mut tip_shas = Vec::<String>::with_capacity(ref_tips.len());
    for sha in ref_tips {
        match ObjectId::from_hex(sha.as_bytes()) {
            Ok(oid) => {
                tip_shas.push(oid.to_string());
            }
            Err(e) => {
                warn!(sha = %sha, error = %e, "skipping ref tip with invalid SHA");
            }
        }
    }

    if tip_shas.is_empty() {
        debug!("no valid ref tips for connectivity check");
        return Ok(ConnectivityResult {
            objects_checked: 0,
            missing: Vec::new(),
            complete: true,
        });
    }

    let frontier = normalize_frontier_ref_tips(frontier_ref_tips);
    check_streaming_connectivity_sync_mode(
        git_dir,
        &tip_shas,
        &frontier,
        cancel,
        count_present_objects,
    )
}

fn normalize_frontier_ref_tips(frontier_ref_tips: &[String]) -> Vec<String> {
    let mut tips = BTreeSet::new();
    for sha in frontier_ref_tips {
        match ObjectId::from_hex(sha.as_bytes()) {
            Ok(oid) => {
                tips.insert(oid.to_string());
            }
            Err(e) => {
                warn!(sha = %sha, error = %e, "skipping frontier tip with invalid SHA");
            }
        }
    }
    tips.into_iter().collect()
}

fn check_streaming_connectivity_sync_mode(
    git_dir: &Path,
    tip_shas: &[String],
    frontier_ref_tips: &[String],
    cancel: &CancellationToken,
    count_present_objects: bool,
) -> Result<ConnectivityResult> {
    if cancel.is_cancelled() {
        return Ok(ConnectivityResult {
            objects_checked: 0,
            missing: Vec::new(),
            complete: false,
        });
    }

    let rev_stderr = tempfile::NamedTempFile::new()?;
    let revision_input = build_revision_input(tip_shas, frontier_ref_tips);
    let mut rev_list = Command::new("git");
    rev_list
        .arg("--git-dir")
        .arg(git_dir)
        // Connectivity only needs object IDs. Avoid asking Git to append
        // path names for every tree/blob entry; on a large incremental walk
        // those names can dominate the pipe and parser without changing the
        // completeness proof.
        .args([
            "rev-list",
            "--stdin",
            "--objects",
            "--no-object-names",
            "--missing=print",
        ]);
    if !count_present_objects {
        rev_list.arg("--quiet");
    }
    let mut rev_list = rev_list
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(rev_stderr.reopen()?))
        .spawn()
        .map_err(CrabError::Io)?;

    let mut rev_stdin = rev_list
        .stdin
        .take()
        .ok_or_else(|| CrabError::Internal("rev-list stdin not available".to_owned()))?;
    let writer = std::thread::spawn(move || {
        rev_stdin.write_all(revision_input.as_bytes())?;
        rev_stdin.flush()
    });

    let rev_stdout = rev_list
        .stdout
        .take()
        .ok_or_else(|| CrabError::Internal("rev-list stdout not available".to_owned()))?;
    let mut reader = std::io::BufReader::new(rev_stdout);
    let mut line = String::new();
    let mut missing = Vec::<String>::new();
    let mut objects_checked = 0u64;

    loop {
        line.clear();
        let read = match reader.read_line(&mut line) {
            Ok(read) => read,
            Err(e) => {
                let _ = rev_list.kill();
                let _ = rev_list.wait();
                let _ = writer.join();
                return Err(CrabError::Io(e));
            }
        };
        if read == 0 {
            break;
        }

        if cancel.is_cancelled() {
            let _ = rev_list.kill();
            let _ = rev_list.wait();
            let _ = writer.join();
            return Ok(ConnectivityResult {
                objects_checked,
                missing,
                complete: false,
            });
        }

        let object = match parse_rev_list_object_line(&line) {
            Ok(Some(object)) => object,
            Ok(None) => continue,
            Err(e) => {
                let _ = rev_list.kill();
                let _ = rev_list.wait();
                let _ = writer.join();
                return Err(e);
            }
        };
        // Git's object traversal marks emitted objects as SEEN, so each
        // reachable object is produced once. Keeping a second process-local
        // set here would make Crab memory scale with repository size. Quiet
        // mode intentionally suppresses present objects, so its count is not
        // observable without a second graph walk.
        if count_present_objects {
            objects_checked += 1;
        }

        match object {
            RevListObject::Present => {}
            RevListObject::Missing(oid) => missing.push(oid.to_string()),
        }
    }

    let writer_result = writer
        .join()
        .map_err(|_| CrabError::Internal("rev-list stdin writer panicked".to_owned()))?;
    let rev_status = rev_list.wait().map_err(CrabError::Io)?;
    if !rev_status.success() {
        return Err(CrabError::Internal(format!(
            "git rev-list failed: {}",
            read_tempfile_stderr(&rev_stderr)
        )));
    }
    writer_result.map_err(CrabError::Io)?;

    debug!(
        objects_checked,
        missing_count = missing.len(),
        frontier_tips = frontier_ref_tips.len(),
        "streaming connectivity check complete"
    );

    Ok(ConnectivityResult {
        objects_checked,
        missing,
        complete: true,
    })
}

enum RevListObject {
    Present,
    Missing(ObjectId),
}

fn parse_rev_list_object_line(line: &str) -> Result<Option<RevListObject>> {
    let trimmed = line.trim_end();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let (missing, oid_text) = match trimmed.strip_prefix('?') {
        Some(rest) => (
            true,
            rest.split_ascii_whitespace().next().unwrap_or_default(),
        ),
        None => (
            false,
            trimmed.split_ascii_whitespace().next().unwrap_or_default(),
        ),
    };
    if oid_text.is_empty() {
        return Ok(None);
    }

    let oid = ObjectId::from_hex(oid_text.as_bytes()).map_err(|e| {
        CrabError::Internal(format!(
            "git rev-list returned invalid object id '{oid_text}': {e}"
        ))
    })?;

    Ok(Some(if missing {
        RevListObject::Missing(oid)
    } else {
        RevListObject::Present
    }))
}

fn build_revision_input(tip_shas: &[String], frontier_ref_tips: &[String]) -> String {
    let mut input = String::new();
    for sha in frontier_ref_tips {
        input.push('^');
        input.push_str(sha);
        input.push('\n');
    }
    for sha in tip_shas {
        input.push_str(sha);
        input.push('\n');
    }
    input
}

fn read_tempfile_stderr(file: &tempfile::NamedTempFile) -> String {
    std::fs::read_to_string(file.path()).unwrap_or_else(|e| format!("<failed to read stderr: {e}>"))
}

#[cfg(test)]
#[path = "connectivity_tests.rs"]
mod tests;
