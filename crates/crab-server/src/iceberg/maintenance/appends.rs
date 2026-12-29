//! A pull conflict supplies three repository-validated Git blobs. Only
//! independent additions to the exact same table can be combined.
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use crab_coordination::{GcFenceHeartbeat, GcFenceLease};
use serde::Serialize;

use super::compact::{self, File};
use crate::{
    auth::Principal,
    iceberg::{
        self, CatalogError,
        manifest_cache::Index,
        metadata::{Builder, TableMetadata},
        tree::{self, Pointer},
    },
    repository::Repository,
    server::Server,
};

#[derive(Serialize)]
pub(crate) struct Review {
    head_records: String,
    base_records: String,
    total_records: String,
    files: usize,
    resolution: Option<String>,
}

fn incompatible() -> CatalogError {
    CatalogError::BadRequest("Keep this conflict for manual review. Both branches must contain only independent appends to the same unpartitioned v2 Parquet table, with unchanged schema and settings.".into())
}

fn suffix(start: &TableMetadata, tip: &TableMetadata) -> Result<BTreeSet<i64>, CatalogError> {
    let added = tip
        .snapshots
        .strip_prefix(start.snapshots.as_slice())
        .ok_or_else(incompatible)?;
    let log = tip
        .snapshot_log
        .strip_prefix(start.snapshot_log.as_slice())
        .ok_or_else(incompatible)?;
    if added.is_empty() || added.len() != log.len() {
        return Err(incompatible());
    }
    let mut parent = start.current_snapshot_id;
    let mut sequence = start.last_sequence_number;
    let mut ids = BTreeSet::new();
    for (snapshot, entry) in added.iter().zip(log) {
        sequence = sequence.checked_add(1).ok_or_else(incompatible)?;
        if snapshot.parent_snapshot_id != parent
            || snapshot.operation() != "append"
            || snapshot.schema_id != Some(start.current_schema_id)
            || snapshot.sequence_number != sequence
            || entry.snapshot_id != snapshot.snapshot_id
        {
            return Err(incompatible());
        }
        parent = Some(snapshot.snapshot_id);
        ids.insert(snapshot.snapshot_id);
    }
    if tip.current_snapshot_id != parent || tip.last_sequence_number != sequence {
        return Err(incompatible());
    }

    // Normalize only fields an append can advance. Compare everything
    // else, including extensions and named refs, without interpreting it.
    let mut prior = tip.clone();
    prior.snapshots.truncate(start.snapshots.len());
    prior.snapshot_log.truncate(start.snapshot_log.len());
    prior.metadata_log.clone_from(&start.metadata_log);
    prior.current_snapshot_id = start.current_snapshot_id;
    prior.last_sequence_number = start.last_sequence_number;
    prior.last_updated_ms = start.last_updated_ms;
    let main = prior.refs.get_mut("main").ok_or_else(incompatible)?;
    if let Some(id) = start.current_snapshot_id {
        main.snapshot_id = id;
    } else if main.min_snapshots_to_keep.is_none()
        && main.max_snapshot_age_ms.is_none()
        && main.max_ref_age_ms.is_none()
    {
        prior.refs.remove("main");
    }
    if &prior != start {
        return Err(incompatible());
    }
    Ok(ids)
}

async fn inventory(
    index: &Index,
    repo: &Repository,
    table: &TableMetadata,
) -> Result<BTreeMap<String, File>, CatalogError> {
    if table.current_snapshot_id.is_none() && table.snapshots.is_empty() {
        return Ok(BTreeMap::new());
    }
    let snapshot = compact::eligible(table).ok_or_else(incompatible)?;
    let files = compact::files(index, repo, table, snapshot, 128)
        .await?
        .ok_or_else(incompatible)?;
    for path in files.keys() {
        iceberg::dependencies::key(repo.id, &repo.layout, &table.location, path)?;
    }
    Ok(files)
}

fn additions(
    original: &BTreeMap<String, File>,
    current: &BTreeMap<String, File>,
    ids: &BTreeSet<i64>,
) -> Result<i64, CatalogError> {
    if original
        .iter()
        .any(|(key, file)| current.get(key) != Some(file))
    {
        return Err(incompatible());
    }
    let mut seen = BTreeSet::new();
    let mut records = 0i64;
    for (path, file) in current {
        let id = file.snapshot.ok_or_else(incompatible)?;
        if !original.contains_key(path) {
            seen.insert(id);
            records = records.checked_add(file.rows).ok_or_else(incompatible)?;
        }
    }
    if &seen != ids {
        return Err(incompatible());
    }
    Ok(records)
}

