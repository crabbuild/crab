//! Standalone Unix supervision. Cluster orchestrators supervise `serve` directly.
use crab_server::{Config, Result};
use rustix::process::{Pid, Signal, kill_process};
use std::{io, path::Path, time::Duration};
use tokio::{
    process::Command,
    signal::unix::{SignalKind, signal},
    time::{Instant, sleep},
};

pub(super) async fn run(path: &Path, config: &Config) -> Result<()> {
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let stop = async {
        tokio::select! {
            _ = term.recv() => {},
            _ = interrupt.recv() => {},
        }
    };
    tokio::pin!(stop);
    let mut serve = Command::new(std::env::current_exe()?);
    serve.kill_on_drop(true).arg("--config").arg(path);
    // Pin the resolved address across restarts, including ECS discovery.
    // The lease checked by the parent must name the replacement's node.
    if let Some(host) = config.cells.peer_advertise.host_str() {
        serve.arg("--peer-advertise-host").arg(host);
    }
    if let Some(zone) = &config.cells.failure_zone {
        serve.arg("--cell-failure-zone").arg(zone);
    }
    serve.arg("serve");
    let mut failures = 0;
    loop {
        let started = Instant::now();
        let mut child = serve.spawn()?;
        let status = tokio::select! {
            biased;
            _ = &mut stop => {
                if let Some(pid) = child.id().and_then(|id| Pid::from_raw(id as i32))
                    && let Err(error) = kill_process(pid, Signal::TERM)
                    && error != rustix::io::Errno::SRCH
                {
                    return Err(io::Error::from(error).into());
                }
                let status = child.wait().await?;
                return if status.success() { Ok(()) } else { Err(io::Error::other(format!("serving process exited with {status}")).into()) };
            }
            result = child.wait() => result?,
        };
        if status.success() {
            return Ok(());
        }
        if status.code() != Some(i32::from(crate::FENCED)) {
            return Err(io::Error::other(format!("serving process exited with {status}")).into());
        }
        if started.elapsed() >= Duration::from_secs(300) {
            failures = 0;
        }
        // The old address space and every outstanding writer must be gone
        // before checking authority. Unreadable storage never permits startup.
        loop {
            if failures >= 6 {
                return Err(io::Error::other("Cellar lease recovery budget exhausted").into());
            }
            let delay = Duration::from_secs(1 << failures);
            failures += 1;
            tracing::warn!(failures, ?delay, "waiting to recover fenced Crab Server");
            let check = async {
                sleep(delay).await;
                config.wait_for_serving_lease_expiry().await
            };
            tokio::select! {
                biased;
                _ = &mut stop => return Ok(()),
                result = check => match result {
                    Ok(()) => break,
                    Err(error) => tracing::warn!(%error, "serving lease expiry not confirmed"),
                },
            }
        }
    }
}
