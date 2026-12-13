//! IPC server for the mount coordinator.
//!
//! Accepts connections on a Unix socket, reads newline-delimited JSON
//! requests, dispatches operations to the coordinator, and writes JSON
//! responses back. Each connection is handled in its own tokio task with
//! a 30-second idle timeout.

use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::Mutex;
use tokio::time::{Duration, timeout};
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};

use crate::clone_cache;
use crate::coordinator::{Coordinator, MountHandle, MountReservation, unmount_removed_mount};
use crate::integration::{MountReadResolver, NoopMountReadResolver};
use crate::ipc_protocol::{IpcRequest, IpcResponse, MountInfo, MountStatus};
use crate::mount::{self, MountConfig};
use crate::pipeline::{self, MountPipelineBuilder, PipelineConfig};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Idle timeout for connections: close after 30s of inactivity.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// IPC Request / Response types
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// IpcServer
// ---------------------------------------------------------------------------

/// IPC server that listens on a Unix socket and dispatches requests to the
/// coordinator.
pub struct IpcServer {
    /// Shared reference to the coordinator.
    coordinator: Arc<Mutex<Coordinator>>,
    /// Path to the Unix socket.
    socket_path: PathBuf,
    /// Cancellation token for graceful shutdown.
    cancel_token: CancellationToken,
    /// Product-owned credential and replica resolver for Crab remotes.
    read_resolver: Arc<dyn MountReadResolver>,
}

impl IpcServer {
    /// Create a new IPC server.
    ///
    /// The `socket_path` should match the coordinator's configured socket
    /// path. The `cancel_token` is typically the coordinator's own token
    /// so the server shuts down when the coordinator does.
    pub fn new(
        coordinator: Arc<Mutex<Coordinator>>,
        socket_path: PathBuf,
        cancel_token: CancellationToken,
    ) -> Self {
        Self {
            coordinator,
            socket_path,
            cancel_token,
            read_resolver: Arc::new(NoopMountReadResolver),
        }
    }

    /// Provide credential and replica-aware read resolution for mount requests.
    #[must_use]
    pub fn with_read_resolver(mut self, resolver: Arc<dyn MountReadResolver>) -> Self {
        self.read_resolver = resolver;
        self
    }

    /// Run the IPC server, accepting connections until cancelled.
    ///
    /// This method binds the Unix socket and enters the accept loop.
    /// Each connection is handled in a separate tokio task.
    pub async fn run(&self) -> std::io::Result<()> {
        self.run_with_bound_hook(|| {}).await
    }

    /// Run the IPC server and invoke `on_bound` once the socket is bound.
    ///
    /// Coordinator daemon readiness depends on the socket accepting
    /// connections, not merely on coordinator state initialization.
    pub async fn run_with_bound_hook<F>(&self, on_bound: F) -> std::io::Result<()>
    where
        F: FnOnce(),
    {
        // Remove stale socket file if present. Only remove actual sockets
        // or empty files (stale socket artifacts), not regular files/dirs.
        if self.socket_path.exists()
            && let Ok(meta) = tokio::fs::metadata(&self.socket_path).await
        {
            let ft = meta.file_type();
            if ft.is_socket() || (ft.is_file() && meta.len() == 0) {
                let _ = tokio::fs::remove_file(&self.socket_path).await;
            }
        }

        let listener = UnixListener::bind(&self.socket_path)?;
        info!(path = %self.socket_path.display(), "IPC server listening");
        on_bound();

        let mut connections = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                Some(result) = connections.join_next() => {
                    if let Err(error) = result {
                        warn!(%error, "IPC connection task failed");
                    }
                }
                () = self.cancel_token.cancelled() => {
                    info!("IPC server shutting down");
                    break;
                }
                accept_result = listener.accept() => {
                    match accept_result {
                        Ok((stream, _addr)) => {
                            debug!("accepted IPC connection");
                            let coordinator = Arc::clone(&self.coordinator);
                            let read_resolver = Arc::clone(&self.read_resolver);
                            let cancel = self.cancel_token.clone();
                            connections.spawn(async move {
                                if let Err(e) = handle_connection(
                                    stream,
                                    coordinator,
                                    read_resolver,
                                    cancel,
                                )
                                .await
                                {
                                    debug!(error = %e, "IPC connection ended");
                                }
                            });
                        }
                        Err(e) => {
                            error!(error = %e, "failed to accept IPC connection");
                        }
                    }
                }
            }
        }

        // Cancelling stops idle reads, not accepted operations or final replies.
        // Returning early could release mount/cache ownership under those tasks.
        drop(listener);
        while let Some(result) = connections.join_next().await {
            if let Err(error) = result {
                warn!(%error, "IPC connection task failed during shutdown");
            }
        }
        let _ = tokio::fs::remove_file(&self.socket_path).await;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Connection handler
