use super::*;
use object_store::memory::InMemory;

fn root() -> RetainedReadRoot {
    RetainedReadRoot::new(blake3::hash(b"capture").to_hex().to_string(), 7).unwrap()
}

async fn fixture() -> (Arc<dyn ObjectStore>, Path, ReadRetentionLease) {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let path = Path::from("repo/reader/claim");
    let lease = ReadRetentionLease::create(store.clone(), path.clone(), root())
        .await
        .unwrap();
    (store, path, lease)
}

#[tokio::test]
async fn renewal_changes_content_and_release_retires_exact_capture() {
    let (store, path, mut lease) = fixture().await;
    let before = store.get(&path).await.unwrap().bytes().await.unwrap();
    lease.renew().await.unwrap();
    let after = store.get(&path).await.unwrap().bytes().await.unwrap();
    assert_ne!(before, after);
    let now = store.head(&path).await.unwrap().last_modified.timestamp();
    assert_eq!(
        retained_read_root(&store, &path, now).await.unwrap(),
        Some(root())
    );
    lease.release().await.unwrap();
    assert_eq!(retained_read_root(&store, &path, now).await.unwrap(), None);
}

#[tokio::test]
async fn acknowledged_requests_renew_once_and_release_only_the_last_revision() {
    let (store, path, lease) = fixture().await;
    let initial = lease.revision().unwrap();
    drop(lease);

    let (left, right) = tokio::join!(
        ReadRetentionLease::renew_acknowledged(store.clone(), path.clone(), "repo", &initial),
        ReadRetentionLease::renew_acknowledged(store.clone(), path.clone(), "repo", &initial),
    );
    let renewed = match (left, right) {
        (Ok(lease), Err(_)) | (Err(_), Ok(lease)) => lease.revision().unwrap(),
        _ => panic!("exactly one request may renew a claim revision"),
    };
    assert_ne!(renewed, initial);
    assert!(matches!(
        ReadRetentionLease::release_acknowledged(store.clone(), path.clone(), &initial).await,
        Err(CoordinationError::ReadRetentionLost { .. })
    ));
    for _ in 0..2 {
        ReadRetentionLease::release_acknowledged(store.clone(), path.clone(), &renewed)
            .await
            .unwrap();
    }
    assert!(matches!(
        ReadRetentionLease::renew_acknowledged(store, path, "repo", &renewed).await,
        Err(CoordinationError::ReadRetentionLost { .. })
    ));
}

#[tokio::test]
async fn credential_verification_observes_one_incarnation_without_changing_its_revision() {
    let (store, path, mut lease) = fixture().await;
    let initial = lease.revision().unwrap();
    lease.renew().await.unwrap();
    ReadRetentionLease::verify_active_incarnation(&store, &path, "repo", &initial.incarnation)
        .await
        .unwrap();
    assert!(matches!(
        ReadRetentionLease::verify_active_incarnation(&store, &path, "repo", "wrong").await,
        Err(CoordinationError::ReadRetentionLost { .. })
    ));
    // The native version last acknowledged by the reader still releases.
    lease.release().await.unwrap();
    assert!(matches!(
        ReadRetentionLease::verify_active_incarnation(&store, &path, "repo", &initial.incarnation)
            .await,
        Err(CoordinationError::ReadRetentionLost { .. })
    ));
}

#[tokio::test]
async fn acknowledged_request_cannot_revive_a_gc_retired_claim() {
    let (store, path, lease) = fixture().await;
    let revision = lease.revision().unwrap();
    let modified = store.head(&path).await.unwrap().last_modified.timestamp();
    let expired = modified + i64::try_from(READ_RETENTION_TTL.as_secs()).unwrap();
    retained_read_root(&store, &path, expired).await.unwrap();

    assert!(matches!(
        ReadRetentionLease::renew_acknowledged(store.clone(), path.clone(), "repo", &revision)
            .await,
        Err(CoordinationError::ReadRetentionLost { .. })
    ));
    assert!(matches!(
        ReadRetentionLease::release_acknowledged(store.clone(), path.clone(), &revision).await,
        Err(CoordinationError::ReadRetentionLost { .. })
    ));
    assert_eq!(
        load_read_retention_root(&store, &path).await.unwrap(),
        Some(root())
    );
}

