use super::super::{Intent, Jobs, MAX_JOB_BYTES, StorageError, load};
use super::{Coverage, Entry, Error, StorageRoot};
use futures_util::StreamExt;

pub(super) async fn inspect(
    root: &StorageRoot,
    source: &str,
    entries: &mut [Entry],
) -> Result<(), Error> {
    if entries.is_empty() {
        return Ok(());
    }
    for entry in entries.iter_mut() {
        let path = root.path(&format!(".crab/http-server/v1/git-imports/{}", entry.key));
        let (body, _) = root
            .store
            .get_with_etag_bounded(&path, MAX_JOB_BYTES)
            .await?;
        entry.source_digest = Some(blake3::hash(&body).to_hex().to_string());
    }
    let prefix = root.path(".crab/http-server/v2/git-imports/preparation");
    let mut receipts = root.store.list_stream(&prefix);
    let mut completed = vec![false; entries.len()];
    let mut chosen: Vec<Option<String>> = vec![None; entries.len()];
    while let Some(metadata) = receipts.next().await {
        let metadata = metadata?;
        let digest = metadata
            .location
            .filename()
            .and_then(|name| name.strip_suffix(".json"))
            .filter(|digest| super::super::valid_digest(digest))
            .ok_or(Error::Invalid(
                "Import preparation inventory key is invalid",
            ))?;
        if metadata.location != super::super::receipt_path(root, digest)? {
            return Err(Error::Invalid(
                "Import preparation inventory key is invalid",
            ));
        }
        let (intent, _) = load(root, digest).await?.ok_or(Error::Conflict)?;
        for retained in &intent.receipt.entries {
            let key = format!(
                "{}/{}.json",
                intent.receipt.query.origin.legacy_scope(),
                retained.job
            );
            let Some(index) = entries.iter().position(|entry| entry.key == key) else {
                continue;
            };
            if intent.receipt.complete {
                if completed[index] {
                    // Two completed copies cannot establish one original
                    // job's owner. Listing order must not choose its account.
                    return Err(Error::Conflict);
                }
                completed[index] = true;
            } else if completed[index]
                || chosen[index]
                    .as_deref()
                    .is_some_and(|prior| prior <= digest)
            {
                // An interrupted competing frame has no serving authority.
                // Prefer the completed copy, or one stable pending diagnostic.
                continue;
            }
            chosen[index] = Some(digest.into());
            entries[index].preparation = if intent.receipt.source != source {
                Coverage::SourceMismatch {
                    frame: digest.into(),
                }
            } else if entries[index].source_digest.as_ref() != Some(&retained.source_digest) {
                Coverage::SourceChanged {
                    frame: digest.into(),
                }
            } else if !intent.receipt.complete {
                Coverage::Pending {
                    frame: digest.into(),
                }
            } else {
                target(root, &intent, retained).await?
            };
        }
    }
    Ok(())
}

async fn target(
    root: &StorageRoot,
    intent: &Intent,
    entry: &super::super::Entry,
) -> Result<Coverage, Error> {
    let jobs = Jobs {
        root: root.clone(),
        scope: intent.target,
        viewer: None,
    };
    let body = match root
        .store
        .get_with_etag_bounded(&jobs.path(entry.job), MAX_JOB_BYTES)
        .await
    {
        Ok((body, _)) => body,
        Err(StorageError::NotFound { .. }) => {
            return Ok(Coverage::TargetMissing {
                frame: intent.receipt.digest.clone(),
            });
        }
        Err(error) => return Err(error.into()),
    };
    let document: super::super::Document = serde_json::from_slice(&body)?;
    if !document.valid(intent.target, entry.job)
        || document.destination != entry.destination
        || document.preparation.as_deref() != Some(intent.receipt.digest.as_str())
    {
        return Err(Error::Invalid(
            "Import preparation target no longer matches its receipt",
        ));
    }
    // A live worker may advance the target after preparation. Its current
    // scope/destination/receipt must agree; its old whole-document digest cannot.
    Ok(Coverage::Prepared {
        frame: intent.receipt.digest.clone(),
        destination: entry.destination,
    })
}
