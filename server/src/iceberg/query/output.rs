//! Immutable private objects per SQL attempt, with authenticated range reads.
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

pub(super) fn path(
    repo: &Repository,
    run: Uuid,
    lease: Uuid,
    part: usize,
) -> object_store::path::Path {
    let mut key = format!("sql-results/v1/{run}/{lease}");
    if part > 0 {
        key.push_str(&format!("-{part}"));
    }
    repo.layout.repo_path(&key)
}

pub(super) fn cipher(server: &Server) -> XChaCha20Poly1305 {
    let key = blake3::derive_key("Crab Server private SQL results v1", &server.cursor_key);
    XChaCha20Poly1305::new((&key).into())
}

pub(super) fn context(owner: &str, run: Uuid, lease: Uuid, ordinal: usize) -> String {
    format!("{owner}/{run}/{lease}/{ordinal}")
}

pub(super) async fn store(
    catalog: &Catalog,
    attempt: Attempt,
    export: &[u8],
    cancel: &CancellationToken,
) -> Result<Manifest, CatalogError> {
    let repo = &catalog.repository;
    let actor = app::actor(&catalog.principal).map_err(super::super::app_failure)?;
    let owner = history::owner(repo, &actor)?;
    let mut pages = result_pages::pages(export.to_vec(), None).await?.0;
    let size = export.len() + OVERHEAD + pages.iter().map(|p| p.len() + OVERHEAD).sum::<usize>();
    // A repeated dictionary can expand the page index. Split that export
    // on demand instead of exceeding the reservation.
    if size > 16 << 20 {
        pages.clear();
    }
    let mut frames = vec![export.to_vec()];
    frames.extend(pages);
    if cancel.is_cancelled() {
        return Err(busy());
    }
    let streams = frames
        .iter()
        .map(|p| Stream {
            bytes: p.len(),
            digest: blake3::hash(p).to_hex().to_string(),
        })
        .collect();
    let (run, _) = put(catalog, attempt, &owner, 0, 0, frames).await?;
    authorize(catalog).await?;
    Ok(Manifest {
        run,
        lease: attempt.lease,
        streams,
        index: None,
    })
}

pub(super) async fn put(
    catalog: &Catalog,
    attempt: Attempt,
    owner: &str,
    part: usize,
    first: usize,
    frames: Vec<Vec<u8>>,
) -> Result<(Uuid, String), CatalogError> {
    let server = &catalog.server;
    let repo = &catalog.repository;
    let bytes = frames.iter().map(|p| p.len() + OVERHEAD).sum();
    let Outcome::Reserved(run) =
        change(server, repo, attempt, Action::ReserveOutput { bytes, part }).await?
    else {
        return Err(busy());
    };
    let lease = attempt.lease;
    let key = path(repo, run, lease, part);
    let digest = put_frames(
        repo,
        &key,
        cipher(server),
        owner,
        (run, lease),
        first,
        frames,
    )
    .await?;
    Ok((run, digest))
}

async fn put_frames(
    repo: &Repository,
    key: &object_store::path::Path,
    cipher: XChaCha20Poly1305,
    owner: &str,
    (run, lease): (Uuid, Uuid),
    first: usize,
    frames: Vec<Vec<u8>>,
) -> Result<String, CatalogError> {
    let bytes = frames.iter().map(|p| p.len() + OVERHEAD).sum();
    let owner = owner.to_owned();
    let (data, digest) = tokio::task::spawn_blocking(move || {
        let mut data = Vec::with_capacity(bytes);
        for (offset, frame) in frames.into_iter().enumerate() {
            let nonce: [u8; 24] = rand::random();
            let aad = context(&owner, run, lease, first + offset);
            let sealed = cipher
                .encrypt(
                    XNonce::from_slice(&nonce),
                    Payload {
                        msg: &frame,
                        aad: aad.as_bytes(),
                    },
                )
                .map_err(|_| busy())?;
            data.extend(nonce);
            data.extend(sealed);
        }
        let digest = blake3::hash(&data).to_hex().to_string();
        Ok::<_, CatalogError>((data, digest))
    })
    .await
    .map_err(|_| busy())??;
    let created = tokio::time::timeout(
        Duration::from_secs(30),
        repo.store.put_if_absent_verified(key, data.into()),
    )
    .await
    .map_err(|_| busy())?
    .map_err(super::super::storage_failure)?;
    if !created {
        return Err(busy());
    }
    Ok(digest)
}

