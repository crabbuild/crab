//! IPC client for communicating with the mount coordinator.
//!
//! Connects to the coordinator's Unix socket at `~/.crab/mounts/daemon.sock`,
//! sends JSON requests (newline-delimited), and reads JSON responses.
//! Used by the CLI to delegate mount/unmount/status operations to the
//! coordinator process.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tracing::debug;
#[cfg(feature = "fuse")]
use tracing::info;

use crate::core::error::{CrabError, Result};
use crate::ipc_protocol::{IpcRequest, IpcResponse};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Budget for connection retry backoff after spawning the coordinator.
#[cfg(feature = "fuse")]
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Initial backoff delay between connection retries.
#[cfg(feature = "fuse")]
const INITIAL_BACKOFF: Duration = Duration::from_millis(100);

/// Backoff multiplier for each retry attempt.
#[cfg(feature = "fuse")]
const BACKOFF_MULTIPLIER: u32 = 2;

/// Timeout for writing a request and reading its response.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// FUSE unmount can block while the kernel drains outstanding requests.
const UNMOUNT_REQUEST_TIMEOUT: Duration = Duration::from_mins(2);

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// IPC client errors.
#[derive(thiserror::Error, Debug)]
pub enum IpcClientError {
    #[error("failed to connect to coordinator at {path}: {source}")]
    ConnectionFailed {
        path: PathBuf,
        source: std::io::Error,
    },

    #[error("coordinator not available after {elapsed:?} (socket: {path})")]
    CoordinatorUnavailable { path: PathBuf, elapsed: Duration },

    #[error("failed to spawn coordinator process: {0}")]
    SpawnFailed(String),

