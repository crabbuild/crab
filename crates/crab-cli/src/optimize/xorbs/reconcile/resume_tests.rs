use std::sync::Arc;

use bytes::Bytes;
use object_store::memory::InMemory;

use super::*;
use crate::optimize::xorbs::profile::Profile;
use crab_xet::xorb::builder::{RunId, XorbBuilder};
use crab_xet::xorb::format::Chunk;

async fn put_xorb(store: &Store, router: &StoreLayout, chunks: &[Chunk]) -> String {
    let mut builder = XorbBuilder::new();
    for chunk in chunks {
        builder.push(chunk, RunId(0)).unwrap();
    }
    let xorb = builder.finalize().unwrap().remove(0);
    store
        .put(&router.xorb_path(&xorb.hash), Bytes::from(xorb.bytes))
        .await
        .unwrap();
    xorb.hash.hex()
}

fn old_journal(
    path: &std::path::Path,
    mappings: &[(String, Option<String>)],
) -> OptimizeXorbsJournal {
    {
        let journal = OptimizeXorbsJournal::open(path).unwrap();
        journal
            .start_run("migration", &Profile::code().to_json())
            .unwrap();
        for (source, destination) in mappings {
            journal.insert_source("migration", source).unwrap();
            if let Some(destination) = destination {
                journal
                    .update_source_status(
                        "migration",
                        source,
                        SourceStatus::Done,
                        Some(destination),
                    )
                    .unwrap();
            }
        }
    }
    {
        let connection = rusqlite::Connection::open(path).unwrap();
        connection
            .execute("UPDATE runs SET schema_ver = 1", [])
            .unwrap();
    }
    OptimizeXorbsJournal::open(path).unwrap()
}

#[tokio::test]
async fn legacy_migration_rejects_foreign_or_corrupt_body_without_changing_progress() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/migration-rejection".to_owned());
    let a = Chunk::new(Bytes::from(vec![31; 1024]));
    let b = Chunk::new(Bytes::from(vec![32; 1024]));
    let foreign = Chunk::new(Bytes::from(vec![33; 1024]));
    let source_a = put_xorb(&store, &router, std::slice::from_ref(&a)).await;
    let source_b = put_xorb(&store, &router, std::slice::from_ref(&b)).await;
    // Merely existing in the store cannot make this chunk part of the run.
    put_xorb(&store, &router, std::slice::from_ref(&foreign)).await;
    let destination = put_xorb(&store, &router, &[a, foreign]).await;
    for corrupt in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let journal = old_journal(
            &directory.path().join("journal.db"),
            &[
                (
                    source_a.clone(),
                    Some(serde_json::to_string(&[&destination]).unwrap()),
                ),
                (source_b.clone(), None),
            ],
        );
        if corrupt {
            let hash = MerkleHash::from_hex(&destination).unwrap();
            // Simulate stored corruption explicitly; immutable put would
            // reject this replacement before migration reads the body.
            store
                .put_overwrite(
                    &router.xorb_path(&hash),
                    Bytes::from_static(b"corrupt body"),
                )
                .await
                .unwrap();
        }
        let run = journal.active_run().unwrap().unwrap();
        assert!(
            prepare_resume(&journal, &run, &store, &router, &CancellationToken::new())
                .await
                .is_err()
        );
        assert_eq!(journal.active_run().unwrap().unwrap().schema_ver, 1);
        let counts = journal.count_by_status(&run.run_id).unwrap();
        assert_eq!((counts.done, counts.pending), (1, 1));
        let (mapping, _, _) = build_mapping(&journal, &run.run_id).unwrap();
        assert_eq!(mapping[&source_a], vec![destination.clone()]);
    }
}

