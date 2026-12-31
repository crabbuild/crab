use super::*;
use crate::cells::{Address, MutationIdentity, runtime};
use uuid::Uuid;

fn identity() -> MutationIdentity {
    crate::app::mutation_identity().unwrap()
}

#[test]
fn catalog_authority_addresses_round_trip_and_prefixes_share_ancestors() {
    let id = Uuid::from_u128(12);
    for partition in [
        Partition::rows(id),
        Partition::names("team/project"),
        Partition::prefixes("team/project"),
        Partition::decision(id),
        Partition::Snapshot(1),
    ] {
        let address = Address::Catalog(partition);
        assert_eq!(Address::parse(&address.path()).unwrap(), address);
    }
    assert!(Address::parse("/catalog/names-64").is_err());
    assert!(Address::parse("/catalog/manifest").is_err());
    assert_eq!(
        Partition::prefixes("team"),
        Partition::prefixes("team/project/subtree")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn snapshot_page_batches_commit_and_read_in_requested_order() {
    use snapshot::{Page, PageSelection, PutPages, ReadPages, StagedPages};

    let local = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = runtime::test_node(local.path(), listener.local_addr().unwrap()).await;
    let client = &node.client;
    let address = Address::Catalog(Partition::Rows(1));
    client.initialize(address).await.unwrap();

    let page = |text: &str| Page {
        digest: blake3::hash(text.as_bytes()).to_hex().to_string(),
        text: text.to_owned(),
    };
    let read = |digests| async move {
        client
            .query::<ReadPages>(address, None, PageSelection { shard: 0, digests })
            .await
            .unwrap()
            .output
    };
    let first = page("first page");
    let second = page("second page");
    let first_key = first.digest.clone();
    let second_key = second.digest.clone();
    let malformed = Page {
        digest: second_key.clone(),
        text: "different bytes".into(),
    };
    let stage = |pages| async move {
        client
            .command::<PutPages>(
                address,
                identity(),
                StagedPages {
                    shard: 0,
                    staged_from: Some(0),
                    pages,
                },
            )
            .await
    };
    assert!(stage(vec![first, malformed]).await.is_err());
    assert_eq!(read(vec![first_key.clone()]).await, None);

    stage(vec![page("first page"), second]).await.unwrap();
    assert_eq!(
        read(vec![second_key, first_key]).await,
        Some(vec!["second page".to_owned(), "first page".to_owned()])
    );
    runtime::finish_shutdown(
        node.node
            .shutdown(cellule::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn partition_alarm_reclaims_old_pages_and_retains_prepared_bytes_and_audit() {
    use snapshot::{
        AuditIndex, AuditKey, Page, PageSelection, PutPages, ReadAudit, ReadPages, SealAudit,
        StagedPages,
    };
    use transaction::{
        Commit, Decide, DecideInput, Head, Outcome, Prepare, Prepared, ReadView, Save, Write,
    };

    let local = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = runtime::test_node(local.path(), listener.local_addr().unwrap()).await;
    let client = &node.client;
    let row = Address::Catalog(Partition::Rows(1));
    let audit = Address::Catalog(Partition::Snapshot(1));
    let now = crate::cells::unix_now_ms().unwrap();
    let commit = Commit {
        id: Uuid::now_v7(),
        expires_at_ms: now + transaction::WINDOW_MS,
    };
    let decisions = Address::Catalog(Partition::decision(commit.id));
    for address in [row, audit, decisions] {
        client.initialize(address).await.unwrap();
    }
    let stage = |address, shard, text: &'static str, staged_from| async move {
        let digest = blake3::hash(text.as_bytes()).to_hex().to_string();
        client
            .command::<PutPages>(
                address,
                identity(),
                StagedPages {
                    shard,
                    staged_from,
                    pages: vec![Page {
                        digest: digest.clone(),
                        text: text.to_owned(),
                    }],
                },
            )
            .await
            .unwrap();
        digest
    };
    let read = |address, shard, digest: String| async move {
        client
            .query::<ReadPages>(
                address,
                None,
                PageSelection {
                    shard,
                    digests: vec![digest],
                },
            )
            .await
            .unwrap()
            .output
    };
    let write = |generation, digest| Write {
        expected: generation,
        inline: Vec::new(),
        next: Some(Head {
            generation: generation + 1,
            changes: generation + 1,
            pages: vec![digest],
        }),
    };
    let inline = |generation, text: &str| {
        let digest = blake3::hash(text.as_bytes()).to_hex().to_string();
        let mut input = write(generation, digest.clone());
        input.inline.push(Page {
            digest,
            text: text.to_owned(),
        });
        input
    };
    let obsolete = inline(0, "obsolete");
    let old = obsolete.inline[0].digest.clone();
    let mut incomplete = obsolete.clone();
    incomplete
        .next
        .as_mut()
        .unwrap()
        .pages
        .push(blake3::hash(b"missing").to_hex().to_string());
    assert!(
        !client
            .command::<Save>(row, identity(), incomplete)
            .await
            .unwrap()
            .output
    );
    assert!(read(row, 0, old.clone()).await.is_none());
    assert!(
        client
            .command::<Save>(row, identity(), obsolete)
            .await
            .unwrap()
            .output
    );
    let stale = inline(0, "stale");
    let stale_digest = stale.inline[0].digest.clone();
    assert!(
        !client
            .command::<Save>(row, identity(), stale)
            .await
            .unwrap()
            .output
    );
    assert!(read(row, 0, stale_digest).await.is_none());
    let audited = stage(audit, 1, "retained audit", None).await;
    let key = || AuditKey {
        shard: 1,
        revision: 1,
        id: Uuid::from_u128(99),
    };
    assert!(
        client
            .command::<SealAudit>(
                audit,
                identity(),
                AuditIndex {
                    key: key(),
                    pages: vec![audited.clone()],
                }
            )
            .await
            .unwrap()
            .output
    );
    let prepared = Prepared {
        commit,
        write: inline(1, "new commit"),
    };
    let pending = prepared.write.inline[0].digest.clone();
    assert_eq!(
        client
            .command::<Decide>(decisions, identity(), DecideInput::Begin(commit))
            .await
            .unwrap()
            .output,
        Outcome::Pending
    );
    for _ in 0..2 {
        assert!(
            client
                .command::<Prepare>(row, identity(), prepared.clone())
                .await
                .unwrap()
                .output
        );
    }
    let saved = client
        .query::<ReadView>(row, None, ())
        .await
        .unwrap()
        .output
        .prepared
        .unwrap();
    assert!(saved.write.inline.is_empty());
    assert!(read(row, 0, pending.clone()).await.is_some());
    assert_eq!(
        client
            .command::<Decide>(decisions, identity(), DecideInput::Commit(commit))
            .await
            .unwrap()
            .output,
        Outcome::Committed
    );

    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let state = client
                .query::<ReadView>(row, None, ())
                .await
                .unwrap()
                .output;
            if state.prepared.is_none() && read(row, 0, old.clone()).await.is_none() {
                assert_eq!(state.head.pages, [pending.as_str()]);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        read(row, 0, pending).await,
        Some(vec!["new commit".to_owned()])
    );
    let stale = stage(row, 0, "late stale write", Some(1)).await;
    assert!(read(row, 0, stale).await.is_none());
    assert_eq!(
        client
            .query::<ReadAudit>(audit, None, key())
            .await
            .unwrap()
            .output,
        Some(vec![audited.clone()])
    );
    assert!(read(audit, 1, audited).await.is_some());
    runtime::finish_shutdown(
        node.node
            .shutdown(cellule::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}
