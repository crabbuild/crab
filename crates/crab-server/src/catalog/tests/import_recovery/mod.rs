mod renewal;

use super::super::import_recovery::*;
use super::*;
use async_trait::async_trait;
use futures_util::{StreamExt, TryStreamExt, stream::BoxStream};
use object_store::{
    GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore, ObjectStoreExt,
    PutMultipartOptions, PutOptions, PutPayload, PutResult, path::Path,
};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Default)]
struct Recorded {
    inner: Arc<InMemory>,
    writes: Arc<Mutex<Vec<String>>>,
    lose_catalog_reply: AtomicBool,
    admit_before_sweep: AtomicBool,
    blocked_get: Mutex<Option<Path>>,
    blocked_reads: AtomicUsize,
    entered_get: tokio::sync::Notify,
    root_identity_mode: AtomicUsize,
    catalog_identity_mode: AtomicUsize,
    inventory_mode: AtomicUsize,
    inventory_polls: Arc<AtomicUsize>,
    root_gets: AtomicUsize,
    census_hook: renewal::CensusHook,
}

impl std::fmt::Display for Recorded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("offline recovery test provider")
    }
}

#[async_trait]
impl ObjectStore for Recorded {
    async fn put_opts(
        &self,
        path: &Path,
        body: PutPayload,
        options: PutOptions,
    ) -> object_store::Result<PutResult> {
        self.writes.lock().unwrap().push(path.to_string());
        if path.as_ref().ends_with("/locks/internal/gc-fence/state")
            && self.admit_before_sweep.swap(false, Ordering::SeqCst)
        {
            // A real compliant writer admits and drains between the initial
            // observation and sweep CAS. Writer slots do not mutate control.
            let domain = path
                .as_ref()
                .strip_suffix("/locks/internal/gc-fence/state")
                .unwrap();
            let store: Arc<dyn ObjectStore> = self.inner.clone();
            let writer = crab_coordination::GcFenceLease::acquire_writer(
                &store,
                domain,
                std::time::Duration::from_secs(60),
            )
            .await
            .unwrap();
            writer.release().await.unwrap();
        }
        let result = self.inner.put_opts(path, body, options).await?;
        if path
            .as_ref()
            .ends_with("/.crab/http-server/v1/catalog.json")
            && self.lose_catalog_reply.swap(false, Ordering::SeqCst)
        {
            return Err(object_store::Error::Generic {
                store: "recovery test",
                source: Box::new(std::io::Error::other("lost committed catalog reply")),
            });
        }
        Ok(result)
    }

    async fn put_multipart_opts(
        &self,
        path: &Path,
        options: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.writes.lock().unwrap().push(path.to_string());
        self.inner.put_multipart_opts(path, options).await
    }