pub(crate) async fn review(
    server: &Server,
    principal: &Principal,
    repo: &Repository,
    path: &str,
    blobs: [Vec<u8>; 3],
    stage: bool,
) -> Result<Review, CatalogError> {
    let _permit = server.iceberg.admit()?;
    let writer = iceberg::admit(server, principal, repo).await?;
    iceberg::writable(server, &writer, repo).await?;
    let [ancestor, head, base] = blobs.map(|bytes| Pointer::parse(repo.id, path, &bytes));
    let (ancestor, head, base) = (ancestor?, head?, base?);
    let index = Index::open(server.iceberg.cache.as_deref()).await;
    let start = iceberg::read_metadata(repo.id, &repo.layout, &ancestor, &index).await?;
    let current = iceberg::read_metadata(repo.id, &repo.layout, &head, &index).await?;
    let incoming = iceberg::read_metadata(repo.id, &repo.layout, &base, &index).await?;
    let ours = suffix(&start, &current)?;
    let theirs = suffix(&start, &incoming)?;
    let mut batches = BTreeSet::new();
    if !ours.is_disjoint(&theirs)
        || current
            .snapshots
            .iter()
            .chain(incoming.snapshots.iter().skip(start.snapshots.len()))
            .filter_map(|snapshot| snapshot.summary.get("crab.append-id"))
            .any(|id| !batches.insert(id))
    {
        return Err(incompatible());
    }
    let original = inventory(&index, repo, &start).await?;
    let retained = inventory(&index, repo, &current).await?;
    let mut incoming = inventory(&index, repo, &incoming).await?;
    let head_records = additions(&original, &retained, &ours)?;
    let base_records = additions(&original, &incoming, &theirs)?;
    incoming.retain(|path, _| !original.contains_key(path));
    if retained.len() + incoming.len() > compact::MAX_ENTRIES
        || incoming.keys().any(|path| retained.contains_key(path))
    {
        return Err(incompatible());
    }
    let total = retained
        .values()
        .try_fold(base_records, |n, file| n.checked_add(file.rows))
        .ok_or_else(incompatible)?;
    let mut review = Review {
        head_records: head_records.to_string(),
        base_records: base_records.to_string(),
        total_records: total.to_string(),
        files: retained.len() + incoming.len(),
        resolution: None,
    };
    let writer = iceberg::admit(server, principal, repo).await?;
    iceberg::writable(server, &writer, repo).await?;
    if !stage {
        return Ok(review);
    }

    // Only stage immutable files here. The normal branch update owns the
    // exact resolution bytes, ref leases, policy recheck and Git receipt.
    let lease = GcFenceLease::acquire_writer(
        repo.store.inner(),
        repo.layout.repo_prefix(),
        Duration::from_secs(90),
    )
    .await
    .map_err(|error| {
        tracing::debug!(%error,"Table merge deferred");
        CatalogError::Unavailable("Table storage is busy".into())
    })?;
    let cancel = server.cancellation.child_token();
    let heartbeat = GcFenceHeartbeat::spawn(&lease, cancel.clone(), Duration::from_secs(30));
    let stage_snapshot = async {
        let now = crate::cells::unix_now_ms()
            .map_err(|error| iceberg::app_failure(crate::app::Error::Cell(error)))?;
        let retained = retained.into_values().collect();
        let added = incoming.into_values().collect();
        let updates = compact::append_files(repo, &current, now, retained, added).await?;
        let last = current.last_updated_ms;
        let mut builder = Builder::new(current, repo.id, now);
        for update in updates {
            builder.apply(update)?;
        }
        let mut metadata = builder.finish()?.ok_or_else(incompatible)?.metadata;
        let location = tree::next_metadata_location(
            repo.id,
            metadata.table_uuid,
            Some(&head.metadata_location),
        );
        metadata.record_previous(head.metadata_location, last);
        iceberg::write_metadata(repo, &location, &metadata).await?;
        let pointer = Pointer::new(metadata.table_uuid, location);
        review.resolution =
            Some(String::from_utf8(pointer.to_bytes()?).map_err(|_| incompatible())?);
        Ok(review)
    };
    let result = tokio::select! {
        () = cancel.cancelled() => Err(CatalogError::Unavailable("Staging was interrupted".into())),
        result = stage_snapshot => result,
    };
    heartbeat.stop().await;
    if let Err(error) = lease.release().await {
        tracing::warn!(%error,"Table merge admission release failed");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inventory(entries: &[(&str, i64, i64)]) -> BTreeMap<String, File> {
        entries
            .iter()
            .map(|&(path, id, rows)| {
                (
                    path.to_owned(),
                    File {
                        path: path.to_owned(),
                        rows,
                        size: 100,
                        sequence: id,
                        file_sequence: id,
                        snapshot: Some(id),
                    },
                )
            })
            .collect()
    }

    #[test]
    fn additions_require_unchanged_shared_files_and_complete_snapshot_provenance() {
        let common = inventory(&[("shared", 1, 7)]);
        let ids = BTreeSet::from([2, 3]);
        let tip = [("shared", 1, 7), ("a", 2, 4), ("b", 3, 6)];
        assert_eq!(additions(&common, &inventory(&tip), &ids).unwrap(), 10);
        for invalid in [
            &tip[1..],
            &tip[..2],
            &[("shared", 1, 8), tip[1], tip[2]],
            &[tip[0], ("a", 4, 4), tip[2]],
            &[tip[0], ("a", 2, i64::MAX), tip[2]],
        ] {
            assert!(
                additions(&common, &inventory(invalid), &ids).is_err(),
                "{invalid:?}"
            );
        }
    }
}
