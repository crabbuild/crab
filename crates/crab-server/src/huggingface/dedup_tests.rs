use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn quota_rejection_preserves_acknowledged_placements_and_other_prefixes() {
    use crate::cells::{application, runtime};
    use cellule::sdk::ShutdownMode;
    use crab_metadata::capsule_protocol::XorbChunkEntry;

    let local = tempfile::tempdir().unwrap();
    let port = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = port.local_addr().unwrap();
    drop(port);
    let app = application::compiled_with_xet_limit(None, 256 * 1024).unwrap();
    let running = runtime::test_node_with_application(local.path(), address, app).await;
    let client = &running.client;
    let repository = Uuid::now_v7();
    let directory = Address::XetIndex(Partition::directory(repository));
    client.initialize(directory).await.unwrap();

    let old_xorb = [0xa1; 32];
    let oversized = [0xa2; 32];
    let healthy = [0xb1; 32];
    let existing = [0xc1; 32];
    let shared = [0xd1; 32];
    let omitted = [0xe1; 32];
    let entry = |hash, chunks: Vec<_>| {
        (
            MerkleHash::from(hash).hex(),
            XorbCatalogEntry::new(
                1024 * 1024,
                "d".repeat(64),
                chunks
                    .into_iter()
                    .map(|key| XorbChunkEntry::new(MerkleHash::from(key).hex(), 16 * 1024))
                    .collect(),
            ),
        )
    };
    let mut latest = None;
    for (members, rows) in [
        (vec!["1".repeat(64)], vec![entry(old_xorb, vec![existing])]),
        (
            vec!["1".repeat(64), "2".repeat(64)],
            vec![
                entry(oversized, {
                    let mut chunks = vec![omitted; 4096];
                    chunks[0] = shared;
                    chunks
                }),
                entry(healthy, vec![shared]),
            ],
        ),
    ] {
        let plan = client
            .command::<xet_index::Begin>(
                directory,
                mutation().unwrap(),
                Position {
                    root: "a".repeat(64),
                    members: members.into_iter().collect(),
                },
            )
            .await
            .unwrap();
        let Plan::Build { ticket, .. } = plan.output else {
            panic!("expected a fresh projection");
        };
        let (send, ready) = mpsc::channel(2);
        for row in rows {
            send.send(row).await.unwrap();
        }
        drop(send);
        write_index(client, repository, ticket, ready)
            .await
            .unwrap();
        assert!(
            client
                .command::<xet_index::Publish>(directory, mutation().unwrap(), ticket)
                .await
                .unwrap()
                .output
        );
        latest = Some(ticket);
    }
    let ticket = latest.unwrap();
    for (hash, expected) in [
        (existing, Some(old_xorb)),
        (shared, Some(healthy)),
        (omitted, None),
    ] {
        let placement = client
            .query::<xet_index::Chunk>(
                Address::XetIndex(Partition::for_key(repository, &hash)),
                None,
                PlacementQuery { ticket, hash },
            )
            .await;
        assert_eq!(
            placement
                .map(|reply| reply.output)
                .or_else(|error| match error {
                    CellError::NotInitialized => Ok(None),
                    error => Err(error),
                })
                .unwrap(),
            expected,
        );
    }
    running.node.shutdown(ShutdownMode::Preserve).await.unwrap();
}

#[tokio::test]
async fn committed_xorb_delta_survives_a_cold_projection_and_preserves_existing_placements() {
    use crate::tests::{
        git,
        http::Harness,
        xet::{SOURCE_FILE, UNRELATED_FILE, publish_history},
    };
    use crab_metadata::capsule_protocol::PointerCatalog;

    let h = Harness::with_ci_key("dedup-replay").await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let mut catalog = PointerCatalog::new();
    SOURCE_FILE.stage(&repo.layout, &mut catalog).await;
    let pointer = SOURCE_FILE.pointer(SOURCE_FILE.content.len(), SOURCE_FILE.shard_hash);
    let history = git::history_with_entries(&[("source.bin", 0o100644, pointer.as_bytes())]);
    publish_history(&repo.layout, "refs/heads/source", history, catalog).await;
    let initial = Index::build(&h.server, &repo, None).await.unwrap();
    let source = xet::file_hash(SOURCE_FILE.xorb_hash).unwrap().into();
    let appended = xet::file_hash(UNRELATED_FILE.xorb_hash).unwrap().into();
    assert!(initial.lookup(source).await.unwrap().is_some());
    assert!(initial.lookup(appended).await.unwrap().is_none());

    let mut catalog = PointerCatalog::new();
    UNRELATED_FILE.stage(&repo.layout, &mut catalog).await;
    let pointer = UNRELATED_FILE.pointer(UNRELATED_FILE.content.len(), UNRELATED_FILE.shard_hash);
    let history = git::history_with_entries(&[("new.bin", 0o100644, pointer.as_bytes())]);
    publish_history(&repo.layout, "refs/heads/append", history, catalog).await;
    let advanced = Index::build(&h.server, &repo, Some(Arc::clone(&initial)))
        .await
        .unwrap();
    assert_ne!(initial.ticket, advanced.ticket);
    assert!(initial.lookup(appended).await.unwrap().is_none());
    assert!(advanced.lookup(source).await.unwrap().is_some());
    let cold = Index::build(&h.server, &repo, None).await.unwrap();
    assert_eq!(advanced.ticket, cold.ticket);
    let (hash, _, pin) = cold.lookup(appended).await.unwrap().unwrap();
    assert_eq!(MerkleHash::from(hash).hex(), UNRELATED_FILE.xorb_hash);
    assert!(pin.ensure_valid().is_ok());
    drop(pin);
    drop(cold);
    drop(advanced);
    drop(initial);
    drop(repo);
    h.close().await;
}
