use std::sync::Arc;

use cellar::sdk::ShutdownMode;
use tokio::net::TcpListener;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use uuid::Uuid;

use crate::{Config, Error, Result};

pub(crate) async fn with_maintenance<T>(
    config: &Config,
    run: impl AsyncFnOnce(Arc<super::CellClient>) -> Result<T>,
) -> Result<T> {
    std::fs::create_dir_all(&config.cells.data_dir)?;
    let local = tempfile::Builder::new()
        .prefix("crab-cellar-init-")
        .tempdir_in(&config.cells.data_dir)?;
    let public = TcpListener::bind("127.0.0.1:0").await?;
    let internal = TcpListener::bind("127.0.0.1:0").await?;
    let peer = TcpListener::bind((config.management_listen.ip(), 0)).await?;
    let address = peer.local_addr()?;
    let mut maintenance = config.clone();
    maintenance.cells.data_dir = local.path().to_owned();
    // The process has no persistent replica. Its acknowledged state must
    // reach object storage before it closes or releases a lease.
    maintenance.cells.durability = crate::CellDurabilityMode::Object;
    maintenance
        .cells
        .peer_advertise
        .set_port(Some(address.port()))
        .map_err(|_| Error::Config("maintenance Cellar peer address is invalid"))?;
    let tls = crate::peer::tls::LoadedPeerTls::load(&maintenance.cells)?;
    let work = TaskTracker::new();
    let stop = CancellationToken::new();
    let incoming = crate::peer::incoming(internal.local_addr()?, work.clone(), stop.clone())?;
    let transport = crate::peer::PeerTransport::start(&tls).await?;
    let node_name = format!("crab-maintenance-{}", Uuid::now_v7());
    let budget = crate::server::capacity::CellRuntimeBudget::from_resources(
        crate::resources::local_resources(local.path(), config.cells.local_disk_limit_bytes)?,
    )?;
    let started = super::runtime::start(
        &maintenance,
        public.local_addr()?,
        internal,
        node_name.clone(),
        transport.http.clone(),
        transport.stream_http.clone(),
        budget,
    )
    .await;
    let started = match started {
        Ok(started) => started,
        Err(error) => {
            let _retained = local.keep();
            let _ = transport.shutdown().await;
            return Err(error.into());
        }
    };
    let stopped = stop.clone();
    let peer = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
        axum::serve(tls.listener(peer), incoming)
            .with_graceful_shutdown(stopped.cancelled_owned())
            .await
    }));
    let result = run(started.client).await;
    let stopped = started
        .node
        .shutdown(ShutdownMode::Preserve)
        .await
        .map_err(super::Error::sdk)
        .and_then(super::runtime::finish_shutdown);
    stop.cancel();
    let peer_result = peer.await;
    work.close();
    work.wait().await;
    let transport_result = transport.shutdown().await;
    if let Err(error) = stopped {
        let _retained = local.keep();
        return Err(error.into());
    }
    peer_result??;
    transport_result?;
    wait_for_initializer_lease(config, &node_name).await?;
    result
}

async fn wait_for_initializer_lease(config: &Config, node: &str) -> Result<()> {
    let bucket = super::runtime::bucket(config, "crab-server")?;
    let ownership = cellar::ownership_store::BucketOwnership::new(
        bucket.clone(),
        bucket,
        node.to_owned(),
        String::new(),
    );
    let domain = cellar::sdk::ExecutionDomain::new(tokio::runtime::Handle::current());
    // Preserve closes the initializer safely without requiring a successor.
    // Its last lease must expire before the catalog sends serving traffic to it.
    let settled = domain
        .run(async {
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                loop {
                    let lease = ownership
                        .read_node_lease(node)
                        .await
                        .map_err(super::Error::sdk)?;
                    let now = cellar::ownership_store::now_ms();
                    let remaining = lease.map_or(0, |lease| lease.expires_ms.saturating_sub(now));
                    if remaining == 0 {
                        return Ok::<(), super::Error>(());
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(remaining.min(250))).await;
                }
            })
            .await
            .map_err(super::Error::sdk)?
        })
        .await;
    domain.shutdown().await;
    settled.map_err(super::Error::sdk)??;
    Ok(())
}