    async fn get_opts(&self, path: &Path, options: GetOptions) -> object_store::Result<GetResult> {
        if path.as_ref().ends_with("/v2/root") {
            self.root_gets.fetch_add(1, Ordering::SeqCst);
        }
        let blocked = self.blocked_get.lock().unwrap().as_ref() == Some(path);
        if blocked {
            struct PendingRead<'a>(&'a AtomicUsize);
            impl Drop for PendingRead<'_> {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::SeqCst);
                }
            }
            self.blocked_reads.fetch_add(1, Ordering::SeqCst);
            let _read = PendingRead(&self.blocked_reads);
            self.entered_get.notify_one();
            std::future::pending::<()>().await;
        }
        let mut result = self.inner.get_opts(path, options).await?;
        if self.root_identity_mode.load(Ordering::SeqCst) == 3
            && path.as_ref().ends_with("/v2/root")
        {
            result.meta.version = Some("actual-get-version".into());
        }
        if path
            .as_ref()
            .ends_with("/.crab/http-server/v1/catalog.json")
        {
            match self.catalog_identity_mode.load(Ordering::SeqCst) {
                1 => {
                    result.meta.e_tag = None;
                    result.meta.version = Some("null".into());
                }
                2 => {
                    result.meta.e_tag = Some("W/weak".into());
                    result.meta.version = None;
                }
                _ => {}
            }
        }
        Ok(result)
    }

    fn delete_stream(
        &self,
        paths: BoxStream<'static, object_store::Result<Path>>,
    ) -> BoxStream<'static, object_store::Result<Path>> {
        let writes = Arc::clone(&self.writes);
        let paths = paths.map(move |path| {
            if let Ok(path) = &path {
                writes.lock().unwrap().push(path.to_string());
            }
            path
        });
        self.inner.delete_stream(paths.boxed())
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        if let Some(change) = self.census_hook.before_list(prefix) {
            let inner = Arc::clone(&self.inner);
            let prefix = prefix.cloned();
            return futures_util::stream::once(async move {
                let store: Arc<dyn ObjectStore> = inner.clone();
                change.apply(&store).await?;
                Ok::<_, object_store::Error>(inner.list(prefix.as_ref()))
            })
            .try_flatten()
            .boxed();
        }
        let inventory_mode = self.inventory_mode.load(Ordering::SeqCst);
        if inventory_mode != 0 {
            let prefix = prefix.unwrap().to_string();
            let root = Path::from(format!("{prefix}/v2/root"));
            let inner = Arc::clone(&self.inner);
            let polls = Arc::clone(&self.inventory_polls);
            return futures_util::stream::once(async move { inner.head(&root).await })
                .map_ok(move |meta| {
                    let prefix = prefix.clone();
                    let polls = Arc::clone(&polls);
                    let count = if inventory_mode == 1 { 2 } else { 100_002 };
                    futures_util::stream::iter(0..count).map(move |index| {
                        polls.fetch_add(1, Ordering::SeqCst);
                        let mut item = meta.clone();
                        item.location = Path::from(format!("{prefix}/x{index}"));
                        item.size = 0;
                        item.e_tag = Some(if inventory_mode == 1 && index == 0 {
                            // Raw text fits; JSON escaping alone crosses 16 MiB.
                            "\"".repeat(8 * 1024 * 1024 + 1)
                        } else {
                            "stable".into()
                        });
                        item.version = None;
                        Ok(item)
                    })
                })
                .try_flatten()
                .boxed();
        }
        let mode = self.root_identity_mode.load(Ordering::SeqCst);
        self.inner
            .list(prefix)
            .map(move |item| {
                item.map(|mut meta| {
                    if meta.location.as_ref().ends_with("/v2/root") {
                        if mode == 1 {
                            meta.size += 1;
                        }
                        if mode == 2 {
                            meta.e_tag = Some("other-listed-body".into());
                        }
                    }
                    meta
                })
            })
            .boxed()
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &Path,
        to: &Path,
        options: object_store::CopyOptions,
    ) -> object_store::Result<()> {
        self.writes.lock().unwrap().push(to.to_string());
        self.inner.copy_opts(from, to, options).await
    }
}

