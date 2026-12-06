use crab_server::{Config, Result, catalog::CatalogStore};
use tokio_util::sync::CancellationToken;

pub(super) async fn run(config: &Config, owner: &str, name: &str) -> Result<()> {
    let root = CatalogStore::with_config(config, async |catalog| {
        let cancel = CancellationToken::new();
        #[cfg(unix)]
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        #[cfg(unix)]
        let termination = terminate.recv();
        #[cfg(not(unix))]
        let termination = std::future::pending::<()>();
        let shutdown = async {
            tokio::select! {
                signal = tokio::signal::ctrl_c() => signal,
                _ = termination => Ok(()),
            }
        };
        finish_on_shutdown(
            catalog.upgrade_repository_format(owner, name, &cancel),
            &cancel,
            shutdown,
        )
        .await
    })
    .await?;
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "owner": owner,
            "name": name,
            "format": root.record().root().format(),
            "repository_id": root.record().root().repository_id(),
            "root_digest": root.record().digest(),
            "ref_epoch": root.record().root().ref_epoch(),
        }))?
    );
    Ok(())
}

pub(super) async fn finish_on_shutdown(
    upgrade: impl std::future::Future<
        Output = std::result::Result<
            crab_metadata::capsule_protocol::RootSnapshot,
            crab_server::catalog::CatalogError,
        >,
    >,
    cancel: &CancellationToken,
    shutdown: impl std::future::Future<Output = std::io::Result<()>>,
) -> Result<crab_metadata::capsule_protocol::RootSnapshot> {
    tokio::pin!(upgrade);
    tokio::select! {
        result = &mut upgrade => Ok(result?),
        signal = shutdown => {
            cancel.cancel();
            // Dropping the operation could abandon admission/reader cleanup.
            // Cancellation requests a stop; its future still owns the drain.
            let result = upgrade.await;
            if let Err(error) = signal {
                tracing::warn!(%error, "shutdown signal observation failed; repository upgrade drained");
            }
            Ok(result?)
        }
    }
}