#[tokio::test]
async fn legacy_migration_requeues_entire_destination_component_only() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/migration-components".to_owned());
    let chunks = (41..=47)
        .map(|value| Chunk::new(Bytes::from(vec![value; 1024])))
        .collect::<Vec<_>>();
    let sources = [
        put_xorb(&store, &router, &chunks[0..1]).await,
        put_xorb(&store, &router, &[chunks[1].clone(), chunks[3].clone()]).await,
        put_xorb(&store, &router, &chunks[2..3]).await,
        put_xorb(&store, &router, &chunks[4..5]).await,
        put_xorb(&store, &router, &chunks[5..7]).await,
    ];
    let incomplete = put_xorb(&store, &router, &chunks[0..3]).await;
    let complete = put_xorb(&store, &router, &chunks[3..5]).await;
    let unrelated = put_xorb(&store, &router, &[chunks[6].clone(), chunks[5].clone()]).await;
    let directory = tempfile::tempdir().unwrap();
    let journal = old_journal(
        &directory.path().join("journal.db"),
        &[
            (
                sources[0].clone(),
                Some(serde_json::to_string(&[&incomplete]).unwrap()),
            ),
            (
                sources[1].clone(),
                Some(serde_json::to_string(&[&incomplete, &complete]).unwrap()),
            ),
            (sources[2].clone(), None),
            (
                sources[3].clone(),
                Some(serde_json::to_string(&[&complete]).unwrap()),
            ),
            (
                sources[4].clone(),
                Some(serde_json::to_string(&[&unrelated]).unwrap()),
            ),
        ],
    );
    let run = journal.active_run().unwrap().unwrap();
    prepare_resume(&journal, &run, &store, &router, &CancellationToken::new())
        .await
        .unwrap();
    let done = journal
        .sources_by_status(&run.run_id, SourceStatus::Done)
        .unwrap();
    assert_eq!(
        done.iter()
            .map(|row| row.src_xorb.as_str())
            .collect::<Vec<_>>(),
        vec![sources[4].as_str()]
    );
    let pending = journal
        .sources_by_status(&run.run_id, SourceStatus::Pending)
        .unwrap();
    assert_eq!(
        pending
            .into_iter()
            .map(|row| row.src_xorb)
            .collect::<BTreeSet<_>>(),
        sources[0..4].iter().cloned().collect()
    );
}

#[tokio::test]
async fn cancelled_or_unknown_version_resume_does_not_migrate() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/migration-version".to_owned());
    for version in [1, 99] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("journal.db");
        drop(old_journal(&path, &[]));
        {
            let connection = rusqlite::Connection::open(&path).unwrap();
            connection
                .execute("UPDATE runs SET schema_ver = ?1", [version])
                .unwrap();
        }
        let journal = OptimizeXorbsJournal::open(&path).unwrap();
        let run = journal.active_run().unwrap().unwrap();
        let cancel = CancellationToken::new();
        if version == 1 {
            cancel.cancel();
        }
        assert!(
            prepare_resume(&journal, &run, &store, &router, &cancel)
                .await
                .is_err()
        );
        assert_eq!(
            journal.active_run().unwrap().unwrap().schema_ver,
            version as u32
        );
    }
}

#[tokio::test]
async fn atomic_version_resume_does_not_read_remote_bodies() {
    let store = Store::new(Arc::new(InMemory::new()));
    let router = StoreLayout::new(store.clone(), "org/migration-fast-path".to_owned());
    let directory = tempfile::tempdir().unwrap();
    let journal = OptimizeXorbsJournal::open(&directory.path().join("journal.db")).unwrap();
    journal
        .start_run("atomic", &Profile::code().to_json())
        .unwrap();
    // Neither body exists. Inspection would fail, so this proves the new
    // version's resume does not incur legacy migration reads.
    journal
        .insert_source("atomic", &MerkleHash::from([51; 32]).hex())
        .unwrap();
    journal
        .update_source_status(
            "atomic",
            &MerkleHash::from([51; 32]).hex(),
            SourceStatus::Done,
            Some(&serde_json::to_string(&[MerkleHash::from([52; 32]).hex()]).unwrap()),
        )
        .unwrap();
    let run = journal.active_run().unwrap().unwrap();
    prepare_resume(&journal, &run, &store, &router, &CancellationToken::new())
        .await
        .unwrap();
}
