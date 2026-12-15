//! Standalone LFS transfer agent protocol.
//!
//! Implements the Git LFS custom/standalone transfer agent protocol using
//! JSON lines over stdin/stdout. Handles `init`, `upload`, `download`, and
//! `terminate` events with bounded concurrent transfers and progress reporting.
//!
//! Transfers stream through bounded object-store paths, retry transient
//! failures using the resolved Git LFS policy, and use unique temporary
//! download paths so concurrent worktrees and agent processes do not collide.

use std::future::Future;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tokio::task::JoinSet;

use crate::core::error::{CrabError, Result};
use crate::lfs::coordinator::{
    DEFAULT_IN_FLIGHT_BYTES, TransferCoordinator, TransferOutcome, TransferPolicy, TransferRequest,
};
use crab_lfs::LfsObjectStore;

// ---------------------------------------------------------------------------
// Protocol message types
// ---------------------------------------------------------------------------

/// Inbound event from the LFS client (one JSON object per line on stdin).
#[derive(Debug, Deserialize)]
#[serde(tag = "event")]
#[serde(rename_all = "lowercase")]
enum InboundEvent {
    Init {
        operation: String,
        #[serde(default)]
        remote: String,
        #[serde(default = "default_concurrent")]
        concurrent: bool,
        #[serde(default = "default_concurrency")]
        concurrenttransfers: u32,
    },
    Upload {
        oid: String,
        size: u64,
        path: String,
    },
    Download {
        oid: String,
        size: u64,
    },
    Terminate,
}

fn default_concurrency() -> u32 {
    8
}

fn default_concurrent() -> bool {
    true
}

fn effective_concurrency(concurrent: bool, requested: u32) -> u32 {
    if concurrent {
        // Git LFS starts one process per concurrent transfer in this mode.
        // Keeping each process serial prevents the installed default from
        // multiplying the configured concurrency by the process count.
        1
    } else {
        requested.clamp(1, 100)
    }
}

/// Init response sent back to the LFS client.
#[derive(Debug, Serialize)]
struct InitResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<TransferError>,
}

/// Progress event emitted during a transfer.
#[derive(Debug, Serialize)]
struct ProgressEvent {
    event: &'static str,
    oid: String,
    #[serde(rename = "bytesSoFar")]
    bytes_so_far: u64,
    #[serde(rename = "bytesSinceLast")]
    bytes_since_last: u64,
}

/// Successful completion event.
#[derive(Debug, Serialize)]
struct CompleteEvent {
    event: &'static str,
    oid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<TransferError>,
}

/// Error detail within a complete event.
#[derive(Debug, Serialize)]
struct TransferError {
    code: u32,
    message: String,
}

fn init_error_response(error: &CrabError) -> InitResponse {
    InitResponse {
        error: Some(TransferError {
            code: 32,
            message: error.to_string(),
        }),
    }
}

// ---------------------------------------------------------------------------
// Error code mapping
// ---------------------------------------------------------------------------

/// Map a `CrabError` to the standardized LFS transfer error code.
///
/// Codes: 1 = generic, 2 = not found, 3 = exists, 4 = unauthorized,
/// 5 = rate limited.
fn error_code(err: &CrabError) -> u32 {
    match err {
        CrabError::LfsObjectMissing { .. } | CrabError::NotFound { .. } => 2,
        CrabError::RefAlreadyExists { .. } => 3,
        CrabError::Forbidden { .. }
        | CrabError::AuthFailed { .. }
        | CrabError::AuthExpired { .. }
        | CrabError::NoCredentials => 4,
        CrabError::Throttled { .. } => 5,
        _ => 1,
    }
}

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Transfer retry and backoff settings resolved from Git LFS configuration.
#[derive(Debug, Clone)]
pub struct TransferAgentConfig {
    /// Number of retries after the initial attempt.
    pub max_retries: u32,
    /// Maximum delay between retry attempts, in seconds.
    pub max_retry_delay: u32,
    /// Directory where completed downloads are staged for Git LFS.
    pub temp_dir: PathBuf,
    /// Maximum number of object transfers admitted at once.
    pub concurrent_transfers: u32,
    /// Maximum aggregate transfer bandwidth in bytes per second (zero is unlimited).
    pub max_bandwidth: u64,
    /// Byte budget shared by admitted object transfers.
    pub in_flight_bytes: u64,
}