#[test]
fn acknowledged_deadline_rejects_unknown_backend_age_or_a_late_request() {
    let path = Path::from("repo/reader/claim");
    let start = Instant::now();
    let half_life = i64::try_from((READ_RETENTION_TTL / 2).as_secs()).unwrap();
    let modified = 1_000;
    assert!(acknowledged_deadline(&path, start, modified, modified).is_ok());
    for (started, now) in [
        (start, modified - 1),
        (start, modified + half_life - 1),
        (start - Duration::from_secs(2), modified + half_life - 2),
    ] {
        assert!(matches!(
            acknowledged_deadline(&path, started, modified, now),
            Err(CoordinationError::ReadRetentionLost { .. })
        ));
    }
}

#[tokio::test]
async fn expired_owner_is_retired_before_quarantine_can_release_its_root() {
    let (store, path, mut lease) = fixture().await;
    let modified = store.head(&path).await.unwrap().last_modified.timestamp();
    let expired = modified + READ_RETENTION_TTL.as_secs() as i64;
    assert_eq!(
        retained_read_root(&store, &path, expired).await.unwrap(),
        Some(root())
    );
    assert!(lease.renew().await.is_err());
    assert!(matches!(
        lease.ensure_valid(),
        Err(CoordinationError::ReadRetentionLost { .. })
    ));
    let retired = store.head(&path).await.unwrap().last_modified.timestamp();
    let end = retired + DEFAULT_GC_FENCE_QUARANTINE.as_secs() as i64;
    assert_eq!(
        retained_read_root(&store, &path, end - 1).await.unwrap(),
        Some(root())
    );
    assert_eq!(retained_read_root(&store, &path, end).await.unwrap(), None);
    // Global planning retains the root until repository GC actually removes
    // the terminal claim and descriptor; a local clock cannot retire it.
    assert_eq!(
        load_read_retention_root(&store, &path).await.unwrap(),
        Some(root())
    );
}

#[tokio::test]
async fn elapsed_local_deadline_cannot_renew_or_recover_ownership() {
    let (store, path, mut lease) = fixture().await;
    lease.deadline = Some(Instant::now());
    let before = store.get(&path).await.unwrap().bytes().await.unwrap();
    for _ in 0..2 {
        assert!(matches!(
            lease.renew().await,
            Err(CoordinationError::ReadRetentionLost { .. })
        ));
    }
    assert_eq!(
        store.get(&path).await.unwrap().bytes().await.unwrap(),
        before
    );
}

#[tokio::test]
async fn existing_claim_cannot_be_replaced_by_another_capture() {
    let (store, path, _lease) = fixture().await;
    let other = RetainedReadRoot::new(blake3::hash(b"other").to_hex().to_string(), 5).unwrap();
    assert!(
        ReadRetentionLease::create(store.clone(), path.clone(), other)
            .await
            .is_err()
    );
    let now = store.head(&path).await.unwrap().last_modified.timestamp();
    assert_eq!(
        retained_read_root(&store, &path, now).await.unwrap(),
        Some(root())
    );
}

#[tokio::test]
async fn corrupt_or_oversized_claim_cannot_become_empty_gc_protection() {
    let (store, path, _lease) = fixture().await;
    for body in [
        Bytes::from_static(b"{}"),
        Bytes::from(vec![b' '; MAX_CLAIM_BYTES as usize + 1]),
    ] {
        store.put(&path, body.into()).await.unwrap();
        let now = store.head(&path).await.unwrap().last_modified.timestamp();
        assert!(retained_read_root(&store, &path, now).await.is_err());
    }
}

#[derive(Debug, Default)]
struct FaultStore {
    inner: InMemory,
    mode: std::sync::atomic::AtomicU8,
    entered: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}

impl std::fmt::Display for FaultStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("claim-fault-store")
    }
}