async fn pending(format: u32) -> (CatalogStore, Arc<Recorded>, ImportRecoveryTarget) {
    let recorded = Arc::new(Recorded::default());
    let catalog = CatalogStore::new(StorageRoot::memory(
        crab_storage::Store::new(recorded.clone()),
        "repositories",
    ));
    let actor = actor();
    let mut scope = blake3::Hasher::new_derive_key("crab git import jobs account v1");
    scope.update(actor.issuer.as_bytes());
    scope.update(&[0]);
    scope.update(actor.subject.as_bytes());
    let job = JobKey {
        scope: JobScope::Account {
            digest: scope.finalize().to_hex().to_string(),
        },
        id: Uuid::now_v7(),
    };
    let repository = job.repository_id().unwrap();
    let owner = "alice".to_owned();
    let name = "pending".to_owned();
    let description = "Original import".to_owned();
    let source = "https://example.com/repository.git";
    let record = catalog
        .reserve_git_import(
            BrowserNamespace::ManagedPersonal {
                owner: owner.clone(),
                actor: actor.clone(),
            },
            GitImportReservation {
                id: repository,
                name: name.clone(),
                description: description.clone(),
                visibility: visibility::Visibility::Private,
                forked_from: None,
                mirror: None,
            },
            actor,
            vec![admin()],
        )
        .await
        .unwrap();
    catalog.initialize_git(&record, "main", true).await.unwrap();
    if format == 1 {
        let layout = catalog
            .root
            .repository_layout(record.runtime_config(&catalog.root, "main").unwrap().prefix);
        let initial = crab_metadata::capsule_protocol::load_root(&layout)
            .await
            .unwrap();
        // Explicit historical fixture; production never constructs a v1 writer.
        let mut value = serde_json::to_value(initial.record().root()).unwrap();
        value["version"] = serde_json::json!(1);
        let legacy = crab_metadata::capsule_protocol::RootRecord::encode(
            serde_json::from_value(value).unwrap(),
        )
        .unwrap();
        layout
            .store()
            .put_overwrite(&layout.capsule_root_path(), legacy.bytes().clone())
            .await
            .unwrap();
    }
    let request_digest =
        blake3::hash(&serde_json::to_vec(&(source, &owner, &name, &description)).unwrap())
            .to_hex()
            .to_string();
    let refs_digest = {
        let mut hash = blake3::Hasher::new_derive_key("crab git import refs v1");
        hash.update(b"refs/heads/main\0");
        hash.update("1".repeat(40).as_bytes());
        hash.update(&[0]);
        hash.finalize().to_hex().to_string()
    };
    let body = serde_json::json!({"digest":request_digest,"expires_at_ms":0,"status":{"id":job.id,"source":source,"owner":owner,"name":name,"visibility":"private","state":"failed","message":"Original failed import","resumable":true},"lease":Uuid::now_v7(),"description":description,"snapshot":{"default_branch":"main","refs_digest":refs_digest}});
    catalog
        .root
        .store
        .put_overwrite(
            &job.path(&catalog.root),
            serde_json::to_vec(&body).unwrap().into(),
        )
        .await
        .unwrap();
    recorded.writes.lock().unwrap().clear();
    (
        catalog,
        recorded,
        ImportRecoveryTarget {
            job,
            repository,
            owner,
            name,
        },
    )
}