impl Default for TransferAgentConfig {
    fn default() -> Self {
        Self {
            max_retries: 8,
            max_retry_delay: 10,
            temp_dir: lfs_tmp_dir(),
            concurrent_transfers: 8,
            max_bandwidth: 0,
            in_flight_bytes: DEFAULT_IN_FLIGHT_BYTES,
        }
    }
}

impl TransferAgentConfig {
    fn transfer_policy(&self) -> TransferPolicy {
        TransferPolicy {
            max_concurrency: self.concurrent_transfers.max(1) as usize,
            max_retries: self.max_retries,
            max_retry_delay: self.max_retry_delay,
            skip_download_errors: false,
            max_bandwidth: self.max_bandwidth,
            in_flight_bytes: self.in_flight_bytes.max(1),
        }
    }
}

// ---------------------------------------------------------------------------
// Transfer agent entry point
// ---------------------------------------------------------------------------

/// Run the standalone LFS transfer agent protocol loop.
///
/// Reads JSON-line events from `input` (stdin), resolves the store and policy
/// from the init event, dispatches bounded uploads and downloads, and writes
/// JSON-line responses to `output` (stdout).
///
/// # Errors
///
/// Returns [`CrabError::LfsTransferProtocol`] on malformed input or invalid
/// protocol ordering. Individual transfer failures are reported as `complete`
/// events with an `error` object — they do not terminate the agent.
pub async fn run_transfer_agent<R, W>(input: R, output: W, store: LfsObjectStore) -> Result<()>
where
    R: BufRead + Send + 'static,
    W: Write + Send + 'static,
{
    run_transfer_agent_with_resolver(input, output, move |_, _| async move {
        Ok((store, TransferAgentConfig::default()))
    })
    .await
}

