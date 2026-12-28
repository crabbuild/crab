use super::*;
use object_store::{ObjectStoreExt, memory::InMemory};
use std::sync::atomic::AtomicU64;

#[derive(Debug, Default)]
struct ObservedStore {
    inner: InMemory,
    writes: AtomicU64,
    get_count: AtomicU64,
    renew_after_get: AtomicU64,
    oversized_get: AtomicBool,
    deny_get: AtomicBool,
    list_kind: AtomicU64,
    identity_case: AtomicU64,
    body_polled: Arc<AtomicBool>,
}

impl std::fmt::Display for ObservedStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("observed-domain-inspection")
    }
}

#[async_trait::async_trait]
impl ObjectStore for ObservedStore {
    async fn put_opts(
        &self,
        path: &Path,
        payload: object_store::PutPayload,
        options: object_store::PutOptions,
    ) -> object_store::Result<object_store::PutResult> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        self.inner.put_opts(path, payload, options).await
    }

    async fn put_multipart_opts(
        &self,
        path: &Path,
        options: object_store::PutMultipartOptions,
    ) -> object_store::Result<Box<dyn object_store::MultipartUpload>> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        self.inner.put_multipart_opts(path, options).await
    }

    async fn get_opts(
        &self,
        path: &Path,
        options: object_store::GetOptions,
    ) -> object_store::Result<object_store::GetResult> {
        let count = self.get_count.fetch_add(1, Ordering::SeqCst) + 1;
        if self.deny_get.load(Ordering::SeqCst) {
            return Err(object_store::Error::PermissionDenied {
                path: path.to_string(),
                source: "synthetic read denied".into(),
            });
        }
        if count == self.renew_after_get.load(Ordering::SeqCst) {
            self.inner
                .put(path, Bytes::from_static(b"changed during capture").into())
                .await?;
        }
        let mut result = self.inner.get_opts(path, options).await?;
        let identity_case = self.identity_case.load(Ordering::SeqCst);
        if identity_case != 0 {
            match identity_case {
                1 | 8 => result.meta.version = Some("body-version".into()),
                2 => result.meta.version = Some("different-version".into()),
                3 => {
                    result.meta.version = Some(
                        if count < 4 {
                            "first-version"
                        } else {
                            "second-version"
                        }
                        .into(),
                    )
                }
                4..=6 => result.meta.version = Some("null".into()),
                7 => result.meta.version = Some("x".repeat(MAX_METADATA_BYTES)),
                9 => {
                    result.meta.e_tag = Some("different-etag".into());
                    result.meta.version = Some("body-version".into());
                }
                _ => unreachable!(),
            }
            match identity_case {
                4 | 8 => result.meta.e_tag = None,
                5 => result.meta.e_tag = Some("W/weak-etag".into()),
                _ => (),
            }
            let polled = self.body_polled.clone();
            result.payload = object_store::GetResultPayload::Stream(Box::pin(
                futures_util::stream::once(async move {
                    polled.store(true, Ordering::SeqCst);
                    Ok(Bytes::new())
                }),
            ));
        }
        if self.oversized_get.load(Ordering::SeqCst) {
            result.meta.size = MAX_BODY_BYTES + 1;
            result.range = 0..result.meta.size;
            let polled = self.body_polled.clone();
            result.payload = object_store::GetResultPayload::Stream(Box::pin(
                futures_util::stream::once(async move {
                    polled.store(true, Ordering::SeqCst);
                    Ok(Bytes::new())
                }),
            ));
        }
        Ok(result)
    }

    fn delete_stream(
        &self,
        paths: futures_util::stream::BoxStream<'static, object_store::Result<Path>>,
    ) -> futures_util::stream::BoxStream<'static, object_store::Result<Path>> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        self.inner.delete_stream(paths)
    }

    fn list(
        &self,
        prefix: Option<&Path>,
    ) -> futures_util::stream::BoxStream<'static, object_store::Result<ObjectMeta>> {
        let kind = self.list_kind.load(Ordering::SeqCst);
        let count = match kind {
            1 => MAX_KEYS as u64 + 1,
            2 => MAX_TOTAL_BODY_BYTES / MAX_BODY_BYTES + 1,
            _ => 1,
        };
        if kind == 0 {
            let identity_case = self.identity_case.load(Ordering::SeqCst);
            return Box::pin(self.inner.list(prefix).map(move |item| {
                item.map(|mut meta| {
                    match identity_case {
                        2 => meta.version = Some("listed-version".into()),
                        4 | 5 | 8 => {
                            meta.e_tag = None;
                            meta.version = None;
                        }
                        9 => meta.e_tag = Some("listed-etag".into()),
                        _ => (),
                    }
                    meta
                })
            }));
        }
        if kind == 5 {
            return Box::pin(self.inner.list(prefix).filter(|entry| {
                futures_util::future::ready(!entry.as_ref().is_ok_and(|meta| {
                    meta.location
                        .as_ref()
                        .starts_with("repo/locks/internal/gc-fence/state")
                }))
            }));
        }
        Box::pin(self.inner.list(prefix).flat_map(move |meta| {
            futures_util::stream::iter((0..count).map(move |index| {
                let mut meta = meta.as_ref().unwrap().clone();
                meta.location = Path::from(format!("repo/locks/internal/probe-{index:06}/lock"));
                match kind {
                    2 => meta.size = MAX_BODY_BYTES,
                    3 => meta.e_tag = Some("x".repeat(MAX_METADATA_BYTES)),
                    _ => (),
                }
                Ok(meta)
            }))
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
        self.writes.fetch_add(1, Ordering::SeqCst);
        self.inner.copy_opts(from, to, options).await
    }
}

fn store() -> (Arc<ObservedStore>, Arc<dyn ObjectStore>) {
    let backend = Arc::new(ObservedStore::default());
    (backend.clone(), backend)
}

const TTL: Duration = Duration::from_secs(30);

fn stable(result: DomainInspection) -> (Option<GcWriterEpoch>, Vec<String>, String) {
    match result {
        DomainInspection::Stable {
            writer_epoch,
            recognized_keys,
            capture_blake3,
            ..
        } => (writer_epoch, recognized_keys, capture_blake3),
        other => panic!("expected stable observation, got {other:?}"),
    }
}

#[tokio::test]
async fn inspection_is_zero_write_for_absent_released_and_actual_owned_domains() {
    let (backend, store) = store();
    let absent = inspect_domain(&store, "repo", None).await.unwrap();
    assert!(matches!(
        &absent,
        DomainInspection::Stable {
            renewal_keys: None,
            ..
        }
    ));
    let empty = stable(absent);
    assert_eq!(empty.0, None);
    assert!(empty.1.is_empty());
    assert_eq!(backend.writes.load(Ordering::SeqCst), 0);
    let writer = GcFenceLease::acquire_writer(&store, "repo", TTL)
        .await
        .unwrap();
    writer.release().await.unwrap();
    let before = backend.writes.load(Ordering::SeqCst);
    let unowned = inspect_domain(&store, "repo", None).await.unwrap();
    assert!(matches!(
        &unowned,
        DomainInspection::Stable {
            renewal_keys: None,
            ..
        }
    ));
    let released = stable(unowned);
    assert_eq!(released.0.as_ref().unwrap().epoch, 2);
    assert_eq!(
        released
            .1
            .iter()
            .filter(|key| !key.ends_with("/clock"))
            .count(),
        9
    );
    assert_eq!(
        stable(inspect_domain(&store, "repo", None).await.unwrap()),
        released
    );
    assert_eq!(backend.writes.load(Ordering::SeqCst), before);
    let sweep = GcFenceLease::acquire_sweep(&store, "repo", TTL)
        .await
        .unwrap();
    sweep.renew().await.unwrap();
    let before = backend.writes.load(Ordering::SeqCst);
    let owned = inspect_domain(&store, "repo", Some(&sweep)).await.unwrap();
    match &owned {
        DomainInspection::Stable {
            renewal_keys: Some(keys),
            recognized_keys,
            ..
        } => {
            let control = gc_fence_path("repo").unwrap();
            let clock = crate::push_lock::backend_clock_path(&Path::from(control.as_str()));
            assert_eq!(
                keys,
                &[
                    control.strip_prefix("repo/").unwrap(),
                    clock.as_ref().strip_prefix("repo/").unwrap()
                ]
            );
            assert!(keys.iter().all(|key| recognized_keys.contains(key)));
        }
        other => panic!("actual owner must describe only its renewal keys: {other:?}"),
    }
    let own = stable(owned);
    assert_eq!(own.0, released.0);
    assert_eq!(backend.writes.load(Ordering::SeqCst), before);
    sweep.release().await.unwrap();
    assert_eq!(
        inspect_domain(&store, "repo", Some(&sweep)).await.unwrap(),
        DomainInspection::Unsupported
    );
}

#[tokio::test]
async fn inspection_blocks_recorded_holders_even_after_expiry_and_quarantine() {
    for sweep_mode in [false, true] {
        for expiry in [i64::MAX / 2, 1] {
            let (backend, store) = store();
            let lease = if sweep_mode {
                GcFenceLease::acquire_sweep(&store, "repo", TTL)
                    .await
                    .unwrap()
            } else {
                GcFenceLease::acquire_writer(&store, "repo", TTL)
                    .await
                    .unwrap()
            };
            super::super::tests::expire(&store, &lease, expiry).await;
            let before = backend.writes.load(Ordering::SeqCst);
            assert_eq!(
                inspect_domain(&store, "repo", None).await.unwrap(),
                DomainInspection::Owned {
                    kind: if sweep_mode {
                        CoordinationHolderKind::Sweep
                    } else {
                        CoordinationHolderKind::Writer
                    },
                    appears_expired: expiry == 1,
                }
            );
            assert_eq!(backend.writes.load(Ordering::SeqCst), before);
        }
    }
}

#[tokio::test]
async fn inspection_checks_actual_store_domain_mode_and_acquisition() {
    let (_, store) = store();
    let writer = GcFenceLease::acquire_writer(&store, "repo", TTL)
        .await
        .unwrap();
    assert_eq!(
        inspect_domain(&store, "repo", Some(&writer)).await.unwrap(),
        DomainInspection::Unsupported
    );
    writer.release().await.unwrap();
    let sweep = GcFenceLease::acquire_sweep(&store, "repo", TTL)
        .await
        .unwrap();
    let different: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    assert_eq!(
        inspect_domain(&different, "repo", Some(&sweep))
            .await
            .unwrap(),
        DomainInspection::Unsupported
    );
    assert_eq!(
        inspect_domain(&store, "other", Some(&sweep)).await.unwrap(),
        DomainInspection::Unsupported
    );
    let (mut control, version) = load_control(&store, &sweep.inner.path).await.unwrap();
    control.acquisition = Some(uuid::Uuid::now_v7().to_string());
    update(
        &store,
        &Path::from(sweep.inner.path.as_str()),
        encode(&sweep.inner.path, &control).unwrap(),
        version,
    )
    .await
    .unwrap();
    assert_eq!(
        inspect_domain(&store, "repo", Some(&sweep)).await.unwrap(),
        DomainInspection::Unsupported
    );
}

#[tokio::test]
async fn inspection_validates_last_slot_and_refuses_unknown_incarnations_or_controls() {
    for case in [
        "missing",
        "malformed",
        "unknown incarnation",
        "unknown control",
        "nonempty clock",
        "unready control",
        "retired schema",
        "wrong slot incarnation",
        "duplicate expired writers",
        "exhausted slot",
    ] {
        let (backend, store) = store();
        let path = gc_fence_path("repo").unwrap();
        let (control, _) = ready_control(&store, &path).await.unwrap();
        let last = control.ledger_path(&path, 63);
        match case {
            "missing" => store.delete(&Path::from(last)).await.unwrap(),
            "malformed" => {
                store
                    .put(&Path::from(last), Bytes::from_static(b"{}").into())
                    .await
                    .unwrap();
            }
            "unknown incarnation" => {
                store
                    .put(
                        &Path::from(slot_path(&path, &uuid::Uuid::now_v7().to_string(), 0)),
                        encode(&path, &Slot::empty(&control)).unwrap().into(),
                    )
                    .await
                    .unwrap();
            }
            "unknown control" => {
                store
                    .put(&Path::from("repo/locks/unknown"), Bytes::new().into())
                    .await
                    .unwrap();
            }
            "nonempty clock" => {
                store
                    .put(
                        &Path::from("repo/locks/clock"),
                        Bytes::from_static(b"x").into(),
                    )
                    .await
                    .unwrap();
            }
            "unready control" | "retired schema" => {
                let mut changed = control.clone();
                if case == "unready control" {
                    changed.ready = false;
                } else {
                    changed.schema_version = 2;
                }
                store
                    .put(
                        &Path::from(path.as_str()),
                        encode(&path, &changed).unwrap().into(),
                    )
                    .await
                    .unwrap();
            }
            "wrong slot incarnation" | "exhausted slot" => {
                let mut ledger = WriterLedger::empty(&control);
                let changed = ledger.slots.last_mut().unwrap();
                if case == "wrong slot incarnation" {
                    changed.incarnation = uuid::Uuid::now_v7().to_string();
                } else {
                    changed.epoch = u64::MAX;
                }
                store
                    .put(
                        &Path::from(last.as_str()),
                        ledger.encode(&last).unwrap().into(),
                    )
                    .await
                    .unwrap();
            }
            "duplicate expired writers" => {
                let mut changed = Slot::empty(&control);
                changed.epoch = 1;
                changed.writer = Some(Holder {
                    holder: "same-expired-holder".into(),
                    expires_at_backend: 1,
                    lease_secs: 30,
                });
                for index in [0, 63] {
                    let key = control.ledger_path(&path, index);
                    let mut ledger = WriterLedger::empty(&control);
                    ledger.slots[index % control.ledger_width()] = changed.clone();
                    store
                        .put(
                            &Path::from(key.as_str()),
                            ledger.encode(&key).unwrap().into(),
                        )
                        .await
                        .unwrap();
                }
            }
            _ => unreachable!(),
        }
        let before = backend.writes.load(Ordering::SeqCst);
        assert_eq!(
            inspect_domain(&store, "repo", None).await.unwrap(),
            DomainInspection::Unsupported,
            "{case}"
        );
        assert_eq!(backend.writes.load(Ordering::SeqCst), before);
    }
}

#[tokio::test]
async fn inspection_recognizes_only_canonical_released_push_locks_and_empty_clocks() {
    for internal in [false, true] {
        for expiry in [0, 1, u64::MAX / 2] {
            let (backend, store) = store();
            let path = if internal {
                internal_lock_path("repo", "git-ref-namespace").unwrap()
            } else {
                push_lock_path("repo", "refs/heads/main").unwrap()
            };
            let payload = crate::push_lock::PushLockPayload::new(
                "owned-test-holder",
                expiry,
                if expiry == 0 { 0 } else { 30 },
            );
            store
                .put(
                    &Path::from(path.as_str()),
                    serialize_payload(&path, &payload).unwrap().into(),
                )
                .await
                .unwrap();
            store
                .put(&Path::from(format!("{path}/clock")), Bytes::new().into())
                .await
                .unwrap();
            let before = backend.writes.load(Ordering::SeqCst);
            let result = inspect_domain(&store, "repo", None).await.unwrap();
            if expiry == 0 {
                assert_eq!(stable(result).1.len(), 2);
            } else {
                assert_eq!(
                    result,
                    DomainInspection::Owned {
                        kind: CoordinationHolderKind::PushLock,
                        appears_expired: expiry == 1
                    }
                );
            }
            assert_eq!(backend.writes.load(Ordering::SeqCst), before);
        }
    }
}

#[tokio::test]
async fn inspection_rejects_changed_provider_identities_and_oversized_get_before_body_poll() {
    for oversized in [false, true] {
        let (backend, store) = store();
        store
            .put(&Path::from("repo/locks/clock"), Bytes::new().into())
            .await
            .unwrap();
        let before = backend.writes.load(Ordering::SeqCst);
        if oversized {
            backend.oversized_get.store(true, Ordering::SeqCst);
        } else {
            backend.renew_after_get.store(2, Ordering::SeqCst);
        }
        assert_eq!(
            inspect_domain(&store, "repo", None).await.unwrap(),
            DomainInspection::Unsupported
        );
        assert_eq!(backend.writes.load(Ordering::SeqCst), before);
        assert!(!backend.body_polled.load(Ordering::SeqCst));
    }
}

#[tokio::test]
async fn inspection_requires_bounded_complete_metadata_and_bodies_before_get() {
    for kind in 1..=3 {
        let (backend, store) = store();
        store
            .put(&Path::from("repo/locks/clock"), Bytes::new().into())
            .await
            .unwrap();
        backend.list_kind.store(kind, Ordering::SeqCst);
        let before = backend.writes.load(Ordering::SeqCst);
        assert_eq!(
            inspect_domain(&store, "repo", None).await.unwrap(),
            DomainInspection::Unsupported,
            "list case {kind}"
        );
        assert_eq!(backend.get_count.load(Ordering::SeqCst), 0);
        assert_eq!(backend.writes.load(Ordering::SeqCst), before);
    }
    let (backend, store) = store();
    store
        .put(
            &Path::from("repo/locks/clock"),
            Bytes::from(vec![0; MAX_BODY_BYTES as usize + 1]).into(),
        )
        .await
        .unwrap();
    assert_eq!(
        inspect_domain(&store, "repo", None).await.unwrap(),
        DomainInspection::Unsupported
    );
    assert_eq!(backend.get_count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn inspection_uses_all_slot_history_and_rejects_unknown_push_payload_fields() {
    let (backend, store) = store();
    let path = gc_fence_path("repo").unwrap();
    let (mut control, version) = ready_control(&store, &path).await.unwrap();
    control.writer_epoch = 10;
    update(
        &store,
        &Path::from(path.as_str()),
        encode(&path, &control).unwrap(),
        version,
    )
    .await
    .unwrap();
    for (group, key) in control.ledgers(&path).enumerate() {
        let mut ledger = WriterLedger::empty(&control);
        for (offset, slot) in ledger.slots.iter_mut().enumerate() {
            slot.epoch = 2 * (group * control.ledger_width() + offset) as u64;
        }
        store
            .put(
                &Path::from(key.as_str()),
                ledger.encode(&key).unwrap().into(),
            )
            .await
            .unwrap();
    }
    let before = backend.writes.load(Ordering::SeqCst);
    assert_eq!(
        stable(inspect_domain(&store, "repo", None).await.unwrap())
            .0
            .unwrap()
            .epoch,
        10 + 63 * 64
    );
    assert_eq!(backend.writes.load(Ordering::SeqCst), before);
    let key = internal_lock_path("repo", "git-ref-namespace").unwrap();
    let body = Bytes::from_static(
        br#"{"holder":"old-holder","expires_at":0,"lease_secs":0,"unknown_owner":"new-holder"}"#,
    );
    store
        .put(&Path::from(key.as_str()), body.into())
        .await
        .unwrap();
    assert_eq!(
        inspect_domain(&store, "repo", None).await.unwrap(),
        DomainInspection::Unsupported
    );
}

#[tokio::test]
async fn own_claim_observation_never_substitutes_for_backend_expiry_validation() {
    let (backend, store) = store();
    let lease = GcFenceLease::acquire_sweep(&store, "repo", TTL)
        .await
        .unwrap();
    super::super::tests::expire(&store, &lease, 1).await;
    let before = backend.writes.load(Ordering::SeqCst);
    assert_eq!(
        stable(inspect_domain(&store, "repo", Some(&lease)).await.unwrap()).0,
        Some(lease.writer_epoch().unwrap())
    );
    assert_eq!(backend.writes.load(Ordering::SeqCst), before);
    assert!(matches!(
        lease.read_retention_time().await,
        Err(CoordinationError::GcFenceLost { .. })
    ));
}

#[tokio::test]
async fn inspection_preserves_provider_read_denial_instead_of_reporting_absence() {
    let (backend, store) = store();
    store
        .put(&Path::from("repo/locks/clock"), Bytes::new().into())
        .await
        .unwrap();
    backend.deny_get.store(true, Ordering::SeqCst);
    let before = backend.writes.load(Ordering::SeqCst);
    assert!(matches!(
        inspect_domain(&store, "repo", None).await,
        Err(CoordinationError::ObjectStore {
            source: object_store::Error::PermissionDenied { .. },
            ..
        })
    ));
    assert_eq!(backend.writes.load(Ordering::SeqCst), before);
}

#[tokio::test]
async fn inspection_never_infers_fixed_control_absence_from_an_incomplete_list() {
    let (backend, store) = store();
    ready_control(&store, &gc_fence_path("repo").unwrap())
        .await
        .unwrap();
    backend.list_kind.store(5, Ordering::SeqCst);
    let before = backend.writes.load(Ordering::SeqCst);
    assert_eq!(
        inspect_domain(&store, "repo", None).await.unwrap(),
        DomainInspection::Unsupported
    );
    assert_eq!(backend.writes.load(Ordering::SeqCst), before);
}

#[path = "inspection_provider_tests.rs"]
mod provider;

#[tokio::test]
async fn activity_observation_detects_completed_writers_and_sweeps_without_writing() {
    let (backend, store) = store();
    let writer = GcFenceLease::acquire_writer(&store, "repo", TTL)
        .await
        .unwrap();
    assert!(GcActivity::observe(&store, "repo").await.unwrap().is_none());
    writer.release().await.unwrap();
    let writes = backend.writes.load(Ordering::SeqCst);
    let reads = backend.get_count.load(Ordering::SeqCst);
    let first = GcActivity::observe(&store, "repo").await.unwrap().unwrap();
    assert_eq!(backend.get_count.load(Ordering::SeqCst) - reads, 9);
    assert_eq!(backend.writes.load(Ordering::SeqCst), writes);
    let writer = GcFenceLease::acquire_writer(&store, "repo", TTL)
        .await
        .unwrap();
    writer.release().await.unwrap();
    let next = GcActivity::observe(&store, "repo").await.unwrap().unwrap();
    assert_ne!(first, next);
    let sweep = GcFenceLease::acquire_sweep(&store, "repo", TTL)
        .await
        .unwrap();
    assert!(GcActivity::observe(&store, "repo").await.unwrap().is_none());
    sweep.release().await.unwrap();
    assert_ne!(
        next,
        GcActivity::observe(&store, "repo").await.unwrap().unwrap()
    );
}