#[async_trait::async_trait]
impl ObjectStore for FaultStore {
    async fn put_opts(
        &self,
        path: &Path,
        payload: object_store::PutPayload,
        options: object_store::PutOptions,
    ) -> object_store::Result<object_store::PutResult> {
        let mode = if matches!(options.mode, object_store::PutMode::Update(_)) {
            self.mode.swap(0, std::sync::atomic::Ordering::SeqCst)
        } else {
            0
        };
        if mode == 1 {
            self.entered.notify_one();
            self.resume.notified().await;
        }
        let result = self.inner.put_opts(path, payload, options).await?;
        if mode == 2 {
            self.entered.notify_one();
            self.resume.notified().await;
        }
        if mode == 3 {
            return Err(object_store::Error::Generic {
                store: "test",
                source: "lost committed response".into(),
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
        self.inner.get_opts(path, options).await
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
        self.inner.list(prefix)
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

#[tokio::test(flavor = "multi_thread")]
async fn cancelled_renewal_cannot_resume_before_or_after_the_backend_commit() {
    for mode in [1, 2] {
        let backend = Arc::new(FaultStore::default());
        let store: Arc<dyn ObjectStore> = backend.clone();
        let path = Path::from("repo/reader/claim");
        let mut lease = ReadRetentionLease::create(store.clone(), path.clone(), root())
            .await
            .unwrap();
        backend
            .mode
            .store(mode, std::sync::atomic::Ordering::SeqCst);
        let mut renewal = Box::pin(lease.renew());
        tokio::select! {
            result = &mut renewal => panic!("renewal escaped its gate: {result:?}"),
            () = backend.entered.notified() => {},
        }
        drop(renewal);
        assert!(matches!(
            lease.renew().await,
            Err(CoordinationError::ReadRetentionLost { .. })
        ));
        assert_eq!(
            load_read_retention_root(&store, &path).await.unwrap(),
            Some(root())
        );
    }
}

#[tokio::test]
async fn lost_committed_renewal_response_cannot_release_or_recover_the_unknown_version() {
    let backend = Arc::new(FaultStore::default());
    let store: Arc<dyn ObjectStore> = backend.clone();
    let path = Path::from("repo/reader/claim");
    let mut lease = ReadRetentionLease::create(store.clone(), path.clone(), root())
        .await
        .unwrap();
    backend.mode.store(3, std::sync::atomic::Ordering::SeqCst);
    assert!(lease.renew().await.is_err());
    assert!(lease.ensure_valid().is_err());
    assert!(lease.release().await.is_err());
    assert_eq!(
        load_read_retention_root(&store, &path).await.unwrap(),
        Some(root())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn racing_retirement_and_renewal_have_one_conditional_winner_in_both_orders() {
    for retirement_first in [true, false] {
        let backend = Arc::new(FaultStore::default());
        let store: Arc<dyn ObjectStore> = backend.clone();
        let path = Path::from("repo/reader/claim");
        let mut lease = ReadRetentionLease::create(store.clone(), path.clone(), root())
            .await
            .unwrap();
        let expired = store.head(&path).await.unwrap().last_modified.timestamp()
            + READ_RETENTION_TTL.as_secs() as i64;
        backend.mode.store(1, std::sync::atomic::Ordering::SeqCst);
        if retirement_first {
            let mut retire = Box::pin(retained_read_root(&store, &path, expired));
            tokio::select! {
                result = &mut retire => panic!("retirement escaped its gate: {result:?}"),
                () = backend.entered.notified() => {},
            }
            lease.renew().await.unwrap();
            backend.resume.notify_one();
            assert!(retire.await.is_err());
            lease.ensure_valid().unwrap();
        } else {
            let mut renewal = Box::pin(lease.renew());
            tokio::select! {
                result = &mut renewal => panic!("renewal escaped its gate: {result:?}"),
                () = backend.entered.notified() => {},
            }
            retained_read_root(&store, &path, expired).await.unwrap();
            backend.resume.notify_one();
            assert!(renewal.await.is_err());
            assert!(lease.ensure_valid().is_err());
        }
        assert_eq!(
            load_read_retention_root(&store, &path).await.unwrap(),
            Some(root())
        );
    }
}