/// Run the transfer agent with a store resolver selected by the Git LFS init event.
pub async fn run_transfer_agent_with_resolver<R, W, F, Fut>(
    input: R,
    output: W,
    resolver: F,
) -> Result<()>
where
    R: BufRead + Send + 'static,
    W: Write + Send + 'static,
    F: FnOnce(String, Option<String>) -> Fut + Send + 'static,
    Fut: Future<Output = Result<(LfsObjectStore, TransferAgentConfig)>> + Send,
{
    let output = Arc::new(Mutex::new(output));

    // Default concurrency; overridden by the init event.
    let mut initialized = false;
    let mut store: Option<Arc<LfsObjectStore>> = None;
    let mut config: Option<Arc<TransferAgentConfig>> = None;
    let mut resolver = Some(resolver);

    // Read lines from stdin synchronously in a blocking task so we don't
    // block the tokio runtime.
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);

    let reader_handle = tokio::task::spawn_blocking(move || {
        for line_result in input.lines() {
            let line = match line_result {
                Ok(l) => l,
                Err(e) => {
                    let _ = tx.blocking_send(Err(format!("stdin read error: {e}")));
                    break;
                }
            };

            if line.trim().is_empty() {
                continue;
            }

            match serde_json::from_str::<InboundEvent>(&line) {
                Ok(event) => {
                    let terminate = matches!(&event, InboundEvent::Terminate);
                    let (next_read, resume) = tokio::sync::oneshot::channel();
                    if tx.blocking_send(Ok((event, next_read))).is_err() || terminate {
                        break;
                    }
                    // A fatal protocol decision must finish before another
                    // blocking read starts: abort cannot interrupt stdin.
                    // Dropping the permission lets this worker exit and join.
                    if resume.blocking_recv().is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.blocking_send(Err(format!("malformed transfer event: {e}")));
                    break;
                }
            }
        }
    });

    let mut coordinator: Option<Arc<TransferCoordinator>> = None;
    let mut join_set = JoinSet::new();
    let mut loop_error = None;
    let mut next_read: Option<tokio::sync::oneshot::Sender<()>> = None;

    loop {
        if let Some(resume) = next_read.take() {
            let _ = resume.send(());
        }
        let Some(event) = rx.recv().await else {
            break;
        };
        while let Some(join_result) = join_set.try_join_next() {
            if let Err(error) = join_result {
                tracing::error!(error = %error, "transfer task failed");
            }
        }

        let (event, resume) = match event {
            Ok(event) => event,
            Err(error) => {
                loop_error = Some(CrabError::LfsTransferProtocol(error));
                break;
            }
        };
        next_read = Some(resume);
        match event {
            InboundEvent::Init {
                operation,
                remote,
                concurrent,
                concurrenttransfers,
                ..
            } => {
                if initialized {
                    let error = CrabError::LfsTransferProtocol("duplicate init event".into());
                    loop_error = Some(
                        match write_json_line(&output, &init_error_response(&error)).await {
                            Ok(()) => error,
                            Err(send_error) => send_error,
                        },
                    );
                    break;
                }
                if !matches!(operation.as_str(), "upload" | "download") {
                    let error = CrabError::LfsTransferProtocol(format!(
                        "unsupported transfer operation: {operation}"
                    ));
                    loop_error = Some(
                        match write_json_line(&output, &init_error_response(&error)).await {
                            Ok(()) => error,
                            Err(send_error) => send_error,
                        },
                    );
                    break;
                }
                let Some(resolver) = resolver.take() else {
                    let error = CrabError::LfsTransferProtocol(
                        "transfer store resolver already consumed".into(),
                    );
                    loop_error = Some(
                        match write_json_line(&output, &init_error_response(&error)).await {
                            Ok(()) => error,
                            Err(send_error) => send_error,
                        },
                    );
                    break;
                };
                let remote = (!remote.trim().is_empty()).then_some(remote);
                let (resolved_store, resolved_config) =
                    match resolver(operation.clone(), remote).await {
                        Ok(result) => result,
                        Err(error) => {
                            loop_error = Some(
                                match write_json_line(&output, &init_error_response(&error)).await {
                                    Ok(()) => error,
                                    Err(send_error) => send_error,
                                },
                            );
                            break;
                        }
                    };
                let concurrency = effective_concurrency(concurrent, concurrenttransfers);
                let mut resolved_config = resolved_config;
                resolved_config.concurrent_transfers = concurrency;
                initialized = true;
                store = Some(Arc::new(resolved_store));
                let policy = resolved_config.transfer_policy();
                config = Some(Arc::new(resolved_config));
                // This protocol session has no caller token. Terminate/EOF
                // still drains admitted transfers before returning.
                coordinator = Some(Arc::new(TransferCoordinator::new(
                    policy,
                    &tokio_util::sync::CancellationToken::new(),
                )));

                tracing::debug!(
                    %operation,
                    concurrency,
                    "transfer agent initialized",
                );

                // Respond with empty JSON object.
                if let Err(error) = write_json_line(&output, &InitResponse { error: None }).await {
                    loop_error = Some(error);
                    break;
                }
            }

            InboundEvent::Upload { oid, size, path } => {
                if !initialized {
                    loop_error = Some(CrabError::LfsTransferProtocol(
                        "upload event before init".into(),
                    ));
                    break;
                }

                let Some(coordinator) = coordinator.clone() else {
                    loop_error = Some(CrabError::LfsTransferProtocol(
                        "upload event before init".into(),
                    ));
                    break;
                };
                let Some(store) = store.clone() else {
                    loop_error = Some(CrabError::LfsTransferProtocol(
                        "upload event before init".into(),
                    ));
                    break;
                };
                let request = match parse_oid_hex(&oid) {
                    Ok(oid_bytes) => TransferRequest {
                        oid: oid_bytes,
                        size,
                    },
                    Err(error) => {
                        let output = Arc::clone(&output);
                        join_set.spawn(async move {
                            if let Err(send_error) = write_json_line(
                                &output,
                                &CompleteEvent {
                                    event: "complete",
                                    oid,
                                    path: None,
                                    error: Some(TransferError {
                                        code: error_code(&error),
                                        message: error.to_string(),
                                    }),
                                },
                            )
                            .await
                            {
                                tracing::error!(error = %send_error, "upload failed to send response");
                            }
                        });
                        continue;
                    }
                };
                let permit = match coordinator.admit(request).await {
                    Ok(permit) => permit,
                    Err(error) => {
                        loop_error = Some(error);
                        break;
                    }
                };
                let output = Arc::clone(&output);

                join_set.spawn(async move {
                    let result = handle_upload(
                        &coordinator,
                        request,
                        permit,
                        &store,
                        &oid,
                        size,
                        &path,
                        &output,
                    )
                    .await;
                    if let Err(e) = result {
                        tracing::error!(oid = %oid, error = %e, "upload failed to send response");
                    }
                });
            }

            InboundEvent::Download { oid, size } => {
                if !initialized {
                    loop_error = Some(CrabError::LfsTransferProtocol(
                        "download event before init".into(),
                    ));
                    break;
                }

                let Some(coordinator) = coordinator.clone() else {
                    loop_error = Some(CrabError::LfsTransferProtocol(
                        "download event before init".into(),
                    ));
                    break;
                };
                let Some(store) = store.clone() else {
                    loop_error = Some(CrabError::LfsTransferProtocol(
                        "download event before init".into(),
                    ));
                    break;
                };
                let Some(config) = config.clone() else {
                    loop_error = Some(CrabError::LfsTransferProtocol(
                        "download event before init".into(),
                    ));
                    break;
                };
                let request = match parse_oid_hex(&oid) {
                    Ok(oid_bytes) => TransferRequest {
                        oid: oid_bytes,
                        size,
                    },
                    Err(error) => {
                        let output = Arc::clone(&output);
                        join_set.spawn(async move {
                            if let Err(send_error) = write_json_line(
                                &output,
                                &CompleteEvent {
                                    event: "complete",
                                    oid,
                                    path: None,
                                    error: Some(TransferError {
                                        code: error_code(&error),
                                        message: error.to_string(),
                                    }),
                                },
                            )
                            .await
                            {
                                tracing::error!(error = %send_error, "download failed to send response");
                            }
                        });
                        continue;
                    }
                };
                let permit = match coordinator.admit(request).await {
                    Ok(permit) => permit,
                    Err(error) => {
                        loop_error = Some(error);
                        break;
                    }
                };
                let output = Arc::clone(&output);

                join_set.spawn(async move {
                    let result = handle_download(
                        &coordinator,
                        request,
                        permit,
                        &store,
                        &oid,
                        size,
                        &output,
                        &config.temp_dir,
                    )
                    .await;
                    if let Err(e) = result {
                        tracing::error!(oid = %oid, error = %e, "download failed to send response");
                    }
                });
            }

            InboundEvent::Terminate => {
                if !initialized {
                    loop_error = Some(CrabError::LfsTransferProtocol(
                        "terminate event before init".into(),
                    ));
                    break;
                }
                tracing::debug!("received terminate, waiting for in-flight transfers");
                break;
            }
        }
    }

    drop(next_read);
    drop(rx);

    // Wait for all in-flight transfers to complete.
    while let Some(result) = join_set.join_next().await {
        if let Err(error) = result {
            tracing::error!(error = %error, "transfer task failed");
        }
    }

    // No further read was authorized after a terminal protocol decision.
    let _ = reader_handle.await;

    match loop_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// Upload handler
