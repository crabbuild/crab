use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use tokio_util::sync::CancellationToken;
use tracing::info;

use super::{
    MAX_RECONCILIATION_LOADED_CHUNK_ENTRIES, MAX_RECONCILIATION_MAPPING_ENTRIES,
    SOURCES_PER_RECONCILIATION_BATCH, build_mapping, inspect_mapping, load_xorb, parse_hash,
    source_chunks,
};
use crate::core::error::{CrabError, Result, check_cancelled};
use crate::optimize::xorbs::journal::{OptimizeXorbsJournal, RunRow, SCHEMA_VERSION, SourceStatus};
use crate::storage::StoreLayout;
use crate::storage::store::Store;
use crab_xet::xorb::format::MerkleHash;

/// Upgrade a released per-row journal before executing its remaining sources.
pub(crate) async fn prepare_resume(
    journal: &OptimizeXorbsJournal,
    run: &RunRow,
    store: &Store,
    router: &StoreLayout,
    cancel: &CancellationToken,
) -> Result<()> {
    check_cancelled(cancel)?;
    match run.schema_ver {
        SCHEMA_VERSION => return Ok(()),
        1 => {}
        version => {
            return Err(CrabError::Configuration {
                key: "xorb optimization journal version".to_owned(),
                origin: format!("unsupported journal version {version}"),
            });
        }
    }
    let counts = journal.count_by_status(&run.run_id)?;
    if counts.total() > MAX_RECONCILIATION_MAPPING_ENTRIES || counts.staged != 0 {
        return Err(CrabError::Configuration {
            key: "xorb optimization journal migration".to_owned(),
            origin: "legacy run exceeds the bounded source count or has unsupported staged sources"
                .to_owned(),
        });
    }
    let (mapping, _, _) = build_mapping(journal, &run.run_id)?;
    if counts.done != mapping.len() as u64 {
        return Err(CrabError::CorruptObject {
            path: journal.path().display().to_string(),
            reason: "legacy completed sources lack destination mappings".to_owned(),
        });
    }
    let (loaded, coverage) = inspect_mapping(store, router, &mapping, cancel).await?;
    let mut incomplete = VecDeque::new();
    let mut missing = HashSet::<(MerkleHash, u32)>::new();
    for (destination, covered) in coverage {
        let info = loaded.destination_infos.get(&destination).ok_or_else(|| {
            CrabError::Internal("verified destination coverage has no xorb metadata".to_owned())
        })?;
        if covered.iter().any(|covered| !covered) {
            incomplete.push_back(destination);
        }
        for (chunk, covered) in info.chunks.iter().zip(covered) {
            if !covered {
                missing.insert((chunk.chunk_hash, chunk.unpacked_segment_bytes));
            }
        }
    }
    // v1.2.4 completed source rows independently after uploading a shared
    // destination. A chunk outside the mapped closure is repairable only if
    // a verified original source recorded in this same run owns it.
    let mut chunk_entries = loaded
        .sources
        .values()
        .map(|source| source.chunks.len())
        .chain(
            loaded
                .destination_infos
                .values()
                .map(|info| info.chunks.len()),
        )
        .sum::<usize>();
    for source in loaded.sources.values() {
        for chunk in &source.chunks {
            missing.remove(&(chunk.hash, chunk.size));
        }
    }
    let mut after = String::new();
    while !missing.is_empty() {
        check_cancelled(cancel)?;
        let pending = journal.sources_by_status_after(
            &run.run_id,
            SourceStatus::Pending,
            Some(&after),
            SOURCES_PER_RECONCILIATION_BATCH,
        )?;
        if pending.is_empty() {
            return Err(CrabError::CorruptObject {
                path: journal.path().display().to_string(),
                reason:
                    "incomplete destination has chunks outside the verified sources of this run"
                        .to_owned(),
            });
        }
        for source in pending {
            check_cancelled(cancel)?;
            let hash = parse_hash(&source.src_xorb, "xorb optimization journal source")?;
            let path = router.xorb_path(&hash).to_string();
            let (parser, _) = load_xorb(store, router, hash).await?;
            let chunks = source_chunks(&parser, &path)?;
            chunk_entries = chunk_entries.checked_add(chunks.len()).ok_or_else(|| {
                CrabError::Configuration {
                    key: "xorb optimization journal migration chunk metadata".to_owned(),
                    origin: "source chunk metadata count overflows usize".to_owned(),
                }
            })?;
            if chunk_entries > MAX_RECONCILIATION_LOADED_CHUNK_ENTRIES {
                return Err(CrabError::Configuration {
                    key: "xorb optimization journal migration chunk metadata".to_owned(),
                    origin: format!(
                        "verified chunk metadata exceeds {MAX_RECONCILIATION_LOADED_CHUNK_ENTRIES} entries"
                    ),
                });
            }
            for chunk in chunks {
                missing.remove(&(chunk.hash, chunk.size));
            }
            after = source.src_xorb;
            if missing.is_empty() {
                break;
            }
        }
    }
    // Requeue the connected component, not the whole run: otherwise another
    // source sharing a complete destination could be stranded by this repair.
    // Removing visited destinations bounds traversal by journal link count.
    let mut sources_by_destination = HashMap::<MerkleHash, Vec<&str>>::new();
    for (source, destinations) in &mapping {
        for destination in destinations {
            let hash = parse_hash(destination, "xorb optimization journal destination")?;
            sources_by_destination.entry(hash).or_default().push(source);
        }
    }
    let mut requeue = BTreeSet::new();
    while let Some(destination) = incomplete.pop_front() {
        check_cancelled(cancel)?;
        if let Some(sources) = sources_by_destination.remove(&destination) {
            for source in sources {
                if requeue.insert(source.to_owned()) {
                    let destinations = mapping.get(source).ok_or_else(|| {
                        CrabError::Internal("verified source has no journal mapping".to_owned())
                    })?;
                    for destination in destinations {
                        incomplete.push_back(parse_hash(
                            destination,
                            "xorb optimization journal destination",
                        )?);
                    }
                }
            }
        }
    }
    let requeue = requeue.into_iter().collect::<Vec<_>>();
    check_cancelled(cancel)?;
    journal.upgrade_legacy_run(&run.run_id, &requeue)?;
    info!(run_id = %run.run_id, sources_requeued = requeue.len(), "upgraded xorb optimization journal");
    Ok(())
}

#[cfg(test)]
#[expect(clippy::unwrap_used)]
#[path = "resume_tests.rs"]
mod tests;
