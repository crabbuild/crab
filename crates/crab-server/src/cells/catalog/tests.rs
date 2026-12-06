use super::*;
use crate::cells::{Address, CellClient, MutationIdentity, runtime, unix_now_ms};

fn identity() -> MutationIdentity {
    let now = unix_now_ms().unwrap();
    MutationIdentity {
        request_id: Uuid::now_v7(),
        issued_at_ms: now,
        expires_at_ms: now + 60_000,
    }
}

async fn apply(client: &CellClient, change: Change) -> Outcome {
    let target = Address::Catalog(change.partition().unwrap());
    client
        .command::<Apply>(target, identity(), change)
        .await
        .unwrap()
        .output
}

async fn query(client: &CellClient, query: Query) -> Observation {
    let target = Address::Catalog(query.partition().unwrap());
    client
        .query::<Get>(target, None, query)
        .await
        .unwrap()
        .output
}

fn record(id: Uuid, name: &str) -> Box<CatalogRecord> {
    Box::new(
        serde_json::from_value(serde_json::json!({
            "id": id,
            "owner": "Team",
            "name": name,
            "prefix": format!("repositories/{id}"),
            "placement_generation": 1,
            "application": "empty_cell_pending",
            "description": "",
            "members": [],
            "protected_branches": [],
        }))
        .unwrap(),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn snapshot_sweep_preserves_committed_staged_and_audit_pages() {
    use snapshot::{
        AuditIndex, AuditKey, Commit, CommitManifest, Manifest, Page, PageSelection, PutPages,
        ReadAudit, ReadPages, SealAudit, StagedPages, Sweep, SweepPages,
    };

    let local = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = runtime::test_node(local.path(), listener.local_addr().unwrap()).await;
    let client = &node.client;
    let manifest = Address::Catalog(Partition::Manifest);
    let header = Address::Catalog(Partition::Snapshot(0));
    let shard = Address::Catalog(Partition::Snapshot(1));
    for address in [manifest, header, shard] {
        client.initialize(address).await.unwrap();
    }

    let stage = |shard, value: &'static str, staged_from| async move {
        let digest = blake3::hash(value.as_bytes()).to_hex().to_string();
        client
            .command::<PutPages>(
                Address::Catalog(Partition::Snapshot(shard)),
                identity(),
                StagedPages {
                    shard,
                    staged_from,
                    pages: vec![Page {
                        digest: digest.clone(),
                        text: value.to_owned(),
                    }],
                },
            )
            .await
            .unwrap();
        digest
    };
    let header = stage(0, "header", Some(0)).await;
    let orphan_header = stage(0, "abandoned header", Some(0)).await;
    let old = stage(1, "old", Some(0)).await;
    let audited = stage(1, "also audit data", Some(0)).await;
    assert_eq!(stage(1, "also audit data", None).await, audited);
    let audit = || AuditKey {
        shard: 1,
        revision: 1,
        id: Uuid::from_u128(1),
    };
    assert!(
        client
            .command::<SealAudit>(
                shard,
                identity(),
                AuditIndex {
                    key: audit(),
                    pages: vec![audited.clone()],
                }
            )
            .await
            .unwrap()
            .output
    );

    let commit = |expected, body| {
        let contents = Manifest(std::collections::BTreeMap::from([
            (0, vec![header.clone()]),
            (1, vec![body]),
        ]));
        async move {
            client
                .command::<CommitManifest>(
                    manifest,
                    identity(),
                    Commit {
                        expected,
                        manifest: contents,
                    },
                )
                .await
                .unwrap()
                .output
        }
    };
    assert_eq!(commit(0, old.clone()).await, Some(1));
    let new = stage(1, "current", Some(1)).await;
    assert_eq!(commit(1, new.clone()).await, Some(2));

    // A writer starting at revision 2 may reuse audited bytes and even a
    // previously retired digest before the collector observes another commit.
    assert_eq!(stage(1, "also audit data", Some(2)).await, audited);
    let orphan = stage(1, "stale attempt", Some(1)).await;
    let pending = stage(1, "current attempt", Some(2)).await;
    client
        .command::<SweepPages>(
            shard,
            identity(),
            Sweep {
                shard: 1,
                revision: 2,
                retained: vec![new.clone()],
                after: None,
            },
        )
        .await
        .unwrap();
    let read = |digest| async move {
        client
            .query::<ReadPages>(
                shard,
                None,
                PageSelection {
                    shard: 1,
                    digests: vec![digest],
                },
            )
            .await
            .unwrap()
            .output
            .and_then(|mut pages| pages.pop())
    };
    assert_eq!(read(old.clone()).await, None);
    assert_eq!(read(orphan).await, None);
    let delayed = stage(1, "late obsolete write", Some(1)).await;
    assert_eq!(read(delayed).await, None);
    assert_eq!(read(new.clone()).await.as_deref(), Some("current"));
    assert_eq!(
        read(pending.clone()).await.as_deref(),
        Some("current attempt")
    );
    assert_eq!(
        client
            .query::<ReadAudit>(shard, None, audit())
            .await
            .unwrap()
            .output,
        Some(vec![audited.clone()])
    );
    assert_eq!(read(audited).await.as_deref(), Some("also audit data"));
    assert_eq!(commit(1, old.clone()).await, None);
    assert_eq!(stage(1, "old", Some(2)).await, old);
    assert_eq!(commit(2, old.clone()).await, Some(3));
    // A delayed sweep captured at revision 2 must not delete a later commit.
    client
        .command::<SweepPages>(
            shard,
            identity(),
            Sweep {
                shard: 1,
                revision: 2,
                retained: vec![new],
                after: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(read(old).await.as_deref(), Some("old"));
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let stale = client
                .query::<ReadPages>(
                    Address::Catalog(Partition::Snapshot(0)),
                    None,
                    PageSelection {
                        shard: 0,
                        digests: vec![orphan_header.clone()],
                    },
                )
                .await
                .unwrap();
            if stale.output.is_none() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("manifest alarm reclaims an abandoned page without a foreground sweep");
    runtime::finish_shutdown(
        node.node
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}

#[test]
fn normalized_names_and_partition_addresses_have_one_encoding() {
    let upper = RouteName::new("Team", "My.Repo").unwrap();
    let lower = RouteName::new("team", "my.repo").unwrap();
    assert_eq!(upper, lower);
    let target = Address::Catalog(upper.partition().unwrap());
    assert_eq!(Address::parse(&target.path()).unwrap(), target);
    assert!(Address::parse("/catalog/routes-4096").is_err());
    assert!(Address::parse("/catalog/routes-12").is_err());
    assert!(RouteName::new("API", "project").is_err());
    assert!(RouteName::new("team", "a/b").is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn snapshot_page_batches_commit_together_and_read_in_manifest_order() {
    use snapshot::{Page, PageSelection, PutPages, ReadPages, StagedPages};

    let local = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = runtime::test_node(local.path(), listener.local_addr().unwrap()).await;
    let client = &node.client;
    let address = Address::Catalog(Partition::Snapshot(1));
    client.initialize(address).await.unwrap();

    let page = |text: &str| Page {
        digest: blake3::hash(text.as_bytes()).to_hex().to_string(),
        text: text.to_owned(),
    };
    let read = |digests| async move {
        client
            .query::<ReadPages>(address, None, PageSelection { shard: 1, digests })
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
                    shard: 1,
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
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn competing_route_reservations_and_stale_settlement_preserve_the_winner() {
    let local = tempfile::tempdir().unwrap();
    let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = runtime::test_node(local.path(), public.local_addr().unwrap()).await;
    let name = RouteName::new("Team", "Project").unwrap();
    let partition = name.partition().unwrap();
    assert_eq!(
        query(&node.client, Query::Route(name.clone())).await,
        Observation::Route(RouteSlot::default())
    );
    node.client
        .initialize(Address::Catalog(partition))
        .await
        .unwrap();

    let reserve = |expected_generation| Change::Reserve {
        name: name.clone(),
        repository: Uuid::now_v7(),
        operation: Uuid::now_v7(),
        expected_generation,
    };
    let (first, second) = tokio::join!(
        apply(&node.client, reserve(0)),
        apply(&node.client, reserve(0))
    );
    let binding = match (first, second) {
        (Outcome::Reserved(binding), Outcome::Conflict)
        | (Outcome::Conflict, Outcome::Reserved(binding)) => binding,
        other => panic!("unexpected reservation results: {other:?}"),
    };
    let settle = |binding, commit| Change::Settle {
        name: name.clone(),
        binding,
        commit,
    };
    assert_eq!(
        apply(&node.client, settle(binding, false)).await,
        Outcome::Settled
    );
    let Outcome::Reserved(winner) = apply(&node.client, reserve(binding.generation)).await else {
        panic!("the aborted slot did not admit a new reservation");
    };
    assert_eq!(
        apply(&node.client, settle(binding, true)).await,
        Outcome::Conflict
    );
    assert_eq!(
        apply(&node.client, settle(winner, true)).await,
        Outcome::Settled
    );
    assert_eq!(
        query(&node.client, Query::Route(name)).await,
        Observation::Route(RouteSlot {
            generation: winner.generation,
            active: Some(winner),
            pending: None,
        })
    );
    runtime::finish_shutdown(
        node.node
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn route_binding_and_metadata_revision_survive_a_native_restart() {
    let local = tempfile::tempdir().unwrap();
    let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = public.local_addr().unwrap();
    let node = runtime::test_node(local.path(), address).await;
    let id = Uuid::now_v7();
    let name = RouteName::new("team", "project").unwrap();
    let routes = name.partition().unwrap();
    let metadata = Partition::metadata(id);
    node.client
        .initialize(Address::Catalog(metadata))
        .await
        .unwrap();
    let intent = NameIntent {
        operation: Uuid::now_v7(),
        record: *record(id, "project"),
        expected_revision: 0,
        expected_generation: 0,
    };
    assert_eq!(
        apply(&node.client, Change::PublishName(Box::new(intent.clone()))).await,
        Outcome::NameDecision(NameDecision::Pending)
    );
    assert!(matches!(
        node.client
            .query::<Get>(Address::Catalog(routes), None, Query::Repository(id))
            .await,
        Err(Error::Invalid(_))
    ));
    runtime::finish_shutdown(
        node.node
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();

    let restored = runtime::test_node(local.path(), address).await;
    let recovered = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            if let Observation::Resolved(Some(entry)) =
                query(&restored.client, Query::Resolve(name.clone())).await
            {
                if query(&restored.client, Query::Route(name.clone())).await
                    == Observation::Route(RouteSlot {
                        generation: 1,
                        pending: None,
                        active: Some(entry.route),
                    })
                {
                    break entry;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the durable metadata alarm should publish and settle the route");
    assert_eq!(recovered.revision, 1);
    assert_eq!(recovered.record, intent.record);
    assert_eq!(
        apply(&restored.client, Change::PublishName(Box::new(intent))).await,
        Outcome::NameDecision(NameDecision::Committed(1))
    );
    let mut changed = record(id, "project");
    changed.description = "a concurrent edit".into();
    assert_eq!(
        apply(
            &restored.client,
            Change::Save {
                record: changed,
                expected_revision: 0
            }
        )
        .await,
        Outcome::Conflict
    );
    let mut renamed = recovered.record;
    renamed.name = "renamed".into();
    let new_name = RouteName::new(&renamed.owner, &renamed.name).unwrap();
    let rename = NameIntent {
        operation: Uuid::now_v7(),
        record: renamed,
        expected_revision: 1,
        expected_generation: 0,
    };
    assert_eq!(
        apply(
            &restored.client,
            Change::PublishName(Box::new(rename.clone()))
        )
        .await,
        Outcome::NameDecision(NameDecision::Pending)
    );
    let renamed = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            if let Observation::Resolved(Some(entry)) =
                query(&restored.client, Query::Resolve(new_name.clone())).await
            {
                break entry;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("renamed repository did not become discoverable");
    assert_eq!(renamed.record, rename.record);
    assert_eq!(
        query(&restored.client, Query::Resolve(name)).await,
        Observation::Resolved(Some(renamed))
    );
    runtime::finish_shutdown(
        restored
            .node
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}