// ---------------------------------------------------------------------------

/// Handle one upload after admission by the canonical coordinator.
async fn handle_upload<W: Write + Send>(
    coordinator: &TransferCoordinator,
    request: TransferRequest,
    permit: crate::lfs::coordinator::TransferPermit,
    store: &Arc<LfsObjectStore>,
    oid: &str,
    size: u64,
    path: &str,
    output: &Arc<Mutex<W>>,
) -> Result<()> {
    let first_progress = Arc::new(AtomicBool::new(true));
    let store = Arc::clone(store);
    let oid = oid.to_owned();
    let path = PathBuf::from(path);
    let output_for_transfer = Arc::clone(output);
    let first_progress_for_transfer = Arc::clone(&first_progress);
    let response_oid = oid.clone();
    let result = coordinator
        .run_admitted(request, permit, move |cancel| {
            let store = Arc::clone(&store);
            let oid = oid.clone();
            let path = path.clone();
            let output = Arc::clone(&output_for_transfer);
            let emit_initial_progress = first_progress_for_transfer.swap(false, Ordering::AcqRel);
            async move {
                if cancel.is_cancelled() {
                    return Err(CrabError::Cancelled);
                }
                do_upload(&store, &oid, size, &path, &output, emit_initial_progress)
                    .await
                    .map(|()| TransferOutcome::Transferred)
            }
        })
        .await;
    let response = match result {
        Ok(_) => CompleteEvent {
            event: "complete",
            oid: response_oid,
            path: None,
            error: None,
        },
        Err(error) => CompleteEvent {
            event: "complete",
            oid: response_oid,
            path: None,
            error: Some(TransferError {
                code: error_code(&error),
                message: error.to_string(),
            }),
        },
    };
    write_json_line(output, &response).await
}