// ---------------------------------------------------------------------------

/// Handle a single client connection.
///
/// Reads newline-delimited JSON requests, dispatches each to the coordinator,
/// and writes JSON responses back. Closes the connection after 30s of
/// inactivity.
async fn handle_connection(
    stream: tokio::net::UnixStream,
    coordinator: Arc<Mutex<Coordinator>>,
    read_resolver: Arc<dyn MountReadResolver>,
    cancel_token: CancellationToken,
) -> std::io::Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();

    loop {
        let line = tokio::select! {
            () = cancel_token.cancelled() => {
                debug!("connection closed: server shutting down");
                return Ok(());
            }
            result = timeout(IDLE_TIMEOUT, lines.next_line()) => {
                match result {
                    Ok(Ok(Some(line))) => line,
                    Ok(Ok(None)) => {
                        // Client closed the connection.
                        debug!("client disconnected");
                        return Ok(());
                    }
                    Ok(Err(e)) => {
                        warn!(error = %e, "read error on IPC connection");
                        return Err(e);
                    }
                    Err(_) => {
                        // Idle timeout expired.
                        debug!("closing idle IPC connection after 30s");
                        return Ok(());
                    }
                }
            }
        };

        // Parse the request.
        let request: IpcRequest = match serde_json::from_str(&line) {
            Ok(req) => req,
            Err(e) => {
                let response = IpcResponse::err(format!("invalid request: {e}"));
                write_response(&mut writer, &response).await?;
                continue;
            }
        };

        // Dispatch the request.
        let response = dispatch_request(&coordinator, &read_resolver, request).await;

        // Write the response.
        write_response(&mut writer, &response).await?;
    }
}

/// Serialize and write a response as a single JSON line.
async fn write_response(
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    response: &IpcResponse,
) -> std::io::Result<()> {
    let mut json = serde_json::to_string(response)
        .map_err(|e| std::io::Error::other(format!("serialize error: {e}")))?;
    json.push('\n');
    timeout(IDLE_TIMEOUT, async {
        writer.write_all(json.as_bytes()).await?;
        writer.flush().await
    })
    .await
    .map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::TimedOut, "IPC response write timed out")
    })?
}

// ---------------------------------------------------------------------------
// Request dispatch
// ---------------------------------------------------------------------------