    #[error("failed to send request: {0}")]
    SendFailed(#[source] std::io::Error),

    #[error("failed to read response: {0}")]
    ReadFailed(#[source] std::io::Error),

    #[error("request timeout after {0:?}")]
    RequestTimeout(Duration),

    #[error("failed to serialize request: {0}")]
    SerializeFailed(#[source] serde_json::Error),

    #[error("failed to parse response: {0}")]
    ParseFailed(#[source] serde_json::Error),

    #[error("coordinator returned error: {0}")]
    OperationFailed(String),
}

impl IpcClientError {
    pub(crate) fn is_unavailable(&self) -> bool {
        matches!(self, Self::ConnectionFailed { source, .. }
            if matches!(source.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused))
    }
}

impl From<IpcClientError> for CrabError {
    fn from(e: IpcClientError) -> Self {
        CrabError::Io(std::io::Error::other(e))
    }
}

// ---------------------------------------------------------------------------
// IpcClient
// ---------------------------------------------------------------------------

/// Client for communicating with the mount coordinator via Unix socket IPC.
///
/// Connects to the coordinator's socket, sends newline-delimited JSON
/// requests, and reads JSON responses. Each client holds a single
/// connection that can be reused after a complete, valid response. Once I/O
/// starts, an interrupted or failed exchange closes the connection; create a new
/// client to reconnect.
pub struct IpcClient {
    connection: Option<tokio::io::Lines<BufReader<UnixStream>>>,
}

impl std::fmt::Debug for IpcClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IpcClient").finish_non_exhaustive()
    }
}

impl IpcClient {
    /// Connect to the coordinator socket at the given path.
    ///
    /// Returns an error immediately if the connection is refused (coordinator
    /// not running).
    pub async fn connect(socket_path: &Path) -> std::result::Result<Self, IpcClientError> {
        debug!(path = %socket_path.display(), "connecting to coordinator socket");

        let stream = UnixStream::connect(socket_path).await.map_err(|e| {
            IpcClientError::ConnectionFailed {
                path: socket_path.to_path_buf(),
                source: e,
            }
        })?;

        debug!("connected to coordinator");
        Ok(Self {
            connection: Some(BufReader::new(stream).lines()),
        })
    }

    /// Connect to the coordinator, spawning it if not already running.
    ///
    /// A missing or refused socket connection starts the caller's Crab executable
    /// and retries with exponential backoff. Other connection errors return immediately.
    /// The coordinator owns stale socket cleanup under its daemon lock.
    /// The five-second retry budget does not bound individual connection attempts.
    #[cfg(feature = "fuse")]
    pub async fn connect_or_spawn(
        socket_path: &Path,
        coordinator_executable: &Path,
    ) -> std::result::Result<Self, IpcClientError> {
        // First attempt: try to connect directly.
        match Self::connect(socket_path).await {
            Ok(client) => return Ok(client),
            Err(error) if error.is_unavailable() => {
                debug!("coordinator not running, spawning");
            }
            Err(e) => return Err(e),
        }

        // Only the coordinator holding the daemon lock may remove a stale
        // socket. Unlinking here can disconnect a coordinator that just bound.
        spawn_coordinator(coordinator_executable)?;

        // Retry with exponential backoff.
        let mut delay = INITIAL_BACKOFF;
        let start = tokio::time::Instant::now();

        let mut attempt = 0usize;
        while start.elapsed() < CONNECT_TIMEOUT {
            let remaining = CONNECT_TIMEOUT.saturating_sub(start.elapsed());
            tokio::time::sleep(delay.min(remaining)).await;
            attempt += 1;

            match Self::connect(socket_path).await {
                Ok(client) => {
                    info!(
                        attempts = attempt,
                        elapsed = ?start.elapsed(),
                        "connected to coordinator after spawn"
                    );
                    return Ok(client);
                }
                Err(error) if error.is_unavailable() => {
                    debug!(
                        attempt,
                        delay_ms = delay.as_millis(),
                        "coordinator not ready yet, retrying"
                    );
                    delay *= BACKOFF_MULTIPLIER;
                }
                Err(e) => return Err(e),
            }
        }

        Err(IpcClientError::CoordinatorUnavailable {
            path: socket_path.to_path_buf(),
            elapsed: start.elapsed(),
        })
    }

    /// Send a request and wait for the response.
    ///
    /// Serializes the request as JSON + newline, writes it to the socket,
    /// then reads and parses the response line.
    pub async fn send(
        &mut self,
        request: &IpcRequest,
    ) -> std::result::Result<IpcResponse, IpcClientError> {
        self.send_with_timeout(request, REQUEST_TIMEOUT).await
    }

    /// Send one request with a deadline covering its write and response read.
    ///
    /// Timeout, I/O or parse errors, and cancellation close the connection.
    /// Later sends return `SendFailed` with `NotConnected`; reconnect explicitly.
    /// A disconnected client cannot determine whether a mutation completed.
    pub async fn send_with_timeout(
        &mut self,
        request: &IpcRequest,
        timeout: Duration,
    ) -> std::result::Result<IpcResponse, IpcClientError> {
        let mut json = serde_json::to_string(request).map_err(IpcClientError::SerializeFailed)?;
        json.push('\n');

        // The exchange owns the socket until a valid response restores it. A
        // cancelled write or late response must never contaminate the next call.
        let mut connection = self.connection.take().ok_or_else(|| {
            IpcClientError::SendFailed(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "IPC connection closed after an incomplete exchange",
            ))
        })?;
        let exchange = async {
            let writer = connection.get_mut().get_mut();
            writer
                .write_all(json.as_bytes())
                .await
                .map_err(IpcClientError::SendFailed)?;
            writer.flush().await.map_err(IpcClientError::SendFailed)?;
            debug!(op = ?request, "sent IPC request");

            let response_line = connection
                .next_line()
                .await
                .map_err(IpcClientError::ReadFailed)?
                .ok_or_else(|| {
                    IpcClientError::ReadFailed(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "coordinator closed connection",
                    ))
                })?;
            serde_json::from_str::<IpcResponse>(&response_line).map_err(IpcClientError::ParseFailed)
        };
        let response = tokio::time::timeout(timeout, exchange)
            .await
            .map_err(|_| IpcClientError::RequestTimeout(timeout))??;
        self.connection = Some(connection);
        debug!(ok = response.ok, "received IPC response");
        Ok(response)
    }
}

// ---------------------------------------------------------------------------
// Coordinator spawning
// ---------------------------------------------------------------------------