/// Core upload logic separated from error-response plumbing.
///
/// Streams and verifies the local file for every object size. Peak memory is
/// bounded by the object-store multipart pipeline instead of file size.
///
async fn do_upload<W: Write + Send>(
    store: &LfsObjectStore,
    oid: &str,
    size: u64,
    path: &std::path::Path,
    output: &Arc<Mutex<W>>,
    emit_initial_progress: bool,
) -> Result<()> {
    let actual_size = tokio::fs::metadata(path)
        .await
        .map_err(CrabError::Io)?
        .len();
    if actual_size != size {
        return Err(CrabError::LfsObjectCorrupt {
            oid: oid.to_owned(),
        });
    }

    if emit_initial_progress {
        write_json_line(
            output,
            &ProgressEvent {
                event: "progress",
                oid: oid.to_owned(),
                bytes_so_far: 0,
                bytes_since_last: 0,
            },
        )
        .await?;
    }

    let oid_bytes = parse_oid_hex(oid)?;
    store
        .put_stream_with_size(&oid_bytes, Some(size), path)
        .await
        .map_err(CrabError::from)?;

    // Emit final progress event.
    write_json_line(
        output,
        &ProgressEvent {
            event: "progress",
            oid: oid.to_owned(),
            bytes_so_far: size,
            bytes_since_last: size,
        },
    )
    .await?;

    Ok(())
}

// ---------------------------------------------------------------------------
// Download handler
// ---------------------------------------------------------------------------

/// Handle one download after admission by the canonical coordinator.
async fn handle_download<W: Write + Send>(
    coordinator: &TransferCoordinator,
    request: TransferRequest,
    permit: crate::lfs::coordinator::TransferPermit,
    store: &Arc<LfsObjectStore>,
    oid: &str,
    size: u64,
    output: &Arc<Mutex<W>>,
    temp_dir: &std::path::Path,
) -> Result<()> {
    let first_progress = Arc::new(AtomicBool::new(true));
    let store = Arc::clone(store);
    let oid = oid.to_owned();
    let temp_dir = temp_dir.to_owned();
    let output_for_transfer = Arc::clone(output);
    let first_progress_for_transfer = Arc::clone(&first_progress);
    let downloaded_path = Arc::new(Mutex::new(None));
    let downloaded_path_for_transfer = Arc::clone(&downloaded_path);
    let response_oid = oid.clone();
    let result = coordinator
        .run_admitted(request, permit, move |cancel| {
            let store = Arc::clone(&store);
            let oid = oid.clone();
            let temp_dir = temp_dir.clone();
            let output = Arc::clone(&output_for_transfer);
            let downloaded_path = Arc::clone(&downloaded_path_for_transfer);
            let emit_initial_progress = first_progress_for_transfer.swap(false, Ordering::AcqRel);
            async move {
                if cancel.is_cancelled() {
                    return Err(CrabError::Cancelled);
                }
                let path = do_download(
                    &store,
                    &oid,
                    size,
                    &output,
                    &temp_dir,
                    emit_initial_progress,
                )
                .await?;
                *downloaded_path.lock().await = Some(path);
                Ok(TransferOutcome::Transferred)
            }
        })
        .await;
    let response = match result {
        Ok(_) => match downloaded_path.lock().await.take() {
            Some(temp_path) => CompleteEvent {
                event: "complete",
                oid: response_oid,
                path: Some(temp_path),
                error: None,
            },
            None => CompleteEvent {
                event: "complete",
                oid: response_oid,
                path: None,
                error: Some(TransferError {
                    code: 1,
                    message: "download completed without a staged path".to_owned(),
                }),
            },
        },
        Err(error) => CompleteEvent {
            event: "complete",
            oid: response_oid,
            path: None,
            error: Some(TransferError {
                code: error_code(&error),
                message: error.to_string(),
            }),
        },
    };
    let staged_path = response.path.clone();
    match write_json_line(output, &response).await {
        Ok(()) => Ok(()),
        Err(error) => {
            if let Some(path) = staged_path {
                let _ = tokio::fs::remove_file(path).await;
            }
            Err(error)
        }
    }
}