async fn inspection(
    catalog: &CatalogStore,
    target: &ImportRecoveryTarget,
) -> ImportRecoveryInspection {
    catalog
        .inspect_import_recovery(
            InspectImportRecovery {
                target: target.clone(),
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap()
}

fn abandon(
    target: &ImportRecoveryTarget,
    observation: ImportRecoveryObservation,
) -> AbandonUnpublishedImport {
    AbandonUnpublishedImport {
        target: target.clone(),
        request_id: Uuid::now_v7(),
        expected_catalog_version: observation.catalog_version,
        expected_job_blake3: observation.job_blake3,
        expected_root_digest: observation.root_digest,
        expected_inventory_blake3: observation.inventory_blake3,
        expected_writer_epoch: observation.writer_epoch,
        confirmation: format!("{}/{}", target.owner, target.name),
    }
}

async fn bytes(catalog: &CatalogStore, path: &Path) -> bytes::Bytes {
    catalog
        .root
        .store
        .get_with_etag_bounded(path, 32 * 1024 * 1024)
        .await
        .unwrap()
        .0
}

#[tokio::test(flavor = "multi_thread")]
async fn native_import_retirement_check_observes_a_new_shard_head() {
    let (fixture, _, target) = pending(2).await;
    let ImportRecoveryInspection::Eligible { observation } = inspection(&fixture, &target).await
    else {
        panic!("pristine import must be eligible for retirement");
    };
    fixture
        .abandon_unpublished_import(abandon(&target, observation), &CancellationToken::new())
        .await
        .unwrap();
    let (mut retired, _) = fixture.load().await.unwrap();
    retired.version = 1;

    let local = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = crate::cells::runtime::test_node(local.path(), listener.local_addr().unwrap()).await;
    let reader = CatalogStore::with_cells(fixture.root.clone(), node.client.clone());
    let writer = CatalogStore::with_cells(fixture.root.clone(), node.client.clone());
    let (_, version) = reader.load().await.unwrap();
    let prefix = format!("git-imports/{}", target.repository);
    reader
        .require_unretired(target.repository, &prefix)
        .await
        .unwrap();
    assert!(writer.write_document(&retired, version).await.unwrap());
    assert!(matches!(
        reader.require_unretired(target.repository, &prefix).await,
        Err(CatalogError::Conflict)
    ));
    crate::cells::runtime::finish_shutdown(
        node.node
            .shutdown(::cellule::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn pristine_pending_retirement_preserves_bytes_and_permanently_retires_physical_identity() {
    for format in [1, 2] {
        let (catalog, recorded, target) = pending(format).await;
        let record = catalog.load().await.unwrap().0.repositories[0].clone();
        let layout = catalog
            .root
            .repository_layout(record.runtime_config(&catalog.root, "main").unwrap().prefix);
        let job_before = bytes(&catalog, &target.job.path(&catalog.root)).await;
        let root_before = bytes(&catalog, &layout.capsule_root_path()).await;
        let orphan = layout.capsule_path(&"a".repeat(64));
        catalog
            .root
            .store
            .put_overwrite(
                &orphan,
                bytes::Bytes::from_static(b"unpublished immutable bytes"),
            )
            .await
            .unwrap();
        let staging = catalog.root.path(&format!(
            ".crab/http-server/v1/git-imports/staging/{}.pack",
            target.repository
        ));
        catalog
            .root
            .store
            .put_overwrite(&staging, bytes::Bytes::from_static(b"original job staging"))
            .await
            .unwrap();
        recorded.writes.lock().unwrap().clear();
        let ImportRecoveryInspection::Eligible { observation } =
            inspection(&catalog, &target).await
        else {
            panic!("genuine pristine origin must be inspectable")
        };
        assert!(
            recorded.writes.lock().unwrap().is_empty(),
            "inspection performs zero writes"
        );
        let input = abandon(&target, observation);
        let receipt = catalog
            .abandon_unpublished_import(input.clone(), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            bytes(&catalog, &target.job.path(&catalog.root)).await,
            job_before
        );
        assert_eq!(
            bytes(&catalog, &layout.capsule_root_path()).await,
            root_before
        );
        assert_eq!(
            bytes(&catalog, &orphan).await,
            b"unpublished immutable bytes"[..]
        );
        assert_eq!(bytes(&catalog, &staging).await, b"original job staging"[..]);
        let document = catalog.load().await.unwrap().0;
        assert!(document.repositories.is_empty());
        assert_eq!(document.retired_imports.len(), 1);
        recorded.writes.lock().unwrap().clear();
        assert_eq!(
            catalog
                .abandon_unpublished_import(input.clone(), &CancellationToken::new())
                .await
                .unwrap(),
            receipt
        );
        assert!(
            recorded.writes.lock().unwrap().is_empty(),
            "exact retry must only reconcile its durable receipt"
        );
        let mut conflicting = input.clone();
        conflicting.request_id = Uuid::now_v7();
        assert!(matches!(
            catalog
                .abandon_unpublished_import(conflicting, &CancellationToken::new())
                .await,
            Err(CatalogError::Conflict)
        ));
        assert!(catalog.initialize_git(&record, "main", true).await.is_err());
        assert!(
            catalog
                .adopt_repository(
                    "alice".into(),
                    "reused".into(),
                    record.prefix.clone(),
                    String::new(),
                    vec![admin()]
                )
                .await
                .is_err()
        );
        assert!(
            recorded.writes.lock().unwrap().is_empty(),
            "retired prefix reuse refuses before effects"
        );
        let fresh = JobKey {
            scope: target.job.scope.clone(),
            id: Uuid::now_v7(),
        };
        let fresh_record = catalog
            .reserve_git_import(
                BrowserNamespace::ManagedPersonal {
                    owner: target.owner.clone(),
                    actor: actor(),
                },
                GitImportReservation {
                    id: fresh.repository_id().unwrap(),
                    name: target.name.clone(),
                    description: record.description.clone(),
                    visibility: visibility::Visibility::Private,
                    forked_from: None,
                    mirror: None,
                },
                actor(),
                vec![admin()],
            )
            .await
            .unwrap();
        assert_ne!(fresh_record.id, record.id);
        assert_ne!(fresh_record.prefix, record.prefix);
        catalog
            .initialize_git(&fresh_record, "main", true)
            .await
            .unwrap();
        let replacement = catalog.root.repository_layout(
            fresh_record
                .runtime_config(&catalog.root, "main")
                .unwrap()
                .prefix,
        );
        let replacement_before = bytes(&catalog, &replacement.capsule_root_path()).await;
        recorded.writes.lock().unwrap().clear();
        crate::git_import::jobs::tests::assert_retired_attempt_is_fenced_after_admission(
            &catalog,
            &target.job,
            &layout,
        )
        .await;
        assert!(
            recorded.writes.lock().unwrap().iter().all(|path| {
                path.starts_with(&format!("{}/locks/", layout.repo_prefix()))
                    || path.starts_with(&format!("{}/locks/", layout.global_prefix()))
            }),
            "stale admission may only create/release canonical coordination records"
        );
        assert_eq!(
            bytes(&catalog, &replacement.capsule_root_path()).await,
            replacement_before
        );
        assert_eq!(
            bytes(&catalog, &target.job.path(&catalog.root)).await,
            job_before
        );
        assert_eq!(
            bytes(&catalog, &orphan).await,
            b"unpublished immutable bytes"[..]
        );
        assert_eq!(bytes(&catalog, &staging).await, b"original job staging"[..]);
        assert_eq!(
            bytes(&catalog, &layout.capsule_root_path()).await,
            root_before
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn recovery_refuses_historical_and_unknown_control_without_any_mutations() {
    for key in [
        "v2/refs/heads/retired-epoch/deleted.json",
        "v2/transactions/records/prepared.json",
        "v2/transactions/committed/one.json",
        "v2/checkpoints/00/object",
        "v2/history/source-floor",
        "v2/plans/attempt/intent.json",
        "v2/readers/old",
        "lfs/receipts/old.bin",
        "metadata/old",
        "unknown",
    ] {
        let (catalog, recorded, target) = pending(1).await;
        let record = catalog.load().await.unwrap().0.repositories[0].clone();
        let path = catalog
            .root
            .repository_layout(record.runtime_config(&catalog.root, "main").unwrap().prefix)
            .repo_path(key);
        catalog
            .root
            .store
            .put_overwrite(
                &path,
                bytes::Bytes::from_static(b"retained control evidence"),
            )
            .await
            .unwrap();
        recorded.writes.lock().unwrap().clear();
        assert!(
            !matches!(
                inspection(&catalog, &target).await,
                ImportRecoveryInspection::Eligible { .. }
            ),
            "{key}"
        );
        assert!(
            recorded.writes.lock().unwrap().is_empty(),
            "{key}: inspection must not repair or erase control"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn unborn_upgraded_predecessor_is_unsupported_while_original_pristine_root_is_eligible() {
    let (catalog, recorded, target) = pending(1).await;
    assert!(matches!(
        inspection(&catalog, &target).await,
        ImportRecoveryInspection::Eligible { .. }
    ));
    catalog
        .upgrade_repository_format(&target.owner, &target.name, &CancellationToken::new())
        .await
        .unwrap();
    recorded.writes.lock().unwrap().clear();
    assert_eq!(
        inspection(&catalog, &target).await,
        ImportRecoveryInspection::Unsupported {
            reason: UnsupportedReason::UnresolvedAncestry
        }
    );
    assert!(recorded.writes.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn committed_retirement_lost_reply_reconciles_without_rewriting_the_original_job() {
    let (catalog, recorded, target) = pending(1).await;
    let ImportRecoveryInspection::Eligible { observation } = inspection(&catalog, &target).await
    else {
        panic!("eligible")
    };
    let original = bytes(&catalog, &target.job.path(&catalog.root)).await;
    recorded.lose_catalog_reply.store(true, Ordering::SeqCst);
    let input = abandon(&target, observation);
    let receipt = catalog
        .abandon_unpublished_import(input.clone(), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        receipt,
        catalog
            .abandon_unpublished_import(input, &CancellationToken::new())
            .await
            .unwrap()
    );
    assert_eq!(
        bytes(&catalog, &target.job.path(&catalog.root)).await,
        original
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_writer_admitted_between_observation_and_sweep_invalidates_retirement() {
    let (catalog, recorded, target) = pending(1).await;
    let domain = catalog
        .root
        .repository_prefix(&format!("git-imports/{}", target.repository))
        .unwrap();
    let lease = crab_coordination::GcFenceLease::acquire_sweep(
        catalog.root.store.inner(),
        &domain,
        std::time::Duration::from_secs(60),
    )
    .await
    .unwrap();
    lease.release().await.unwrap();
    let ImportRecoveryInspection::Eligible { observation } = inspection(&catalog, &target).await
    else {
        panic!("eligible")
    };
    let before = catalog.load().await.unwrap();
    recorded.admit_before_sweep.store(true, Ordering::SeqCst);
    assert!(matches!(
        catalog
            .abandon_unpublished_import(abandon(&target, observation), &CancellationToken::new())
            .await,
        Err(CatalogError::Conflict)
    ));
    assert_eq!(catalog.load().await.unwrap(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn absent_gc_control_with_released_read_locks_can_retire_without_erasing_the_ledgers() {
    let (catalog, recorded, target) = pending(1).await;
    let domain = catalog
        .root
        .repository_prefix(&format!("git-imports/{}", target.repository))
        .unwrap();
    let lease = crab_coordination::PushLock::acquire_internal(
        catalog.root.store.inner(),
        &domain,
        "git-read-admission-0",
        std::time::Duration::from_secs(60),
    )
    .await
    .unwrap();
    let path = Path::from(lease.path());
    lease.release().await.unwrap();
    let ledger = bytes(&catalog, &path).await;
    let ImportRecoveryInspection::Eligible { observation } = inspection(&catalog, &target).await
    else {
        panic!("released read locks do not imply Git publication")
    };
    assert!(observation.writer_epoch.is_none());
    recorded.writes.lock().unwrap().clear();
    catalog
        .abandon_unpublished_import(abandon(&target, observation), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(bytes(&catalog, &path).await, ledger);
    assert_eq!(
        recorded
            .writes
            .lock()
            .unwrap()
            .iter()
            .filter(|path| path.ends_with("/.crab/http-server/v1/catalog.json"))
            .count(),
        1
    );
}

async fn seed_published_legacy_root(
    catalog: &CatalogStore,
    target: &ImportRecoveryTarget,
    oid: &str,
) -> crab_storage::StoreLayout<crab_storage::Store> {
    use crab_metadata::capsule_protocol::{
        Capsule, CapsulePointer, CapsuleRefEdit, CapsuleRun, CapsuleTransaction, RootRecord,
    };
    let record = catalog.load().await.unwrap().0.repositories[0].clone();
    let layout = catalog
        .root
        .repository_layout(record.runtime_config(&catalog.root, "main").unwrap().prefix);
    let initial = crab_metadata::capsule_protocol::load_root(&layout)
        .await
        .unwrap();
    // Fixture publishes through the canonical root transition, then marks the
    // historical envelope version; diagnosis never reads its capsule payload.
    let mut value = serde_json::to_value(initial.record().root()).unwrap();
    value["version"] = serde_json::json!(2);
    let root: crab_metadata::capsule_protocol::RepositoryRoot =
        serde_json::from_value(value).unwrap();
    let base = RootRecord::encode(root.clone()).unwrap();
    let transaction = CapsuleTransaction::new(
        base.digest(),
        vec![CapsuleRefEdit::new(
            "refs/heads/main",
            None,
            Some(oid.to_owned()),
            None,
        )],
    )
    .unwrap();
    let run = CapsuleRun::leaf(Capsule::build(&transaction, vec![], vec![]).unwrap()).unwrap();
    let pointer = CapsulePointer::new(
        run.hash(),
        run.bytes().len() as u64,
        run.control_offset(),
        run.control_size(),
        run.footer_hash(),
        run.level(),
        run.transaction_ids(),
        run.newest_base_root_digest(),
    )
    .unwrap();
    let published = root
        .advance(
            base.digest(),
            BTreeMap::from([("refs/heads/main".into(), oid.into())]),
            BTreeMap::new(),
            vec![pointer],
            &transaction.id().unwrap(),
        )
        .unwrap();
    let mut value = serde_json::to_value(published).unwrap();
    value["version"] = serde_json::json!(1);
    let historical = RootRecord::encode(serde_json::from_value(value).unwrap()).unwrap();
    layout
        .store()
        .put_overwrite(&layout.capsule_root_path(), historical.bytes().clone())
        .await
        .unwrap();
    assert_eq!(record.id, target.repository);
    layout
}

#[tokio::test]
async fn pending_legacy_publication_is_diagnosed_read_only_and_never_marked_ready_or_retired() {
    for matching in [true, false] {
        let (catalog, recorded, target) = pending(1).await;
        let layout = seed_published_legacy_root(
            &catalog,
            &target,
            &if matching { "1" } else { "2" }.repeat(40),
        )
        .await;
        let root_before = bytes(&catalog, &layout.capsule_root_path()).await;
        let job_before = bytes(&catalog, &target.job.path(&catalog.root)).await;
        recorded.writes.lock().unwrap().clear();
        assert_eq!(
            inspection(&catalog, &target).await,
            ImportRecoveryInspection::Ineligible {
                reason: if matching {
                    IneligibleReason::MatchedPublication
                } else {
                    IneligibleReason::PublicationEvidence
                }
            }
        );
        assert!(recorded.writes.lock().unwrap().is_empty());
        assert_eq!(
            bytes(&catalog, &layout.capsule_root_path()).await,
            root_before
        );
        assert_eq!(
            bytes(&catalog, &target.job.path(&catalog.root)).await,
            job_before
        );
        let document = catalog.load().await.unwrap().0;
        assert_eq!(
            document.repositories[0].application,
            RepositoryApplicationState::GitImportPending
        );
        assert!(document.retired_imports.is_empty());
    }
}

#[tokio::test]
async fn cancelling_blocked_legacy_control_capture_drops_the_read_without_writes() {
    use crab_metadata::capsule_protocol::{CapsuleRefHead, capsule_ref_name_key};
    let (catalog, recorded, target) = pending(1).await;
    let layout = seed_published_legacy_root(&catalog, &target, &"1".repeat(40)).await;
    let root = crab_metadata::capsule_protocol::load_root(&layout)
        .await
        .unwrap();
    let head = CapsuleRefHead::from_root(
        "refs/heads/main",
        root.record().root().ref_epoch().to_owned(),
        Some("1".repeat(40)),
        None,
    )
    .unwrap();
    let path = layout.capsule_ref_head_path(&capsule_ref_name_key("refs/heads/main"));
    layout
        .store()
        .put_overwrite(&path, head.encode().unwrap())
        .await
        .unwrap();
    *recorded.blocked_get.lock().unwrap() = Some(path);
    recorded.writes.lock().unwrap().clear();
    let cancel = CancellationToken::new();
    let future = catalog.inspect_import_recovery(InspectImportRecovery { target }, &cancel);
    tokio::pin!(future);
    tokio::select! {
        _ = recorded.entered_get.notified() => {},
        result = &mut future => panic!("capture did not wait at control GET: {result:?}"),
    }
    cancel.cancel();
    assert!(matches!(future.await, Err(CatalogError::RecoveryCancelled)));
    assert_eq!(recorded.blocked_reads.load(Ordering::SeqCst), 0);
    assert!(recorded.writes.lock().unwrap().is_empty());
}

#[tokio::test]
async fn retirement_binds_root_get_to_listed_size_and_only_supplied_provider_tokens() {
    for mode in 1..=3 {
        let (catalog, recorded, target) = pending(1).await;
        recorded.root_identity_mode.store(mode, Ordering::SeqCst);
        let result = inspection(&catalog, &target).await;
        if mode == 3 {
            assert!(
                matches!(result, ImportRecoveryInspection::Eligible { .. }),
                "LIST may omit the version returned by a versioned provider's GET"
            );
        } else {
            assert_eq!(
                result,
                ImportRecoveryInspection::Unsupported {
                    reason: UnsupportedReason::StorageIdentityUnavailable
                }
            );
        }
        assert!(recorded.writes.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn mutable_catalog_identity_never_reuses_same_size_cached_authority() {
    for mode in [1, 2] {
        let (original, recorded, _) = pending(1).await;
        recorded.catalog_identity_mode.store(mode, Ordering::SeqCst);
        let catalog = CatalogStore::new(original.root.clone());
        let (before, _) = catalog.load().await.unwrap();
        let mut changed = before.clone();
        changed.version += 1;
        let old_body = serde_json::to_vec(&before).unwrap();
        let body = serde_json::to_vec(&changed).unwrap();
        assert_eq!(
            old_body.len(),
            body.len(),
            "fixture must defeat size-only cache invalidation"
        );
        recorded
            .inner
            .put_opts(
                &catalog.path,
                bytes::Bytes::from(body).into(),
                PutOptions::default(),
            )
            .await
            .unwrap();
        assert_eq!(
            catalog.load().await.unwrap().0,
            changed,
            "a null version or weak ETag cannot preserve stale catalog authority"
        );
        assert!(recorded.writes.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn recovery_inventory_stops_at_encoded_metadata_and_key_bounds_before_later_items_or_bodies()
{
    for mode in [1, 2] {
        let (catalog, recorded, target) = pending(1).await;
        recorded.inventory_mode.store(mode, Ordering::SeqCst);
        recorded.root_gets.store(0, Ordering::SeqCst);
        assert_eq!(
            inspection(&catalog, &target).await,
            ImportRecoveryInspection::Unsupported {
                reason: UnsupportedReason::InventoryLimit
            }
        );
        assert_eq!(
            recorded.inventory_polls.load(Ordering::SeqCst),
            if mode == 1 { 1 } else { 100_001 }
        );
        assert_eq!(recorded.root_gets.load(Ordering::SeqCst), 0);
        assert!(recorded.writes.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn managed_membership_journal_preserves_permanent_import_retirement() {
    let (catalog, recorded, target) = pending(2).await;
    let record = catalog.load().await.unwrap().0.repositories[0].clone();
    let ImportRecoveryInspection::Eligible { observation } = inspection(&catalog, &target).await
    else {
        panic!("pristine origin missing")
    };
    let input = abandon(&target, observation);
    let receipt = catalog
        .abandon_unpublished_import(input.clone(), &CancellationToken::new())
        .await
        .unwrap();
    let before = serde_json::to_vec(&catalog.load().await.unwrap().0.retired_imports).unwrap();
    super::managed_projection::managed_roundtrip(&catalog).await;
    assert_eq!(
        serde_json::to_vec(&catalog.load().await.unwrap().0.retired_imports).unwrap(),
        before
    );
    recorded.writes.lock().unwrap().clear();
    assert_eq!(
        catalog
            .abandon_unpublished_import(input, &CancellationToken::new())
            .await
            .unwrap(),
        receipt
    );
    assert!(catalog.initialize_git(&record, "main", true).await.is_err());
    assert!(recorded.writes.lock().unwrap().is_empty());
}