/// Dispatch a parsed request to the appropriate handler.
async fn dispatch_request(
    coordinator: &Arc<Mutex<Coordinator>>,
    read_resolver: &Arc<dyn MountReadResolver>,
    request: IpcRequest,
) -> IpcResponse {
    match request {
        IpcRequest::Mount {
            remote,
            mountpoint,
            r#ref,
            read_only,
            no_refresh,
        } => {
            handle_mount(
                coordinator,
                read_resolver,
                remote,
                mountpoint,
                r#ref,
                read_only,
                no_refresh,
            )
            .await
        }
        IpcRequest::Unmount { mountpoint } => handle_unmount(coordinator, mountpoint).await,
        IpcRequest::List => handle_list(coordinator).await,
        IpcRequest::Status { mountpoint } => handle_status(coordinator, mountpoint).await,
        IpcRequest::Refresh { mountpoint } => handle_refresh(coordinator, mountpoint).await,
        IpcRequest::SwitchRef { mountpoint, r#ref } => {
            handle_switch_ref(coordinator, mountpoint, r#ref).await
        }
        IpcRequest::Invalidate { mountpoint, paths } => {
            handle_invalidate(coordinator, mountpoint, paths).await
        }
        IpcRequest::DiffOverlay { mountpoint } => {
            handle_diff_overlay(coordinator, mountpoint).await
        }
        IpcRequest::ExportOverlay {
            mountpoint,
            destination,
        } => handle_export_overlay(coordinator, mountpoint, destination).await,
        IpcRequest::ResetOverlay { mountpoint } => {
            handle_reset_overlay(coordinator, mountpoint).await
        }
        IpcRequest::CommitOverlay {
            mountpoint,
            message,
            push,
        } => handle_commit_overlay(coordinator, mountpoint, message, push).await,
        IpcRequest::Ping => handle_ping(coordinator).await,
        IpcRequest::Health => handle_health(coordinator).await,
        IpcRequest::Shutdown => handle_shutdown(coordinator).await,
    }
}

// ---------------------------------------------------------------------------
// Operation handlers (stubs — full implementation in later tasks)
// ---------------------------------------------------------------------------

/// Handle a mount request.
///
/// Runs the full mount pipeline (clone → snapshot → overlay → FUSE mount)
/// and registers the result with the coordinator.
async fn handle_mount(
    coordinator: &Arc<Mutex<Coordinator>>,
    read_resolver: &Arc<dyn MountReadResolver>,
    remote: String,
    mountpoint: String,
    ref_name: String,
    read_only: bool,
    no_refresh: bool,
) -> IpcResponse {
    let read_context = match read_resolver.resolve(&remote).await {
        Ok(context) => context,
        Err(error) => return IpcResponse::err(format!("read layout resolution failed: {error}")),
    };
    if crab_git::CrabUrl::parse(&remote).is_ok() && read_context.is_none() {
        return IpcResponse::err(
            "object-store read layout unavailable for remote mount".to_owned(),
        );
    }

    // Compute cache directory from the remote URL.
    let cache_dir = match clone_cache::cache_dir_for_url(&remote) {
        Ok(dir) => dir,
        Err(e) => return IpcResponse::err(format!("failed to compute cache dir: {e}")),
    };

    let mountpoint_buf = PathBuf::from(&mountpoint);
    let (reservation, cancel_token, chunk_cache) = {
        let mut coord = coordinator.lock().await;
        let reservation = match coord.reserve_mount(&mountpoint_buf, &cache_dir) {
            Ok(reservation) => reservation,
            Err(e) => return IpcResponse::err(format!("{e}")),
        };
        (
            reservation,
            coord.child_cancel_token(),
            Arc::clone(coord.chunk_cache()),
        )
    };
    let cache_lock = match clone_cache::MountCacheLock::acquire(&cache_dir) {
        Ok(lock) => lock,
        Err(e) => {
            release_mount_reservation(coordinator, reservation).await;
            return IpcResponse::err(format!("{e}"));
        }
    };

    let git_dir = match clone_cache::git_dir(&cache_dir) {
        Ok(git_dir) => git_dir,
        Err(error) => {
            release_mount_reservation(coordinator, reservation).await;
            return IpcResponse::err(format!("{error}"));
        }
    };

    // If the caller asked for HEAD, pass None so the pipeline resolves
    // HEAD naturally; otherwise pass the explicit ref.
    let ref_name_for_config = if ref_name == "HEAD" {
        None
    } else {
        Some(ref_name.clone())
    };

    let pipeline_config = PipelineConfig {
        source: remote.clone(),
        git_dir: git_dir.clone(),
        git_metadata: crate::pipeline::GitMetadataOwnership::Mount,
        ref_name: ref_name_for_config,
        read_only,
        cache_dir: cache_dir.clone(),
        cancel_token: cancel_token.clone(),
    };

    // Clone config for use after pipeline consumes the original.
    let mut config_for_handle = pipeline_config.clone();

    let mut pipeline = MountPipelineBuilder::new(pipeline_config).with_chunk_cache(chunk_cache);
    let catalog = read_context
        .as_ref()
        .map(|context| Arc::clone(&context.catalog));
    if let Some(context) = read_context {
        pipeline = pipeline.with_read_context(context);
    }

    let output = match pipeline.execute() {
        Ok(o) => o,
        Err(e) => {
            if let Some(catalog) = catalog
                && let Err(cleanup) = catalog.shutdown().await
            {
                tracing::warn!(%cleanup, "failed to release rejected mount capture");
            }
            release_mount_reservation(coordinator, reservation).await;
            return IpcResponse::err(format!("pipeline failed: {e}"));
        }
    };

    let head_oid = output.head_oid.clone();

    // Update the config to track the resolved ref (e.g. refs/heads/main)
    // rather than "HEAD", so the refresh loop polls the right remote ref.
    config_for_handle.ref_name = Some(output.head_ref.clone());

    // Create .crab directory for PID file storage.
    let crab_dir = cache_dir.join(".crab");
    if let Err(e) = std::fs::create_dir_all(&crab_dir) {
        cancel_token.cancel();
        output.engine.shutdown_background().await;
        release_mount_reservation(coordinator, reservation).await;
        return IpcResponse::err(format!("failed to create .crab dir: {e}"));
    }

    // Mount FUSE.
    let mount_config = MountConfig {
        mountpoint: PathBuf::from(&mountpoint),
        git_dir: git_dir.to_string_lossy().into_owned(),
        write_pid: true,
        crab_dir,
        read_only,
    };

    let rt_handle = tokio::runtime::Handle::current();
    let mounted = match mount::mount(
        &mount_config,
        Arc::clone(&output.resolver),
        Arc::clone(&output.engine),
        rt_handle,
    ) {
        Ok(s) => s,
        Err(e) => {
            cancel_token.cancel();
            output.engine.shutdown_background().await;
            release_mount_reservation(coordinator, reservation).await;
            return IpcResponse::err(format!("FUSE mount failed: {e}"));
        }
    };
    let invalidation_index = mounted.invalidation_index.clone();

    let bg_session = match mounted.session.spawn() {
        Ok(s) => s,
        Err(e) => {
            cancel_token.cancel();
            output.engine.shutdown_background().await;
            release_mount_reservation(coordinator, reservation).await;
            return IpcResponse::err(format!("FUSE background session failed: {e}"));
        }
    };

    // Spawn refresh loop if not read-only and not explicitly disabled.
    let refresh_handle = if !read_only && !no_refresh {
        pipeline::spawn_refresh_loop(
            &output,
            &config_for_handle,
            Path::new(&mountpoint),
            std::time::Duration::from_secs(30),
        )
    } else {
        None
    };

    // Register with coordinator.
    let handle = MountHandle {
        resolver: Arc::clone(&output.resolver),
        engine: Arc::clone(&output.engine),
        hydration: Arc::clone(&output.hydration),
        pipeline_output: output,
        config: config_for_handle,
        fuse_session: Some(bg_session),
        refresh_handle,
        invalidation_index: Some(invalidation_index),
        cancel_token,
        _cache_lock: Some(cache_lock),
    };

    let registration_failure = {
        let mut coord = coordinator.lock().await;
        coord.add_reserved_mount(reservation, handle).err()
    };
    if let Some(failure) = registration_failure {
        let error = failure.error.to_string();
        let failed_handle = failure.handle;
        failed_handle.cancel_token.cancel();
        let cleanup = unmount_removed_mount(failed_handle, &mountpoint_buf).await;
        let cleanup_suffix = cleanup
            .err()
            .map(|e| format!("; cleanup failed: {e}"))
            .unwrap_or_default();
        return IpcResponse::err(format!("failed to register mount: {error}{cleanup_suffix}"));
    }

    IpcResponse::mount_ok(mountpoint, std::process::id(), Some(head_oid))
}

async fn release_mount_reservation(
    coordinator: &Arc<Mutex<Coordinator>>,
    reservation: MountReservation,
) {
    coordinator
        .lock()
        .await
        .release_mount_reservation(reservation);
}

/// Handle an unmount request.
async fn handle_unmount(coordinator: &Arc<Mutex<Coordinator>>, mountpoint: String) -> IpcResponse {
    let mp = PathBuf::from(&mountpoint);
    let handle = {
        let mut coord = coordinator.lock().await;
        match coord.take_mount(&mp) {
            Ok(handle) => handle,
            Err(e) => return IpcResponse::err(format!("{e}")),
        }
    };

    let unmount_result = unmount_removed_mount(handle, &mp).await;
    coordinator.lock().await.finish_mount_removal();

    match unmount_result {
        Ok(()) => IpcResponse::ok(),
        Err(e) => IpcResponse::err(format!("{e}")),
    }
}

/// Handle a list request.
async fn handle_list(coordinator: &Arc<Mutex<Coordinator>>) -> IpcResponse {
    let coord = coordinator.lock().await;
    let mounts: Vec<MountInfo> = coord
        .list_mountpoints()
        .into_iter()
        .map(|mp| {
            let handle = coord.get_mount(mp);
            MountInfo {
                mountpoint: mp.display().to_string(),
                remote: handle.map(|h| h.config.source.clone()).unwrap_or_default(),
                r#ref: handle
                    .and_then(|h| h.config.ref_name.clone())
                    .unwrap_or_default(),
                read_only: handle.is_some_and(|h| h.config.read_only),
            }
        })
        .collect();

    IpcResponse::list_ok(mounts)
}

/// Handle a status request.
async fn handle_status(coordinator: &Arc<Mutex<Coordinator>>, mountpoint: String) -> IpcResponse {
    let coord = coordinator.lock().await;
    let mp = Path::new(&mountpoint);

    match coord.get_mount(mp) {
        Some(handle) => {
            let status = MountStatus {
                mountpoint: mountpoint.clone(),
                remote: handle.config.source.clone(),
                r#ref: handle
                    .config
                    .ref_name
                    .clone()
                    .or_else(|| handle.resolver.head().map(|head| head.1))
                    .unwrap_or_default(),
                read_only: handle.config.read_only,
                head_oid: handle.resolver.head().map(|head| head.0),
                pid: Some(std::process::id()),
            };
            IpcResponse::status_ok(status)
        }
        None => IpcResponse::err(format!("mount not found: {mountpoint}")),
    }
}

/// Handle a refresh request.
///
/// Triggers an immediate git fetch + snapshot rebuild for the specified mount.
/// Returns the new HEAD OID on success.
async fn handle_refresh(coordinator: &Arc<Mutex<Coordinator>>, mountpoint: String) -> IpcResponse {
    let mut coord = coordinator.lock().await;
    let mp = Path::new(&mountpoint);

    if !coord.has_mount(mp) {
        return IpcResponse::err(format!("mount not found: {mountpoint}"));
    }

    match coord.refresh_mount(mp).await {
        Ok(head_oid) => {
            let mut resp = IpcResponse::ok();
            resp.mountpoint = Some(mountpoint);
            resp.head_oid = Some(head_oid);
            resp
        }
        Err(e) => IpcResponse::err(format!("refresh failed: {e}")),
    }
}

/// Handle a switch_ref request.
///
/// Fetches the new ref, rebuilds snapshot, reconciles overlay, and swaps
/// the resolver's generation. Returns the new HEAD OID on success.
async fn handle_switch_ref(
    coordinator: &Arc<Mutex<Coordinator>>,
    mountpoint: String,
    ref_name: String,
) -> IpcResponse {
    let mut coord = coordinator.lock().await;
    let mp = Path::new(&mountpoint);

    if !coord.has_mount(mp) {
        return IpcResponse::err(format!("mount not found: {mountpoint}"));
    }

    match coord.switch_mount_ref(mp, &ref_name).await {
        Ok(head_oid) => {
            let mut resp = IpcResponse::ok();
            resp.mountpoint = Some(mountpoint);
            resp.head_oid = Some(head_oid);
            resp
        }
        Err(e) => IpcResponse::err(format!("switch_ref failed: {e}")),
    }
}

/// Handle an invalidate request for out-of-band overlay changes.
async fn handle_invalidate(
    coordinator: &Arc<Mutex<Coordinator>>,
    mountpoint: String,
    paths: Vec<String>,
) -> IpcResponse {
    let coord = coordinator.lock().await;
    let mp = Path::new(&mountpoint);

    match coord.invalidate_mount_paths(mp, &paths) {
        Ok(()) => IpcResponse::ok(),
        Err(e) => IpcResponse::err(format!("invalidate failed: {e}")),
    }
}

/// Handle a mounted overlay diff request.
async fn handle_diff_overlay(
    coordinator: &Arc<Mutex<Coordinator>>,
    mountpoint: String,
) -> IpcResponse {
    let (engine, overlay, _) = {
        let coord = coordinator.lock().await;
        match coord.overlay_inspection_target(Path::new(&mountpoint)) {
            Ok(target) => target,
            Err(error) => return IpcResponse::err(format!("diff failed: {error}")),
        }
    };
    match crate::mount_runtime::inspect_overlay_runtime(engine, overlay, PathBuf::from(&mountpoint))
        .await
    {
        Ok(diff) => {
            let mut response = IpcResponse::ok();
            response.mountpoint = Some(mountpoint);
            response.overlay_diff = Some(diff);
            response
        }
        Err(e) => IpcResponse::err(format!("diff failed: {e}")),
    }
}

async fn handle_export_overlay(
    coordinator: &Arc<Mutex<Coordinator>>,
    mountpoint: String,
    destination: PathBuf,
) -> IpcResponse {
    let (engine, overlay, cache_dir) = {
        let coord = coordinator.lock().await;
        match coord.overlay_inspection_target(Path::new(&mountpoint)) {
            Ok(target) => target,
            Err(error) => return IpcResponse::err(format!("export failed: {error}")),
        }
    };
    match crate::mount_runtime::export_overlay_runtime(
        engine,
        overlay,
        cache_dir,
        PathBuf::from(&mountpoint),
        destination,
    )
    .await
    {
        Ok(diff) => {
            let mut response = IpcResponse::ok();
            response.mountpoint = Some(mountpoint);
            response.overlay_diff = Some(diff);
            response
        }
        Err(error) => IpcResponse::err(format!("export failed: {error}")),
    }
}

/// Handle a mounted overlay reset request.
async fn handle_reset_overlay(
    coordinator: &Arc<Mutex<Coordinator>>,
    mountpoint: String,
) -> IpcResponse {
    let mp = Path::new(&mountpoint);
    let target = {
        let coord = coordinator.lock().await;
        match coord.overlay_reset_target(mp) {
            Ok(target) => target,
            Err(e) => return IpcResponse::err(format!("reset failed: {e}")),
        }
    };

    match Coordinator::reset_overlay_target(target).await {
        Ok(diff) => {
            let mut response = IpcResponse::ok();
            response.mountpoint = Some(mountpoint);
            response.overlay_diff = Some(diff);
            response
        }
        Err(e) => IpcResponse::err(format!("reset failed: {e}")),
    }
}

/// Commit a mounted overlay while the live engine owns the generation swap.
async fn handle_commit_overlay(
    coordinator: &Arc<Mutex<Coordinator>>,
    mountpoint: String,
    message: String,
    push: bool,
) -> IpcResponse {
    let target = {
        let coord = coordinator.lock().await;
        match coord.overlay_commit_target(Path::new(&mountpoint)) {
            Ok(target) => target,
            Err(error) => return IpcResponse::err(format!("commit failed: {error}")),
        }
    };
    let engine = Arc::clone(&target.engine);
    match engine
        .run_control(async move {
            let reset =
                crate::mount_runtime::begin_mount_update(&target.engine, &target.mountpoint)
                    .await?;
            let mut output = target.output.clone();
            let result = crate::mount_runtime::commit_mount_runtime(
                &mut output,
                &target.config,
                &reset,
                message,
                push,
            )
            .await?;
            if result.commit_oid.is_some() {
                let paths = result
                    .diff
                    .changes
                    .iter()
                    .map(|change| change.path.clone())
                    .collect::<Vec<_>>();
                target.invalidate(&paths);
            }
            let mut response = IpcResponse::ok();
            response.mountpoint = Some(mountpoint);
            response.head_oid.clone_from(&result.commit_oid);
            response.overlay_commit_result = Some(result);
            Ok(response)
        })
        .await
    {
        Ok(response) => response,
        Err(error) => IpcResponse::err(format!("commit failed: {error}")),
    }
}

/// Handle a ping request.
///
/// Responds with the coordinator's PID and uptime. This is a lightweight
/// liveness check that should complete well within 100ms.
async fn handle_ping(coordinator: &Arc<Mutex<Coordinator>>) -> IpcResponse {
    let coord = coordinator.lock().await;
    let pid = std::process::id();
    let uptime_secs = coord.uptime_secs();
    IpcResponse::ping_ok(pid, uptime_secs)
}

/// Handle a health request.
///
/// Responds with detailed coordinator state: mount count, cache size,
/// hydration queue depth, worker count, and uptime.
async fn handle_health(coordinator: &Arc<Mutex<Coordinator>>) -> IpcResponse {
    let coord = coordinator.lock().await;
    let pid = std::process::id();
    let uptime_secs = coord.uptime_secs();
    let mount_count = coord.mount_count();
    let cache_size_bytes = coord.cache_size_bytes();
    let hydration_workers = coord.hydration_workers();
    // Hydration queue depth requires iterating mounts; for now report 0
    // since the coordinator doesn't aggregate per-mount hydration queues.
    let hydration_queue_depth = 0;

    IpcResponse::health_ok(
        pid,
        uptime_secs,
        mount_count,
        cache_size_bytes,
        hydration_queue_depth,
        hydration_workers,
    )
}

/// Handle a shutdown request.
///
/// Responds with `{"ok": true}` and then cancels the coordinator's
/// cancellation token to initiate graceful shutdown.
async fn handle_shutdown(coordinator: &Arc<Mutex<Coordinator>>) -> IpcResponse {
    let coord = coordinator.lock().await;
    info!("shutdown requested via IPC");
    coord.cancel_token().cancel();
    IpcResponse::ok()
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
#[path = "ipc_server_tests.rs"]
mod tests;