/// Core download logic separated from error-response plumbing.
///
/// The object store streams directly into a unique temporary file and hashes
/// the bytes before returning the path to Git LFS. A failed attempt is removed
/// before the coordinator retries it, so no partial path reaches the client.
async fn do_download<W: Write + Send>(
    store: &LfsObjectStore,
    oid: &str,
    size: u64,
    output: &Arc<Mutex<W>>,
    temp_dir: &std::path::Path,
    emit_initial_progress: bool,
) -> Result<String> {
    let oid_bytes = parse_oid_hex(oid)?;

    tokio::fs::create_dir_all(temp_dir)
        .await
        .map_err(CrabError::Io)?;
    let temp = tempfile::Builder::new()
        .prefix("crab-lfs-transfer-")
        .tempfile_in(temp_dir)
        .map_err(CrabError::Io)?;
    let temp_path = temp
        .into_temp_path()
        .keep()
        .map_err(|error| CrabError::Io(error.error))?;

    if emit_initial_progress {
        if let Err(error) = write_json_line(
            output,
            &ProgressEvent {
                event: "progress",
                oid: oid.to_owned(),
                bytes_so_far: 0,
                bytes_since_last: 0,
            },
        )
        .await
        {
            let _ = tokio::fs::remove_file(&temp_path).await;
            return Err(error);
        }
    }

    if let Err(error) = store
        .download_to_file(&oid_bytes, size, &temp_path)
        .await
        .map_err(CrabError::from)
    {
        let _ = tokio::fs::remove_file(&temp_path).await;
        return Err(error);
    }

    // Emit final progress event.
    if let Err(error) = write_json_line(
        output,
        &ProgressEvent {
            event: "progress",
            oid: oid.to_owned(),
            bytes_so_far: size,
            bytes_since_last: size,
        },
    )
    .await
    {
        let _ = tokio::fs::remove_file(&temp_path).await;
        return Err(error);
    }

    Ok(temp_path.to_string_lossy().into_owned())
}

/// Returns the `.git/lfs/tmp/` directory path for completed transfer files.
///
fn lfs_tmp_dir() -> PathBuf {
    if let Ok(cwd) = std::env::current_dir()
        && let Ok(lfs_dir) = crate::lfs::config::LfsConfig::resolve_storage_dir(&cwd)
    {
        return lfs_dir.join("tmp");
    }

    let git_dir = crate::git::discover::discover_common_git_dir().unwrap_or_else(|_| {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(".git")
    });

    git_dir.join("lfs").join("tmp")
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Write a single JSON line to the output, followed by a newline.
async fn write_json_line<W: Write + Send, T: Serialize>(
    output: &Arc<Mutex<W>>,
    value: &T,
) -> Result<()> {
    let json = serde_json::to_string(value)
        .map_err(|e| CrabError::LfsTransferProtocol(format!("failed to serialize JSON: {e}")))?;

    let mut out = output.lock().await;
    out.write_all(json.as_bytes()).map_err(CrabError::Io)?;
    out.write_all(b"\n").map_err(CrabError::Io)?;
    out.flush().map_err(CrabError::Io)?;
    Ok(())
}

/// Parse a 64-character hex OID string into 32 bytes.
fn parse_oid_hex(hex: &str) -> Result<[u8; 32]> {
    if hex.len() != 64 {
        return Err(CrabError::LfsTransferProtocol(format!(
            "invalid OID length: expected 64 hex chars, got {}",
            hex.len(),
        )));
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        let hi = hex_nibble(hex.as_bytes()[i * 2]).map_err(|()| {
            CrabError::LfsTransferProtocol(format!("invalid hex char in OID: {hex:?}"))
        })?;
        let lo = hex_nibble(hex.as_bytes()[i * 2 + 1]).map_err(|()| {
            CrabError::LfsTransferProtocol(format!("invalid hex char in OID: {hex:?}"))
        })?;
        *byte = (hi << 4) | lo;
    }
    Ok(out)
}

/// Convert a single ASCII hex character to its 4-bit value.
fn hex_nibble(b: u8) -> std::result::Result<u8, ()> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(()),
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test assertions"
)]
#[path = "transfer_agent_tests.rs"]
mod tests;