pub(crate) async fn put_dataset(
    repo: &Repository,
    run: Uuid,
    lease: Uuid,
    key: &[u8; 32],
    frames: Vec<Vec<u8>>,
) -> Result<(), CatalogError> {
    let path = path(repo, run, lease, 0);
    let owner = format!("dataset/{}", repo.id);
    put_frames(
        repo,
        &path,
        XChaCha20Poly1305::new(key.into()),
        &owner,
        (run, lease),
        0,
        frames,
    )
    .await?;
    Ok(())
}

pub(crate) async fn read_dataset(
    repo: &Repository,
    run: Uuid,
    lease: Uuid,
    key: &[u8; 32],
    bytes: usize,
    preview: Option<usize>,
    first_only: bool,
) -> Result<Vec<u8>, CatalogError> {
    let path = path(repo, run, lease, 0);
    let bytes = if first_only {
        preview.unwrap_or(bytes)
    } else {
        bytes
    };
    let data = if first_only && preview.is_some() {
        repo.store.range_get(&path, 0..bytes as u64).await
    } else {
        repo.store.get_immutable_bounded(&path, bytes as u64).await
    }
    .map_err(super::super::storage_failure)?;
    if data.len() != bytes {
        return Err(busy());
    }
    let cipher = XChaCha20Poly1305::new(key.into());
    let owner = format!("dataset/{}", repo.id);
    tokio::task::spawn_blocking(move || {
        let (prefix, suffix) = data
            .split_at_checked(preview.unwrap_or(bytes))
            .ok_or_else(busy)?;
        let mut output = open(&cipher, &context(&owner, run, lease, 0), prefix)?;
        if !suffix.is_empty() {
            output.extend(open(&cipher, &context(&owner, run, lease, 1), suffix)?);
        }
        Ok(output)
    })
    .await
    .map_err(|_| busy())?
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
    let data = range(server, repo, owner, manifest, 0, offset..end).await?;
    let cipher = cipher(server);
    let aad = context(owner, manifest.run, manifest.lease, ordinal);
    let expected = stream.digest.clone();
    tokio::task::spawn_blocking(move || {
        let bytes = open(&cipher, &aad, &data)?;
        if blake3::hash(&bytes).to_hex().as_str() != expected {
            return Err(busy());
        }
        Ok(bytes)
    })
    .await
    .map_err(|_| busy())?
}

pub(super) fn open(
    cipher: &XChaCha20Poly1305,
    aad: &str,
    data: &[u8],
) -> Result<Vec<u8>, CatalogError> {
    let (nonce, msg) = data.split_at_checked(24).ok_or_else(busy)?;
    cipher
        .decrypt(
            XNonce::from_slice(nonce),
            Payload {
                msg,
                aad: aad.as_bytes(),
            },
        )
        .map_err(|_| busy())
}

pub(super) async fn range(
    server: &Server,
    repo: &Repository,
    owner: &str,
    manifest: &Manifest,
    part: usize,
    range: std::ops::Range<usize>,
) -> Result<bytes::Bytes, CatalogError> {
    let offset = range.start;
    let end = range.end;
    let key = path(repo, manifest.run, manifest.lease, part);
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
    Ok(data)
}

pub(super) async fn cleanup(server: &Server, repo: &Repository, due: Vec<(Uuid, Uuid, usize)>) {
    for (run, lease, part) in due {
        let key = path(repo, run, lease, part);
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
            Action::RemovedOutput { run, part },
        )
        .await
        .is_ok()
        {
            continue;
        }
        tracing::warn!(repository=%repo.id, %run, "SQL output cleanup deferred");
    }
}
