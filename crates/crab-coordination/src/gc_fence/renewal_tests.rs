use super::*;
use object_store::ObjectStoreExt;
use object_store::memory::InMemory;

#[derive(Debug, Default)]
struct PausedUpdateStore {
    inner: InMemory,
    pause: AtomicBool,
    lose_response: AtomicBool,
    pause_get_path: Mutex<Option<String>>,
    clock_advance_secs: std::sync::atomic::AtomicU64,
    list_age_secs: std::sync::atomic::AtomicU64,
    requests: std::sync::Mutex<Vec<&'static str>>,
    entered: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}

impl std::fmt::Display for PausedUpdateStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("paused-gc-update")
    }
}

#[async_trait::async_trait]
impl ObjectStore for PausedUpdateStore {
    async fn put_opts(
        &self,
        path: &Path,
        payload: object_store::PutPayload,
        options: object_store::PutOptions,
    ) -> object_store::Result<object_store::PutResult> {
        self.requests.lock().unwrap().push("PUT");
        if matches!(options.mode, object_store::PutMode::Update(_))
            && self.pause.swap(false, Ordering::SeqCst)
        {
            self.entered.notify_one();
            self.resume.notified().await;
        }
        let lose = matches!(options.mode, object_store::PutMode::Update(_))
            && self.lose_response.swap(false, Ordering::SeqCst);
        let result = self.inner.put_opts(path, payload, options).await?;
        if lose {
            return Err(object_store::Error::Precondition {
                path: path.to_string(),
                source: "committed response lost".into(),
            });
        }
        Ok(result)
    }

    async fn put_multipart_opts(
        &self,
        path: &Path,
        options: object_store::PutMultipartOptions,
    ) -> object_store::Result<Box<dyn object_store::MultipartUpload>> {
        self.inner.put_multipart_opts(path, options).await
    }

    async fn get_opts(
        &self,
        path: &Path,
        options: object_store::GetOptions,
    ) -> object_store::Result<object_store::GetResult> {
        self.requests
            .lock()
            .unwrap()
            .push(if options.head { "HEAD" } else { "GET" });
        let pause = {
            let mut target = self.pause_get_path.lock().await;
            if target.as_deref() == Some(path.as_ref()) {
                target.take();
                true
            } else {
                false
            }
        };
        if pause {
            self.entered.notify_one();
            self.resume.notified().await;
        }
        let mut result = self.inner.get_opts(path, options).await?;
        if path.as_ref().ends_with("/clock") {
            result.meta.last_modified +=
                Duration::from_secs(self.clock_advance_secs.load(Ordering::SeqCst));
        }
        Ok(result)
    }

    fn delete_stream(
        &self,
        paths: futures_util::stream::BoxStream<'static, object_store::Result<Path>>,
    ) -> futures_util::stream::BoxStream<'static, object_store::Result<Path>> {
        self.inner.delete_stream(paths)
    }

    fn list(
        &self,
        prefix: Option<&Path>,
    ) -> futures_util::stream::BoxStream<'static, object_store::Result<object_store::ObjectMeta>>
    {
        use futures_util::TryStreamExt;
        let age = Duration::from_secs(self.list_age_secs.load(Ordering::SeqCst));
        Box::pin(self.inner.list(prefix).map_ok(move |mut meta| {
            meta.last_modified -= age;
            meta
        }))
    }

    async fn list_with_delimiter(
        &self,
        prefix: Option<&Path>,
    ) -> object_store::Result<object_store::ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &Path,
        to: &Path,
        options: object_store::CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

const TTL: Duration = Duration::from_secs(30);

