use std::{io::Read, path::Path};

use crab_server::{
    Config, Result,
    catalog::{
        CatalogStore,
        import_recovery::{AbandonUnpublishedImport, InspectImportRecovery},
    },
};
use tokio_util::sync::CancellationToken;

pub(super) enum Operation {
    Inspect,
    Abandon,
}

pub(super) async fn run(config: &Config, input_file: &Path, operation: Operation) -> Result<()> {
    let mut body = Vec::new();
    std::fs::File::open(input_file)?
        .take(16 * 1024 + 1)
        .read_to_end(&mut body)?;
    if body.len() > 16 * 1024 {
        return Err(crab_server::Error::Config(
            "Import recovery input exceeds 16 KiB",
        ));
    }
    let value = CatalogStore::with_config(config, async move |catalog| {
        let cancel = CancellationToken::new();
        #[cfg(unix)]
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        #[cfg(unix)]
        let termination = terminate.recv();
        #[cfg(not(unix))]
        let termination = std::future::pending::<()>();
        let shutdown = async {
            tokio::select! { signal = tokio::signal::ctrl_c() => signal, _ = termination => Ok(()) }
        };
        let operation = async {
            match operation {
                Operation::Inspect => {
                    let input: InspectImportRecovery = serde_json::from_slice(&body)?;
                    Ok(serde_json::to_value(
                        catalog.inspect_import_recovery(input, &cancel).await?,
                    )?)
                }
                Operation::Abandon => {
                    let input: AbandonUnpublishedImport = serde_json::from_slice(&body)?;
                    Ok(serde_json::to_value(
                        catalog.abandon_unpublished_import(input, &cancel).await?,
                    )?)
                }
            }
        };
        drain_on_shutdown(operation, &cancel, shutdown).await
    })
    .await?;
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(())
}

pub(super) async fn drain_on_shutdown<T>(
    operation: impl std::future::Future<Output = Result<T>>,
    cancel: &CancellationToken,
    shutdown: impl std::future::Future<Output = std::io::Result<()>>,
) -> Result<T> {
    tokio::pin!(operation);
    tokio::select! {
        result = &mut operation => result,
        signal = shutdown => {
            cancel.cancel();
            // Cancellation requests a stop; the operation retains its sweep
            // and readback authority until it has drained and released them.
            let result = operation.await;
            if let Err(error) = signal { tracing::warn!(%error, "import recovery shutdown observation failed; operation drained"); }
            result
        }
    }
}
