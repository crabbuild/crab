use std::process::Stdio;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::{physical::FixtureStore, *};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the Lance qualification fixtures, native reader and Python environment"]
async fn private_lance_qualification() {
    let directory = PathBuf::from(std::env::var_os("CRAB_DATASET_QUALIFICATION_DIR").unwrap());
    let scratch = tempfile::tempdir_in(&directory).unwrap();
    let origin = FixtureStore::new(scratch.path());
    let counter = Arc::new(CountingObjectStore::new(origin.clone()));
    let store = Store::new(counter.clone()).with_target_identity([7; 32]);
    // Placement verification compares the catalog root and relative prefix
    // with the installed layout. Use the same nonempty root as a deployment.
    let h = Harness::new_with_store_and_prefix(false, false, store, "lance").await;
    h.initialize_directory().await;
    let cookie = h.login().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let lfs = crab_lfs::LfsObjectStore::new(repo.store.clone(), &repo.config.prefix);
    counter.meter_prefix(object_store::path::Path::from(format!(
        "{}/lfs/objects",
        repo.config.prefix.trim_matches('/')
    )));

    let mut client = tokio::process::Command::new("python")
        .args([
            "-B",
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../crab/scripts/e2e/qualify_dataset_lance_private.py"
            ),
        ])
        .current_dir(&directory)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = client.stdin.take().unwrap();
    let mut commands = BufReader::new(client.stdout.take().unwrap()).lines();
    // The browser session travels over the private pipe. Never pass it to the decoder.
    let session = json!({"origin": h.origin, "cookie": cookie, "id": repo.id});
    input
        .write_all(format!("{session}\n").as_bytes())
        .await
        .unwrap();
    let mut recovery = None;
    while let Some(command) = commands.next_line().await.unwrap() {
        match command.as_str() {
            // The router fixture has no background credential audit reconciler.
            "audit" => h.drain_account_audit().await,
            "seed" => {
                for entry in std::fs::read_dir(directory.join("objects")).unwrap() {
                    let entry = entry.unwrap();
                    assert!(entry.file_type().unwrap().is_file());
                    let oid: [u8; 32] = crate::api::decode_hex(entry.file_name().to_str().unwrap())
                        .unwrap()
                        .try_into()
                        .unwrap();
                    let path = origin
                        .files
                        .path_to_filesystem(&lfs.object_path_for(&oid))
                        .unwrap();
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::hard_link(entry.path(), path).unwrap();
                    lfs.verify_size(&oid, entry.metadata().unwrap().len())
                        .await
                        .unwrap();
                }
            }
            "prepare" => {
                while super::super::index::prepare_due(&h.server, &repo)
                    .await
                    .unwrap()
                {}
            }
            "memory-cold" => h.server.dataset_indexes.sharded.evict_memory().await,
            "cold" => {
                h.server
                    .dataset_indexes
                    .sharded
                    .evict_for_qualification()
                    .await
            }
            "interrupt-receipt" => {
                h.server
                    .dataset_indexes
                    .interrupt_lance_receipt
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                recovery = Some(tokio_util::task::AbortOnDropHandle::new(tokio::spawn(
                    super::super::lance::recover_lance_publications(h.server.clone()),
                )));
                input.write_all(b"{}\n").await.unwrap();
                continue;
            }
            "stop-recovery" => {
                drop(recovery.take());
                input.write_all(b"{}\n").await.unwrap();
                continue;
            }
            command if command.starts_with("relocate ") => {
                use super::super::{index, lance};
                use crate::cells::repository::lance::Inspect;
                let request = command[9..].parse::<uuid::Uuid>().unwrap();
                let cell = crate::app::repository_cell(&h.server, &repo).unwrap();
                let scope = index::scope(&repo);
                let inspect = || {
                    cell.client
                        .query::<Inspect>(&cell.target, None, (scope, request))
                };
                let original = inspect().await.unwrap().output.unwrap().0;
                assert!(!original.readers.is_empty());
                let missing = repo.layout.repo_path(&original.object(0));
                let catalog = h.server.catalog().unwrap();
                let (mut doc, tag) = catalog.load().await.unwrap();
                let record = doc
                    .repositories
                    .iter_mut()
                    .find(|r| r.id == repo.id)
                    .unwrap();
                record.prefix = "relocated".into();
                record.placement_generation += 1;
                let destination = catalog.root().repository_prefix(&record.prefix).unwrap();
                let prefix = repo.layout.repo_prefix().trim_matches('/');
                // Simulate the storage mover, withholding one published part.
                // Only this fixture lists objects. The reconciler uses exact keys.
                for item in repo
                    .store
                    .list_prefix(&object_store::path::Path::from(prefix))
                    .await
                    .unwrap()
                {
                    if item.location != missing {
                        let relative = item.location.as_ref().strip_prefix(prefix).unwrap();
                        let path = object_store::path::Path::from(format!(
                            "{}{relative}",
                            destination.trim_end_matches('/')
                        ));
                        repo.store.copy(&item.location, &path).await.unwrap();
                    }
                }
                doc.version += 1;
                assert!(catalog.write_fixture(&doc, tag).await.unwrap());
                h.server.install_catalog(doc).await.unwrap();
                let moved = h.server.repositories.by_id(repo.id).unwrap();
                assert!(lance::reconcile(&h.server, &moved).await.is_err());
                assert_eq!(inspect().await.unwrap().output.unwrap().0.scope, scope);
                let path = moved.layout.repo_path(&original.object(0));
                moved.store.copy(&missing, &path).await.unwrap();
                // Start the production loop without a reader or a manual recover request.
                let worker = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(
                    lance::recover_lance_publications(h.server.clone()),
                ));
                let saved = tokio::time::timeout(Duration::from_secs(35), async {
                    loop {
                        let entry = inspect().await.unwrap().output.unwrap().0;
                        if entry.scope != scope {
                            break entry;
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                })
                .await;
                drop(worker);
                if saved.is_err() {
                    // Surface the worker's failure without accepting a manual recovery.
                    lance::reconcile(&h.server, &moved).await.unwrap();
                }
                let saved = saved.expect("worker did not reconcile the copied publication");
                assert_eq!(saved.scope, index::scope(&moved));
                assert!(saved.readers.is_empty() && saved.plan == original.plan);
                origin.take_operations();
                lance::reconcile(&h.server, &moved).await.unwrap();
                assert!(
                    !origin
                        .take_operations()
                        .keys()
                        .any(|k| k.starts_with("managed_"))
                );
            }
            "measure" => {}
            _ => panic!("invalid qualification command"),
        }
        let reads = counter.counts();
        let requests = counter.requests();
        let payload = |kind| {
            requests
                .iter()
                .filter(|r| r.location.contains("/lfs/objects/") && r.kind == kind)
                .count()
        };
        let counts = json!({
            "get":reads.full, "range":reads.ranges, "head":reads.heads, "put":counter.put_requests(),
            "operations":origin.take_operations(),
            "bytes":counter.response_bytes(), "payload_bytes":counter.metered_response_bytes(),
            "payload_range":payload(ObjectReadKind::Range), "payload_head":payload(ObjectReadKind::Head),
            "payload_get":payload(ObjectReadKind::Full),
        });
        counter.reset();
        input
            .write_all(format!("{counts}\n").as_bytes())
            .await
            .unwrap();
    }
    let status = client.wait().await.unwrap();
    h.close().await;
    assert!(status.success());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the versioned Lance qualification fixture and native reader"]
async fn lance_reads_crab_fragments_with_git_metadata() {
    use git::Item::{File, Tree};

    let root = PathBuf::from(std::env::var_os("CRAB_DATASET_QUALIFICATION_DIR").unwrap())
        .join("reference.lance");
    let h = Harness::new(false).await;
    let cookie = h.login().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let mut objects = Vec::new();
    for dir in ["data", "_versions", "_deletions"] {
        for file in std::fs::read_dir(root.join(dir)).unwrap() {
            let input = file.unwrap().path();
            let name = input.file_name().unwrap().to_str().unwrap().to_owned();
            objects.push((dir, name, std::fs::read(input).unwrap()));
        }
    }
    // Force one data fragment through Crab reconstruction while retaining
    // ordinary Git metadata and the backfill in the same pinned tree.
    let (_, name, body) = objects
        .iter_mut()
        .find(|(dir, _, _)| *dir == "data")
        .unwrap();
    let (pointer, catalog) = crate::tests::xet::stage_native_file(
        &repo.layout,
        &root.join("data").join(name.as_str()),
        scratch.path(),
    )
    .await;
    *body = pointer;
    let entries = |directory: &str| {
        objects
            .iter()
            .filter(|(dir, _, _)| *dir == directory)
            .map(|(_, name, body)| (name.as_bytes(), File(0o100644, body)))
            .collect::<Vec<_>>()
    };
    let manifest = br#"{"version":3,"configurations":[{"name":"default","splits":[{"name":"train","format":"lance","path":"rows.lance","table_version":"3"}]}]}"#;
    let mut builder = git::HistoryBuilder::new();
    let tree = builder.tree(&[
        (b"crab-datasets.json", File(0o100644, manifest)),
        (
            b"rows.lance",
            Tree(&[
                (b"data", Tree(&entries("data"))),
                (b"_versions", Tree(&entries("_versions"))),
                (b"_deletions", Tree(&entries("_deletions"))),
            ]),
        ),
    ]);
    builder.commit(&tree, &[], "Mixed Lance storage");
    let commit = publish_history(&repo.layout, "refs/heads/main", builder.finish(), catalog).await;
    repo.invalidate().await;
    let query = format!("rev={commit}&config=default&split=train");
    let response = h
        .json(
            &format!("{ROOT}/rows?{query}&columns=1,4&offset=2&length=2"),
            &cookie,
        )
        .await;
    assert_eq!(
        response["rows"],
        json!([
            {"row_idx":2,"row":{"id":1,"twice":2}},
            {"row_idx":3,"row":{"id":4,"twice":8}},
        ])
    );
    h.close().await;
}