#[tokio::test]
async fn paired_pins_check_both_holders_with_one_clock_and_no_ledger_writes() {
    let backend = Arc::new(PausedUpdateStore::default());
    let store: Arc<dyn ObjectStore> = backend.clone();
    let [global, repo] = GcFenceLease::acquire_writers(&store, ["global", "repo"], TTL)
        .await
        .unwrap();
    let pin = PublicationPin {
        repository: uuid::Uuid::now_v7(),
        epoch: 1,
        attempt: uuid::Uuid::now_v7(),
    };
    // Compare with the two independent renewing calls on the same backend.
    let separate = PublicationPin {
        attempt: uuid::Uuid::now_v7(),
        ..pin
    };
    backend.requests.lock().unwrap().clear();
    global.pin_publication(separate).await.unwrap();
    repo.pin_publication(separate).await.unwrap();
    let independent = backend.requests.lock().unwrap().len();
    for _ in 0..2 {
        backend.requests.lock().unwrap().clear();
        global.pin_publication_pair(&repo, pin).await.unwrap();
        let requests = backend.requests.lock().unwrap();
        assert!(requests.len() * 2 < independent);
        assert_eq!(
            *requests,
            ["PUT", "PUT", "GET", "GET", "GET", "GET", "PUT", "HEAD"]
        );
    }
    for lease in [global, repo] {
        separate.retire(&store, lease.domain()).await.unwrap();
        lease.release().await.unwrap();
        assert!(
            GcFenceLease::acquire_sweep(&store, lease.domain(), TTL)
                .await
                .is_err()
        );
        pin.retire(&store, lease.domain()).await.unwrap();
        GcFenceLease::acquire_sweep(&store, lease.domain(), TTL)
            .await
            .unwrap()
            .release()
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn paired_pin_retirement_preserves_conditional_release_without_clock_probes() {
    let backend = Arc::new(PausedUpdateStore::default());
    let store: Arc<dyn ObjectStore> = backend.clone();
    for (committed, expected) in [(false, [6, 2, 4]), (true, [2, 0, 2])] {
        let [global, repo] = GcFenceLease::acquire_writers(&store, ["global", "repo"], TTL)
            .await
            .unwrap();
        let pin = PublicationPin {
            repository: uuid::Uuid::now_v7(),
            epoch: 1,
            attempt: uuid::Uuid::now_v7(),
        };
        global.pin_publication_pair(&repo, pin).await.unwrap();
        for lease in [&global, &repo] {
            pin.retire(&store, lease.domain()).await.unwrap();
        }
        backend.requests.lock().unwrap().clear();
        for lease in [global, repo] {
            if committed {
                lease.release_committed_writer().await.unwrap();
            } else {
                lease.release().await.unwrap();
            }
        }
        let requests = backend.requests.lock().unwrap();
        let count = |verb| requests.iter().filter(|request| **request == verb).count();
        assert_eq!([count("GET"), count("HEAD"), count("PUT")], expected);
    }
}

#[tokio::test]
async fn paired_pins_reject_either_stale_claim_and_delayed_clock() {
    for loss in ["global", "repo", "clock", "released"] {
        let backend = Arc::new(PausedUpdateStore::default());
        let store: Arc<dyn ObjectStore> = backend.clone();
        let [global, repo] = GcFenceLease::acquire_writers(&store, ["global", "repo"], TTL)
            .await
            .unwrap();
        match loss {
            "clock" => backend
                .clock_advance_secs
                .store(TTL.as_secs() + 1, Ordering::SeqCst),
            "released" => repo.release().await.unwrap(),
            "repo" => tests::expire(&store, &repo, 1).await,
            _ => tests::expire(&store, &global, 1).await,
        }
        let pin = PublicationPin {
            repository: uuid::Uuid::now_v7(),
            epoch: 1,
            attempt: uuid::Uuid::now_v7(),
        };
        assert!(
            matches!(
                global.pin_publication_pair(&repo, pin).await,
                Err(CoordinationError::GcFenceLost { .. })
            ),
            "{loss}"
        );
        for lease in [global, repo] {
            pin.retire(&store, lease.domain()).await.unwrap();
            lease.release_committed_writer().await.unwrap();
        }
    }
}

#[tokio::test]
async fn paired_admission_shares_clock_samples_and_rooted_release_skips_reads() {
    let backend = Arc::new(PausedUpdateStore::default());
    let store: Arc<dyn ObjectStore> = backend.clone();
    let domains = ["global", "repo"];
    // First use initializes both domains; every later push pays the steady state.
    let [global, repo] = GcFenceLease::acquire_writers(&store, domains, TTL)
        .await
        .unwrap();
    global.release_committed_writer().await.unwrap();
    repo.release_committed_writer().await.unwrap();
    PublicationHandoff::acquire(&store, "repo")
        .await
        .unwrap()
        .commit(None, "global")
        .await
        .unwrap();
    backend.requests.lock().unwrap().clear();

    let [global, repo] = GcFenceLease::acquire_writers(&store, domains, TTL)
        .await
        .unwrap();
    let (global_released, repo_released) = tokio::join!(
        global.release_committed_writer(),
        repo.release_committed_writer()
    );
    global_released.unwrap();
    repo_released.unwrap();

    let requests = backend.requests.lock().unwrap().clone();
    let count = |verb| requests.iter().filter(|request| **request == verb).count();
    assert_eq!([count("GET"), count("HEAD"), count("PUT")], [8, 2, 6]);
}

#[tokio::test(flavor = "multi_thread")]
async fn renewal_is_independent_of_another_writer_admission() {
    let backend = Arc::new(PausedUpdateStore::default());
    let store: Arc<dyn ObjectStore> = backend.clone();
    let first = GcFenceLease::acquire_writer(&store, "repo", TTL)
        .await
        .unwrap();
    let path = gc_fence_path("repo").unwrap();
    let before = get_with_version(&store, &Path::from(path.as_str()))
        .await
        .unwrap();
    backend.pause.store(true, Ordering::SeqCst);
    let renewing = first.clone();
    let task = tokio::spawn(async move { renewing.renew().await });
    tokio::time::timeout(Duration::from_secs(5), backend.entered.notified())
        .await
        .unwrap();
    let second = GcFenceLease::acquire_writer(&store, "repo", TTL)
        .await
        .unwrap();
    backend.resume.notify_one();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    first.release().await.unwrap();
    second.release().await.unwrap();
    assert_eq!(
        get_with_version(&store, &Path::from(path.as_str()))
            .await
            .unwrap(),
        before
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn stale_writer_cannot_enter_after_sweep_closes_and_scans_gate() {
    let backend = Arc::new(PausedUpdateStore::default());
    let store: Arc<dyn ObjectStore> = backend.clone();
    ready_control(&store, &gc_fence_path("repo").unwrap())
        .await
        .unwrap();
    backend.pause.store(true, Ordering::SeqCst);
    let writing_store = store.clone();
    let task =
        tokio::spawn(
            async move { GcFenceLease::acquire_writer(&writing_store, "repo", TTL).await },
        );
    tokio::time::timeout(Duration::from_secs(5), backend.entered.notified())
        .await
        .unwrap();
    let sweep = GcFenceLease::acquire_sweep(&store, "repo", TTL)
        .await
        .unwrap();
    assert_eq!(sweep.writer_epoch().unwrap().epoch, 0);
    backend.resume.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Err(CoordinationError::CasConflict { .. })));
    sweep.renew().await.unwrap();
    sweep.release().await.unwrap();
    let sweep = GcFenceLease::acquire_sweep(&store, "repo", TTL)
        .await
        .unwrap();
    assert_eq!(sweep.writer_epoch().unwrap().epoch, 2);
    sweep.release().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn delayed_renewal_cannot_restore_lost_authority() {
    for mode in [GcFenceMode::Writer, GcFenceMode::Sweep] {
        for loss in ["removed", "expired", "recreated", "sweep epoch"] {
            if loss == "sweep epoch" && mode == GcFenceMode::Writer {
                continue;
            }
            let backend = Arc::new(PausedUpdateStore::default());
            let store: Arc<dyn ObjectStore> = backend.clone();
            let lease = match mode {
                GcFenceMode::Writer => GcFenceLease::acquire_writer(&store, "repo", TTL)
                    .await
                    .unwrap(),
                GcFenceMode::Sweep => GcFenceLease::acquire_sweep(&store, "repo", TTL)
                    .await
                    .unwrap(),
            };
            backend.pause.store(true, Ordering::SeqCst);
            let renewing = lease.clone();
            let task = tokio::spawn(async move { renewing.renew().await });
            tokio::time::timeout(Duration::from_secs(5), backend.entered.notified())
                .await
                .unwrap();
            let path = gc_fence_path("repo").unwrap();
            let (mut control, _) = load_control(&store, &path).await.unwrap();
            if mode == GcFenceMode::Writer && loss != "recreated" {
                let Claim::Writer { path, offset, .. } = &lease.inner.claim else {
                    unreachable!();
                };
                let (mut ledger, _) = load_ledger(&store, path, &control).await.unwrap();
                let slot = &mut ledger.slots[*offset];
                if loss == "removed" {
                    slot.writer = None;
                    slot.epoch += 1;
                } else {
                    slot.writer.as_mut().unwrap().expires_at_backend = 1;
                }
                store
                    .put(
                        &Path::from(path.as_str()),
                        ledger.encode(path).unwrap().into(),
                    )
                    .await
                    .unwrap();
            } else {
                match loss {
                    "removed" => {
                        control.sweep = None;
                        control.acquisition = None;
                    }
                    "expired" => control.sweep.as_mut().unwrap().expires_at_backend = 1,
                    "recreated" => control.incarnation = uuid::Uuid::now_v7().to_string(),
                    "sweep epoch" => control.epoch += 1,
                    _ => unreachable!(),
                }
                store
                    .put(
                        &Path::from(path.as_str()),
                        encode(&path, &control).unwrap().into(),
                    )
                    .await
                    .unwrap();
            }
            backend.resume.notify_one();
            let result = tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .unwrap()
                .unwrap();
            assert!(
                matches!(result, Err(CoordinationError::GcFenceLost { .. })),
                "mode={mode:?}, loss={loss}, result={result:?}"
            );
        }
    }
}

#[tokio::test]
async fn lost_committed_responses_preserve_one_claim_and_complete_history() {
    for sweep in [false, true] {
        let backend = Arc::new(PausedUpdateStore::default());
        let store: Arc<dyn ObjectStore> = backend.clone();
        ready_control(&store, &gc_fence_path("repo").unwrap())
            .await
            .unwrap();
        backend.lose_response.store(true, Ordering::SeqCst);
        let lease = if sweep {
            GcFenceLease::acquire_sweep(&store, "repo", TTL)
                .await
                .unwrap()
        } else {
            GcFenceLease::acquire_writer(&store, "repo", TTL)
                .await
                .unwrap()
        };
        assert_eq!(lease.epoch(), 1);
        backend.lose_response.store(true, Ordering::SeqCst);
        lease.renew().await.unwrap();
        assert_eq!(lease.epoch(), 1);
        backend.lose_response.store(true, Ordering::SeqCst);
        lease.release().await.unwrap();
        let check = GcFenceLease::acquire_sweep(&store, "repo", TTL)
            .await
            .unwrap();
        assert_eq!(
            check.writer_epoch().unwrap().epoch,
            if sweep { 0 } else { 2 }
        );
        check.release().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn admitted_writer_renews_while_sweep_gate_is_closed() {
    let backend = Arc::new(PausedUpdateStore::default());
    let store: Arc<dyn ObjectStore> = backend.clone();
    let writer = GcFenceLease::acquire_writer(&store, "repo", TTL)
        .await
        .unwrap();
    let Claim::Writer { path, .. } = &writer.inner.claim else {
        unreachable!();
    };
    *backend.pause_get_path.lock().await = Some(path.clone());
    let sweeping_store = store.clone();
    let task =
        tokio::spawn(
            async move { GcFenceLease::acquire_sweep(&sweeping_store, "repo", TTL).await },
        );
    tokio::time::timeout(Duration::from_secs(5), backend.entered.notified())
        .await
        .unwrap();
    writer.renew().await.unwrap();
    backend.resume.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        result,
        Err(CoordinationError::GcFenceHeld { sweep: false, .. })
    ));
    writer.release().await.unwrap();
    GcFenceLease::acquire_sweep(&store, "repo", TTL)
        .await
        .unwrap()
        .release()
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelled_sweep_scan_releases_its_closed_gate() {
    let backend = Arc::new(PausedUpdateStore::default());
    let store: Arc<dyn ObjectStore> = backend.clone();
    let path = gc_fence_path("repo").unwrap();
    let (control, _) = ready_control(&store, &path).await.unwrap();
    *backend.pause_get_path.lock().await = Some(control.ledger_path(&path, 0));
    let sweeping_store = store.clone();
    let task =
        tokio::spawn(
            async move { GcFenceLease::acquire_sweep(&sweeping_store, "repo", TTL).await },
        );
    tokio::time::timeout(Duration::from_secs(5), backend.entered.notified())
        .await
        .unwrap();
    assert!(load_control(&store, &path).await.unwrap().0.sweep.is_some());
    task.abort();
    assert!(matches!(task.await, Err(error) if error.is_cancelled()));
    tokio::time::timeout(Duration::from_secs(5), async {
        while load_control(&store, &path).await.unwrap().0.sweep.is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let writer = GcFenceLease::acquire_writer(&store, "repo", TTL)
        .await
        .unwrap();
    writer.release().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn migration_conflict_requires_new_inspection_and_preserves_racing_history() {
    let backend = Arc::new(PausedUpdateStore::default());
    let store: Arc<dyn ObjectStore> = backend.clone();
    let path = gc_fence_path("repo").unwrap();
    let mut old = serde_json::json!({"schema_version":2,"incarnation":uuid::Uuid::now_v7().to_string(),"epoch":12,"writer_epoch":8,"writers":[],"sweep":null,"quarantine":[],"quarantine_block_until_backend":null});
    store
        .put(
            &Path::from(path.as_str()),
            encode(&path, &old).unwrap().into(),
        )
        .await
        .unwrap();
    backend.pause.store(true, Ordering::SeqCst);
    let upgrading_store = store.clone();
    let task = tokio::spawn(async move { upgrade_gc_fence(&upgrading_store, "repo", true).await });
    tokio::time::timeout(Duration::from_secs(5), backend.entered.notified())
        .await
        .unwrap();
    old["epoch"] = 14.into();
    old["writer_epoch"] = 10.into();
    let changed = encode(&path, &old).unwrap();
    store
        .put(&Path::from(path.as_str()), changed.clone().into())
        .await
        .unwrap();
    backend.resume.notify_one();
    assert!(
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert_eq!(
        store
            .get(&Path::from(path.as_str()))
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
        changed
    );
    assert!(upgrade_gc_fence(&store, "repo", true).await.unwrap());
    let sweep = GcFenceLease::acquire_sweep(&store, "repo", TTL)
        .await
        .unwrap();
    assert_eq!(sweep.writer_epoch().unwrap().epoch, 10);
    sweep.release().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn resumable_context_cannot_adopt_another_live_acquisition() {
    let backend = Arc::new(PausedUpdateStore::default());
    let store: Arc<dyn ObjectStore> = backend.clone();
    ready_control(&store, &gc_fence_path("repo").unwrap())
        .await
        .unwrap();
    backend.pause.store(true, Ordering::SeqCst);
    let first_store = store.clone();
    let task = tokio::spawn(async move {
        GcFenceLease::acquire_resumable_sweep(&first_store, "repo", "gc-run-shared", TTL).await
    });
    tokio::time::timeout(Duration::from_secs(5), backend.entered.notified())
        .await
        .unwrap();
    let second = GcFenceLease::acquire_resumable_sweep(&store, "repo", "gc-run-shared", TTL)
        .await
        .unwrap();
    backend.resume.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        result,
        Err(CoordinationError::GcFenceHeld { sweep: true, .. })
    ));
    second.renew().await.unwrap();
    second.release().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn suspended_writer_renewal_cannot_succeed_after_expiry_and_sweep() {
    let backend = Arc::new(PausedUpdateStore::default());
    let store: Arc<dyn ObjectStore> = backend.clone();
    let writer = GcFenceLease::acquire_writer(&store, "repo", TTL)
        .await
        .unwrap();
    backend.pause.store(true, Ordering::SeqCst);
    let renewing = writer.clone();
    let task = tokio::spawn(async move { renewing.renew().await });
    tokio::time::timeout(Duration::from_secs(5), backend.entered.notified())
        .await
        .unwrap();
    backend.clock_advance_secs.store(
        DEFAULT_GC_FENCE_QUARANTINE.as_secs() + TTL.as_secs() + 1,
        Ordering::SeqCst,
    );
    let sweep = GcFenceLease::acquire_sweep(&store, "repo", TTL)
        .await
        .unwrap();
    backend.resume.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Err(CoordinationError::GcFenceLost { .. })));
    sweep.release().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn suspended_writer_acquisition_cannot_return_an_expired_claim() {
    let backend = Arc::new(PausedUpdateStore::default());
    let store: Arc<dyn ObjectStore> = backend.clone();
    ready_control(&store, &gc_fence_path("repo").unwrap())
        .await
        .unwrap();
    backend.pause.store(true, Ordering::SeqCst);
    let writing_store = store.clone();
    let task =
        tokio::spawn(
            async move { GcFenceLease::acquire_writer(&writing_store, "repo", TTL).await },
        );
    tokio::time::timeout(Duration::from_secs(5), backend.entered.notified())
        .await
        .unwrap();
    backend
        .clock_advance_secs
        .store(TTL.as_secs() + 1, Ordering::SeqCst);
    backend.resume.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Err(CoordinationError::GcFenceLost { .. })));
}

#[tokio::test(flavor = "multi_thread")]
async fn suspended_sweep_renewal_cannot_return_expired_ownership() {
    let backend = Arc::new(PausedUpdateStore::default());
    let store: Arc<dyn ObjectStore> = backend.clone();
    let sweep = GcFenceLease::acquire_sweep(&store, "repo", TTL)
        .await
        .unwrap();
    backend.pause.store(true, Ordering::SeqCst);
    let renewing = sweep.clone();
    let task = tokio::spawn(async move { renewing.renew().await });
    tokio::time::timeout(Duration::from_secs(5), backend.entered.notified())
        .await
        .unwrap();
    backend
        .clock_advance_secs
        .store(TTL.as_secs() + 1, Ordering::SeqCst);
    backend.resume.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Err(CoordinationError::GcFenceLost { .. })));
}

#[tokio::test(flavor = "multi_thread")]
async fn expired_slot_retirement_cannot_erase_a_racing_live_claim() {
    let backend = Arc::new(PausedUpdateStore::default());
    let store: Arc<dyn ObjectStore> = backend.clone();
    let writer = GcFenceLease::acquire_writer(&store, "repo", TTL)
        .await
        .unwrap();
    super::tests::expire(&store, &writer, 1).await;
    let Claim::Writer { path, offset, .. } = &writer.inner.claim else {
        unreachable!();
    };
    *backend.pause_get_path.lock().await = Some(path.clone());
    let sweeping_store = store.clone();
    let task =
        tokio::spawn(
            async move { GcFenceLease::acquire_sweep(&sweeping_store, "repo", TTL).await },
        );
    tokio::time::timeout(Duration::from_secs(5), backend.entered.notified())
        .await
        .unwrap();
    backend.pause.store(true, Ordering::SeqCst);
    backend.resume.notify_one();
    tokio::time::timeout(Duration::from_secs(5), backend.entered.notified())
        .await
        .unwrap();
    let (control, _) = load_control(&store, &writer.inner.path).await.unwrap();
    let (mut ledger, version) = load_ledger(&store, path, &control).await.unwrap();
    let slot = &mut ledger.slots[*offset];
    let now = backend_unix_time(&store, &Path::from(path.as_str()))
        .await
        .unwrap();
    // A contender can have read open control before this sweep closed it.
    // Its outstanding slot CAS must still be respected until it drains.
    slot.epoch += 2;
    slot.writer = Some(Holder::new("late-contender", now, TTL).unwrap());
    let expected = ledger.encode(path).unwrap();
    update(
        &store,
        &Path::from(path.as_str()),
        expected.clone(),
        version,
    )
    .await
    .unwrap();
    backend.resume.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        result,
        Err(CoordinationError::GcFenceHeld { sweep: false, .. })
    ));
    assert_eq!(
        store
            .get(&Path::from(path.as_str()))
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
        expected
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn writer_opened_before_cutover_must_confirm_against_new_root() {
    let backend = Arc::new(PausedUpdateStore::default());
    let store: Arc<dyn ObjectStore> = backend.clone();
    let path = gc_fence_path("repo").unwrap();
    let (control, _) = ready_control(&store, &path).await.unwrap();
    let holder = "delayed".to_owned();
    *backend.pause_get_path.lock().await =
        Some(control.ledger_path(&path, writer::first_slot(&holder)));
    let contender = store.clone();
    let task = tokio::spawn(async move {
        writer::acquire(&contender, [("repo", holder)], TTL, Some(".crab")).await
    });
    backend.entered.notified().await;
    PublicationHandoff::acquire(&store, "repo")
        .await
        .unwrap()
        .commit(None, "host/.crab")
        .await
        .unwrap();
    backend.resume.notify_one();
    assert!(matches!(
        task.await.unwrap(),
        Err(CoordinationError::Configuration { .. })
    ));
    PublicationHandoff::acquire(&store, "repo")
        .await
        .unwrap()
        .abort()
        .await
        .unwrap();
}

#[tokio::test]
async fn plain_git_admission_only_claims_repository_storage() {
    let backend = Arc::new(PausedUpdateStore::default());
    let store: Arc<dyn ObjectStore> = backend.clone();
    PublicationHandoff::acquire(&store, "repo")
        .await
        .unwrap()
        .commit(None, "global")
        .await
        .unwrap();
    backend.requests.lock().unwrap().clear();
    let repo = GcFenceLease::acquire_git_writer(&store, "global", "repo", TTL)
        .await
        .unwrap();
    repo.release_committed_writer().await.unwrap();
    let requests = backend.requests.lock().unwrap().clone();
    let count = |verb| requests.iter().filter(|request| **request == verb).count();
    assert_eq!([count("GET"), count("HEAD"), count("PUT")], [4, 2, 4]);
}

#[tokio::test]
async fn lost_activation_response_leaves_the_committed_generation_readable() {
    let backend = Arc::new(PausedUpdateStore::default());
    let store: Arc<dyn ObjectStore> = backend.clone();
    let gate = PublicationHandoff::acquire(&store, "repo").await.unwrap();
    backend.lose_response.store(true, Ordering::SeqCst);
    assert!(gate.commit(None, "managed/.crab").await.is_err());
    let active = PublicationRoot::load(&store, "repo")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(active.global(), "managed/.crab");
    let admitted = GcFenceLease::acquire_git_writer(&store, active.global(), "repo", TTL)
        .await
        .unwrap();
    admitted.release().await.unwrap();
}

#[tokio::test]
async fn abandoned_direct_pin_needs_full_quarantine_on_both_clocks() {
    let backend = Arc::new(PausedUpdateStore::default());
    let store: Arc<dyn ObjectStore> = backend.clone();
    ready_control(&store, &gc_fence_path("repo").unwrap())
        .await
        .unwrap();
    let pin = DirectGitPin::acquire(&store, "repo", ".crab")
        .await
        .unwrap()
        .unwrap();
    let horizon = DEFAULT_GC_FENCE_QUARANTINE + DEFAULT_GC_FENCE_TTL;
    backend
        .clock_advance_secs
        .store(horizon.as_secs() + 1, Ordering::SeqCst);
    assert!(matches!(
        PublicationHandoff::acquire(&store, "repo").await,
        Err(CoordinationError::GcFenceHeld { sweep: false, .. })
    ));
    drop(pin);
    backend.clock_advance_secs.store(0, Ordering::SeqCst);
    backend
        .list_age_secs
        .store(horizon.as_secs() + 1, Ordering::SeqCst);
    PublicationHandoff::acquire(&store, "repo")
        .await
        .unwrap()
        .abort()
        .await
        .unwrap();
    backend.list_age_secs.store(0, Ordering::SeqCst);
    GcFenceLease::acquire_sweep(&store, "repo", TTL)
        .await
        .unwrap()
        .release()
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_publication_pins_recheck_each_slot_once_and_reject_expiry() {
    let backend = Arc::new(PausedUpdateStore::default());
    let store: Arc<dyn ObjectStore> = backend.clone();
    let leases = GcFenceLease::acquire_writers(&store, ["global", "repo"], TTL)
        .await
        .unwrap();
    let pin = PublicationPin {
        repository: uuid::Uuid::now_v7(),
        epoch: 1,
        attempt: uuid::Uuid::now_v7(),
    };
    let pairs = [[&leases[0], &leases[1]]; 4];
    backend.requests.lock().unwrap().clear();
    GcFenceLease::pin_publications(&pairs, pin).await.unwrap();
    let requests = backend.requests.lock().unwrap().clone();
    let count = |verb| requests.iter().filter(|request| **request == verb).count();
    // One domain pair, two control and ledger reads per domain, one clock.
    assert_eq!([count("PUT"), count("GET"), count("HEAD")], [3, 4, 1]);
    backend
        .clock_advance_secs
        .store(TTL.as_secs() + 1, Ordering::SeqCst);
    assert!(matches!(
        GcFenceLease::pin_publications(&pairs, pin).await,
        Err(CoordinationError::GcFenceLost { .. })
    ));
    backend.clock_advance_secs.store(0, Ordering::SeqCst);
    for lease in &leases {
        lease.release().await.unwrap();
        pin.retire(&store, lease.domain()).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn group_pin_rejects_wrong_domains_and_a_lost_nonleading_writer() {
    let backend = Arc::new(PausedUpdateStore::default());
    let store: Arc<dyn ObjectStore> = backend.clone();
    let pin = PublicationPin {
        repository: uuid::Uuid::now_v7(),
        epoch: 1,
        attempt: uuid::Uuid::now_v7(),
    };
    let [global, repo] = GcFenceLease::acquire_writers(&store, ["global", "repo"], TTL)
        .await
        .unwrap();
    let [other, second] = GcFenceLease::acquire_writers(&store, ["global", "repo"], TTL)
        .await
        .unwrap();
    backend.requests.lock().unwrap().clear();
    assert!(
        GcFenceLease::pin_publications(&[[&global, &repo], [&second, &other]], pin)
            .await
            .is_err()
    );
    assert!(backend.requests.lock().unwrap().is_empty());
    second.release().await.unwrap();
    assert!(matches!(
        GcFenceLease::pin_publications(&[[&global, &repo], [&other, &second]], pin).await,
        Err(CoordinationError::GcFenceLost { .. })
    ));
    for lease in [global, repo, other] {
        lease.release().await.unwrap();
        pin.retire(&store, lease.domain()).await.unwrap();
    }
}

#[tokio::test]
async fn owner_upload_checks_both_domains_and_leaves_sweep_history_without_clock_probes() {
    let backend = Arc::new(PausedUpdateStore::default());
    let store: Arc<dyn ObjectStore> = backend.clone();
    let repository = uuid::Uuid::now_v7();
    let pin = || PublicationPin {
        repository,
        epoch: 1,
        attempt: uuid::Uuid::now_v7(),
    };
    for domain in ["global", "repo"] {
        GcFenceLease::acquire_sweep(&store, domain, TTL)
            .await
            .unwrap()
            .release()
            .await
            .unwrap();
    }
    let initial = pin();
    initial
        .admit_upload(&store, "global", "repo")
        .await
        .unwrap();
    initial.retire_pair(&store, "global", "repo").await.unwrap();
    for domain in ["global", "repo"] {
        let path = gc_fence_path(domain).unwrap();
        let (control, _) = load_control(&store, &path).await.unwrap();
        assert!(control.direct_epoch > 0);
        assert_eq!(control.direct_epoch, control.epoch);
    }
    backend.requests.lock().unwrap().clear();
    let upload = pin();
    upload.admit_upload(&store, "global", "repo").await.unwrap();
    let decision = pin();
    decision.protect(&store, "global", "repo").await.unwrap();
    assert_eq!(
        *backend.requests.lock().unwrap(),
        ["PUT", "PUT", "GET", "GET", "PUT", "PUT"]
    );
    upload.retire_pair(&store, "global", "repo").await.unwrap();
    for domain in ["global", "repo"] {
        assert!(
            GcFenceLease::acquire_sweep(&store, domain, TTL)
                .await
                .is_err()
        );
    }
    decision
        .retire_pair(&store, "global", "repo")
        .await
        .unwrap();
    for domain in ["global", "repo"] {
        GcFenceLease::acquire_sweep(&store, domain, TTL)
            .await
            .unwrap()
            .release()
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn owner_upload_rejects_wrong_publication_root_and_excludes_handoff() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    PublicationHandoff::acquire(&store, "repo")
        .await
        .unwrap()
        .commit(None, "global")
        .await
        .unwrap();
    let pin = PublicationPin {
        repository: uuid::Uuid::now_v7(),
        epoch: 2,
        attempt: uuid::Uuid::now_v7(),
    };
    assert!(pin.admit_upload(&store, "other", "repo").await.is_err());
    pin.retire_pair(&store, "other", "repo").await.unwrap();
    let active = PublicationPin {
        attempt: uuid::Uuid::now_v7(),
        ..pin
    };
    active.admit_upload(&store, "global", "repo").await.unwrap();
    assert!(PublicationHandoff::acquire(&store, "repo").await.is_err());
    active.retire_pair(&store, "global", "repo").await.unwrap();
    PublicationHandoff::acquire(&store, "repo")
        .await
        .unwrap()
        .abort()
        .await
        .unwrap();
}
