//! One immutable private object per SQL attempt, with authenticated range reads.
use super::*;
use crate::cells::repository::{
    iceberg_history::{State, Status},
    iceberg_outputs::{Manifest, OVERHEAD},
    iceberg_results::Stream,
};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};

fn path(repo: &Repository, run: Uuid, lease: Uuid) -> object_store::path::Path {
    repo.layout
        .repo_path(&format!("sql-results/v1/{run}/{lease}"))
}

fn cipher(server: &Server) -> XChaCha20Poly1305 {
    let key = blake3::derive_key("Crab Server private SQL results v1", &server.cursor_key);
    XChaCha20Poly1305::new((&key).into())
}

fn context(owner: &str, run: Uuid, lease: Uuid, ordinal: usize) -> String {
    format!("{owner}/{run}/{lease}/{ordinal}")
}

pub(super) async fn store(
    catalog: &Catalog,
    attempt: Attempt,
    export: &[u8],
    cancel: &CancellationToken,
) -> Result<Manifest, CatalogError> {
    let server = &catalog.server;
    let repo = &catalog.repository;
    let actor = app::actor(&catalog.principal).map_err(super::super::app_failure)?;
    let owner = history::owner(repo, &actor)?;
    let mut pages = result_pages::pages(export.to_vec(), None).await?.0;
    let size = export.len() + OVERHEAD + pages.iter().map(|p| p.len() + OVERHEAD).sum::<usize>();
    // A repeated dictionary can expand the page index. Split that export
    // on demand instead of exceeding the reservation.
    let bytes = if size > 16 << 20 {
        pages.clear();
        export.len() + OVERHEAD
    } else {
        size
    };
    let Outcome::Reserved(run) =
        change(server, repo, attempt, Action::ReserveOutput { bytes }).await?
    else {
        return Err(busy());
    };
    let lease = attempt.lease;
    let cipher = cipher(server);
    let export = export.to_vec();
    let (manifest, data) = tokio::task::spawn_blocking(move || {
        let mut data = Vec::with_capacity(bytes);
        let mut streams = Vec::new();
        for (ordinal, part) in std::iter::once(export).chain(pages).enumerate() {
            let nonce: [u8; 24] = rand::random();
            let aad = context(&owner, run, lease, ordinal);
            let sealed = cipher
                .encrypt(
                    XNonce::from_slice(&nonce),
                    Payload {
                        msg: &part,
                        aad: aad.as_bytes(),
                    },
                )
                .map_err(|_| busy())?;
            data.extend(nonce);
            data.extend(sealed);
            streams.push(Stream {
                bytes: part.len(),
                digest: blake3::hash(&part).to_hex().to_string(),
            });
        }
        Ok::<_, CatalogError>((
            Manifest {
                run,
                lease,
                streams,
            },
            data,
        ))
    })
    .await
    .map_err(|_| busy())??;
    if cancel.is_cancelled() {
        return Err(busy());
    }
    let key = path(repo, run, lease);
    let created = tokio::time::timeout(
        Duration::from_secs(30),
        repo.store.put_if_absent_verified(&key, data.into()),
    )
    .await
    .map_err(|_| busy())?
    .map_err(super::super::storage_failure)?;
    if !created {
        return Err(busy());
    }
    authorize(catalog).await?;
    Ok(manifest)
}

pub(super) async fn fetch(
    server: &Server,
    repo: &Repository,
    owner: &str,
    manifest: &Manifest,
    ordinal: usize,
) -> Result<Vec<u8>, CatalogError> {
    let stream = manifest
        .streams
        .get(ordinal)
        .ok_or_else(result_pages::invalid_page)?;
    let offset: usize = manifest.streams[..ordinal]
        .iter()
        .map(|s| s.bytes + OVERHEAD)
        .sum();
    let end = offset + stream.bytes + OVERHEAD;
    let key = path(repo, manifest.run, manifest.lease);
    let sealed = repo.store.range_get(&key, offset as u64..end as u64).await;
    // Deletion or expiry may have raced the GET. Check the owner again
    // before decrypting, including when the provider reports a missing key.
    let run = super::read::<Status>(server, repo, (owner.to_owned(), manifest.run))
        .await?
        .ok_or_else(|| CatalogError::NotFound("This result is no longer retained.".into()))?;
    history::check_result(&run)?;
    let data = sealed.map_err(super::super::storage_failure)?;
    if run.state != State::Completed || data.len() != end - offset {
        return Err(busy());
    }
    let cipher = cipher(server);
    let aad = context(owner, manifest.run, manifest.lease, ordinal);
    let expected = stream.digest.clone();
    tokio::task::spawn_blocking(move || {
        let (nonce, msg) = data.split_at(24);
        let bytes = cipher
            .decrypt(
                XNonce::from_slice(nonce),
                Payload {
                    msg,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| busy())?;
        if blake3::hash(&bytes).to_hex().as_str() != expected {
            return Err(busy());
        }
        Ok(bytes)
    })
    .await
    .map_err(|_| busy())?
}

pub(super) async fn cleanup(server: &Server, repo: &Repository, due: Vec<(Uuid, Uuid)>) {
    for (run, lease) in due {
        let key = path(repo, run, lease);
        let deletion = tokio::time::timeout(Duration::from_secs(3), repo.store.delete(&key)).await;
        if matches!(
            deletion,
            Ok(Ok(()) | Err(crab_storage::StorageError::NotFound { .. }))
        ) && change(
            server,
            repo,
            Attempt {
                request: run,
                lease,
            },
            Action::RemovedOutput { run },
        )
        .await
        .is_ok()
        {
            continue;
        }
        tracing::warn!(repository=%repo.id, %run, "SQL output cleanup deferred");
    }
}