/// Spawn the coordinator as a background process.
///
/// Runs `crab coordinator start` (or the equivalent internal mechanism)
/// as a detached child process. The coordinator will bind the Unix socket
/// once it's ready.
#[cfg(feature = "fuse")]
fn spawn_coordinator(crab_bin: &Path) -> std::result::Result<(), IpcClientError> {
    use std::process::Command;

    debug!(bin = %crab_bin.display(), "spawning coordinator process");

    // Spawn the coordinator as a detached background process.
    // The coordinator will:
    // 1. Acquire the daemon lock
    // 2. Bind the Unix socket
    // 3. Write its PID file
    // 4. Enter the accept loop
    let child = Command::new(crab_bin)
        .args(["coordinator", "start"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| {
            IpcClientError::SpawnFailed(format!(
                "failed to spawn coordinator at {}: {e}",
                crab_bin.display()
            ))
        })?;

    info!(pid = child.id(), "spawned coordinator process");
    Ok(())
}

// ---------------------------------------------------------------------------
// Default socket path
// ---------------------------------------------------------------------------

/// Get the default socket path for the coordinator.
///
/// Returns `~/.crab/mounts/daemon.sock`.
pub fn default_socket_path() -> Result<PathBuf> {
    let home = std::env::var("HOME").map_err(|_| CrabError::Configuration {
        key: "HOME environment variable not set".into(),
        origin: "ipc_client".into(),
    })?;
    Ok(PathBuf::from(home)
        .join(".crab")
        .join("mounts")
        .join("daemon.sock"))
}

// ---------------------------------------------------------------------------
// CLI helper functions
// ---------------------------------------------------------------------------

/// Send a mount request to the coordinator via IPC.
///
/// Used by `crab mount` in background mode. Connects to the coordinator
/// (spawning it if needed), sends the mount request, and prints the result.
#[cfg(feature = "fuse")]
pub async fn try_ipc_mount(
    coordinator_executable: &Path,
    repo: &str,
    mountpoint: &str,
    git_ref: &str,
    read_only: bool,
    no_refresh: bool,
) -> Result<()> {
    // Resolve client-relative paths before the coordinator interprets the request.
    let source = crate::source::MountSource::canonical_input(repo)?;
    let socket_path = default_socket_path()?;
    let mut client = IpcClient::connect_or_spawn(&socket_path, coordinator_executable)
        .await
        .map_err(CrabError::from)?;

    let request = IpcRequest::Mount {
        remote: source,
        mountpoint: mountpoint.to_owned(),
        r#ref: git_ref.to_owned(),
        read_only,
        no_refresh,
    };

    let response = client.send(&request).await.map_err(CrabError::from)?;

    if response.ok {
        let mp = response.mountpoint.as_deref().unwrap_or(mountpoint);
        println!("Mounted at {mp}");
        if let Some(pid) = response.pid {
            println!("  PID: {pid}");
        }
        if let Some(ref oid) = response.head_oid {
            println!("  HEAD: {oid}");
        }
        println!("Use `crab unmount --mountpoint {mp}` to stop.");
        Ok(())
    } else {
        let msg = response.error.unwrap_or_else(|| "unknown error".to_owned());
        Err(CrabError::Internal(format!("mount failed: {msg}")))
    }
}

/// Send an unmount request to the coordinator via IPC.
///
/// Used by `crab unmount` when the coordinator is running.
pub async fn try_ipc_unmount(mountpoint: &str) -> Result<()> {
    let socket_path = default_socket_path()?;
    let mut client = IpcClient::connect(&socket_path)
        .await
        .map_err(CrabError::from)?;

    let request = IpcRequest::Unmount {
        mountpoint: mountpoint.to_owned(),
    };

    let response = client
        .send_with_timeout(&request, UNMOUNT_REQUEST_TIMEOUT)
        .await
        .map_err(CrabError::from)?;

    if response.ok {
        println!("Unmounted {mountpoint}.");
        Ok(())
    } else {
        let msg = response.error.unwrap_or_else(|| "unknown error".to_owned());
        Err(CrabError::Internal(format!("unmount failed: {msg}")))
    }
}

/// Send a list request to the coordinator via IPC.
///
/// Used by `crab mount list` when the coordinator is running.
/// If `json` is true, outputs raw JSON; otherwise prints a table.
pub async fn try_ipc_list(json: bool) -> Result<()> {
    let socket_path = default_socket_path()?;
    let mut client = IpcClient::connect(&socket_path)
        .await
        .map_err(CrabError::from)?;

    let request = IpcRequest::List;
    let response = client.send(&request).await.map_err(CrabError::from)?;

    if response.ok {
        if let Some(mounts) = response.mounts {
            if json {
                let output = serde_json::to_string_pretty(&mounts)
                    .map_err(|e| CrabError::Internal(format!("failed to serialize mounts: {e}")))?;
                println!("{output}");
            } else if mounts.is_empty() {
                println!("No active mounts.");
            } else {
                println!(
                    "{:<30} {:<40} {:<15} READ-ONLY",
                    "MOUNTPOINT", "REMOTE", "REF"
                );
                for m in &mounts {
                    println!(
                        "{:<30} {:<40} {:<15} {}",
                        m.mountpoint, m.remote, m.r#ref, m.read_only
                    );
                }
            }
        }
        Ok(())
    } else {
        let msg = response.error.unwrap_or_else(|| "unknown error".to_owned());
        Err(CrabError::Internal(format!("list failed: {msg}")))
    }
}

/// Send a refresh request to the coordinator via IPC.
///
/// Used by `crab mount refresh` to trigger an immediate fetch + snapshot rebuild.
pub async fn try_ipc_refresh(mountpoint: &str) -> Result<()> {
    let socket_path = default_socket_path()?;
    let mut client = IpcClient::connect(&socket_path)
        .await
        .map_err(CrabError::from)?;

    let request = IpcRequest::Refresh {
        mountpoint: mountpoint.to_owned(),
    };

    let response = client.send(&request).await.map_err(CrabError::from)?;

    if response.ok {
        println!("Refreshed mount at {mountpoint}.");
        if let Some(ref oid) = response.head_oid {
            println!("  New HEAD: {oid}");
        }
        Ok(())
    } else {
        let msg = response.error.unwrap_or_else(|| "unknown error".to_owned());
        Err(CrabError::Internal(format!("refresh failed: {msg}")))
    }
}

/// Send a switch_ref request to the coordinator via IPC.
///
/// Used by `crab mount switch` to change the tracked branch.
pub async fn try_ipc_switch(mountpoint: &str, git_ref: &str) -> Result<()> {
    let socket_path = default_socket_path()?;
    let mut client = IpcClient::connect(&socket_path)
        .await
        .map_err(CrabError::from)?;

    let request = IpcRequest::SwitchRef {
        mountpoint: mountpoint.to_owned(),
        r#ref: git_ref.to_owned(),
    };

    let response = client.send(&request).await.map_err(CrabError::from)?;

    if response.ok {
        println!("Switched mount at {mountpoint} to ref '{git_ref}'.");
        if let Some(ref oid) = response.head_oid {
            println!("  New HEAD: {oid}");
        }
        Ok(())
    } else {
        let msg = response.error.unwrap_or_else(|| "unknown error".to_owned());
        Err(CrabError::Internal(format!("switch failed: {msg}")))
    }
}

/// Ask the coordinator to invalidate cached FUSE entries for changed paths.
pub async fn try_ipc_invalidate(mountpoint: &str, paths: Vec<String>) -> Result<()> {
    let socket_path = default_socket_path()?;
    let mut client = IpcClient::connect(&socket_path)
        .await
        .map_err(CrabError::from)?;

    let request = IpcRequest::Invalidate {
        mountpoint: mountpoint.to_owned(),
        paths,
    };
    let response = client.send(&request).await.map_err(CrabError::from)?;
    if response.ok {
        return Ok(());
    }
    let msg = response.error.unwrap_or_else(|| "unknown error".to_owned());
    Err(CrabError::Internal(format!("invalidate failed: {msg}")))
}

/// Ask the coordinator to reset the live writable overlay for a mounted path.
pub async fn try_ipc_reset_overlay(mountpoint: &str) -> Result<crate::publish::OverlayDiff> {
    let socket_path = default_socket_path()?;
    let mut client = IpcClient::connect(&socket_path)
        .await
        .map_err(CrabError::from)?;

    let request = IpcRequest::ResetOverlay {
        mountpoint: mountpoint.to_owned(),
    };
    let response = client.send(&request).await.map_err(CrabError::from)?;
    if response.ok {
        return response
            .overlay_diff
            .ok_or_else(|| CrabError::Internal("reset response missing overlay diff".into()));
    }
    let msg = response.error.unwrap_or_else(|| "unknown error".to_owned());
    Err(CrabError::Internal(format!("reset failed: {msg}")))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
#[expect(
    clippy::panic,
    reason = "test assertions reject unexpected protocol variants"
)]
#[path = "ipc_client_tests.rs"]
mod tests;
