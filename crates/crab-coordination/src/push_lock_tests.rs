use super::*;
use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use object_store::memory::InMemory;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta,
    PutMultipartOptions, PutOptions, PutPayload, PutResult,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

fn memory_store() -> Arc<dyn ObjectStore> {
    Arc::new(InMemory::new())
}

#[derive(Debug)]
struct RequestCountingStore {
    inner: Arc<InMemory>,
    requests: Arc<AtomicUsize>,
    fail_next_create: AtomicBool,
    fail_next_get: AtomicBool,
    fail_next_update: AtomicBool,
    claim_before_update: AtomicBool,
    renew_release_races: AtomicUsize,
}

impl RequestCountingStore {
    fn with_release_races(races: usize) -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(InMemory::new()),
            requests: Arc::new(AtomicUsize::new(0)),
            fail_next_create: AtomicBool::new(false),
            fail_next_get: AtomicBool::new(false),
            fail_next_update: AtomicBool::new(false),
            claim_before_update: AtomicBool::new(false),
            renew_release_races: AtomicUsize::new(races),
        })
    }

    fn consume_release_race(&self) -> bool {
        let mut remaining = self.renew_release_races.load(Ordering::Acquire);
        while remaining > 0 {
            match self.renew_release_races.compare_exchange_weak(
                remaining,
                remaining - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(actual) => remaining = actual,
            }
        }
        false
    }

    fn fail_next_create(&self) {
        self.fail_next_create.store(true, Ordering::Release);
    }

    fn fail_next_get(&self) {
        self.fail_next_get.store(true, Ordering::Release);
    }

    fn fail_next_update(&self) {
        self.fail_next_update.store(true, Ordering::Release);
    }
}

impl std::fmt::Display for RequestCountingStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("request-counting-store")
    }
}

#[async_trait::async_trait]
impl ObjectStore for RequestCountingStore {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        options: PutOptions,
    ) -> object_store::Result<PutResult> {
        self.requests.fetch_add(1, Ordering::Relaxed);
        if matches!(&options.mode, PutMode::Create)
            && self.fail_next_create.swap(false, Ordering::AcqRel)
        {
            return Err(object_store::Error::Generic {
                store: "test",
                source: "service unavailable: slow down".into(),
            });
        }
        if matches!(&options.mode, PutMode::Update(_))
            && self.fail_next_update.swap(false, Ordering::AcqRel)
        {
            return Err(object_store::Error::Generic {
                store: "test",
                source: "service unavailable: slow down".into(),
            });
        }
        if matches!(&options.mode, PutMode::Update(_))
            && self.claim_before_update.swap(false, Ordering::AcqRel)
        {
            let successor = serialize_payload(
                location.as_ref(),
                &PushLockPayload::new("successor", unix_now() + 60, 60),
            )
            .unwrap();
            self.inner
                .put_opts(location, successor.into(), options.clone())
                .await?;
        }
        if matches!(&options.mode, PutMode::Update(_)) && self.consume_release_race() {
            let mut current: PushLockPayload =
                serde_json::from_slice(&self.inner.get(location).await?.bytes().await?).unwrap();
            current.expires_at += 1;
            // A renewal keeps the holder but advances the conditional token
            // after release read it and before its tombstone CAS arrives.
            self.inner
                .put(
                    location,
                    serialize_payload(location.as_ref(), &current)
                        .unwrap()
                        .into(),
                )
                .await?;
        }
        self.inner.put_opts(location, payload, options).await
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        options: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, options).await
    }

    async fn get_opts(
        &self,
        location: &Path,
        options: GetOptions,
    ) -> object_store::Result<GetResult> {
        self.requests.fetch_add(1, Ordering::Relaxed);
        if self.fail_next_get.swap(false, Ordering::AcqRel) {
            return Err(object_store::Error::Generic {
                store: "test",
                source: "service unavailable: slow down".into(),
            });
        }
        self.inner.get_opts(location, options).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<Path>>,
    ) -> BoxStream<'static, object_store::Result<Path>> {
        self.inner.delete_stream(locations)
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &Path,
        to: &Path,
        options: CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

#[tokio::test]
async fn locator_publishers_serialize_on_reserved_lock() {
    let store = memory_store();
    let first = PushLock::acquire_internal(
        &store,
        "org/repo",
        GIT_OBJECT_LOCATOR_RESOURCE,
        Duration::from_secs(60),
    )
    .await
    .unwrap();

    let blocked = PushLock::acquire_internal(
        &store,
        "org/repo",
        GIT_OBJECT_LOCATOR_RESOURCE,
        Duration::from_secs(60),
    )
    .await;
    assert!(matches!(
        blocked,
        Err(CoordinationError::PushLockHeld { .. })
    ));

    first.release().await.unwrap();
    PushLock::acquire_internal(
        &store,
        "org/repo",
        GIT_OBJECT_LOCATOR_RESOURCE,
        Duration::from_secs(60),
    )
    .await
    .unwrap()
    .release()
    .await
    .unwrap();
}

#[tokio::test]
async fn oversized_lease_deadlines_fail_before_storage_requests() {
    let requests = Arc::new(AtomicUsize::new(0));
    let store: Arc<dyn ObjectStore> = Arc::new(RequestCountingStore {
        inner: Arc::new(InMemory::new()),
        requests: Arc::clone(&requests),
        fail_next_create: AtomicBool::new(false),
        fail_next_get: AtomicBool::new(false),
        fail_next_update: AtomicBool::new(false),
        claim_before_update: AtomicBool::new(false),
        renew_release_races: AtomicUsize::new(0),
    });
    let mut context = PushLockAcquireContext::new(Arc::clone(&store));
    for operation in 0..3 {
        let result = match operation {
            0 => {
                context
                    .acquire_ref("repo", "refs/heads/main", Duration::MAX)
                    .await
            }
            1 => {
                context
                    .acquire_internal("repo", GIT_MANIFEST_RESOURCE, Duration::MAX)
                    .await
            }
            _ => {
                context
                    .try_acquire_internal("repo", GIT_MANIFEST_RESOURCE, Duration::MAX)
                    .await
            }
        };
        assert!(matches!(
            result,
            Err(CoordinationError::Configuration { .. })
        ));
    }
    let result = PushLock::renew_if_holder(&store, "repo/lock", "owner", Duration::MAX).await;
    assert!(matches!(
        result,
        Err(CoordinationError::Configuration { .. })
    ));
    assert_eq!(requests.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn lock_release_retries_transient_update() {
    let inner = Arc::new(InMemory::new());
    let requests = Arc::new(AtomicUsize::new(0));
    let metered = Arc::new(RequestCountingStore {
        inner,
        requests: Arc::clone(&requests),
        fail_next_create: AtomicBool::new(false),
        fail_next_get: AtomicBool::new(false),
        fail_next_update: AtomicBool::new(false),
        claim_before_update: AtomicBool::new(false),
        renew_release_races: AtomicUsize::new(0),
    });
    let store: Arc<dyn ObjectStore> = metered.clone();
    let lock = PushLock::acquire_internal(
        &store,
        "org/repo",
        GIT_OBJECT_LOCATOR_RESOURCE,
        Duration::from_secs(60),
    )
    .await
    .unwrap();
    let path = Path::from(lock.path());
    metered.fail_next_update();

    lock.release().await.unwrap();

    let (body, _) = get_with_version(&store, &path).await.unwrap();
    let payload: PushLockPayload = serde_json::from_slice(&body).unwrap();
    assert!(payload.is_released());
    assert!(requests.load(Ordering::Relaxed) >= 3);
}

#[tokio::test]
async fn lock_renew_retries_transient_update() {
    let inner = Arc::new(InMemory::new());
    let requests = Arc::new(AtomicUsize::new(0));
    let metered = Arc::new(RequestCountingStore {
        inner,
        requests: Arc::clone(&requests),
        fail_next_create: AtomicBool::new(false),
        fail_next_get: AtomicBool::new(false),
        fail_next_update: AtomicBool::new(false),
        claim_before_update: AtomicBool::new(false),
        renew_release_races: AtomicUsize::new(0),
    });
    let store: Arc<dyn ObjectStore> = metered.clone();
    let mut lock = PushLock::acquire_internal(
        &store,
        "org/repo",
        GIT_OBJECT_LOCATOR_RESOURCE,
        Duration::from_secs(60),
    )
    .await
    .unwrap();
    metered.fail_next_update();

    lock.renew().await.unwrap();
    lock.release().await.unwrap();

    assert!(requests.load(Ordering::Relaxed) >= 4);
}

#[tokio::test]
async fn lock_renew_reuses_known_version_without_a_read() {
    let inner = Arc::new(InMemory::new());
    let requests = Arc::new(AtomicUsize::new(0));
    let metered = Arc::new(RequestCountingStore {
        inner,
        requests: Arc::clone(&requests),
        fail_next_create: AtomicBool::new(false),
        fail_next_get: AtomicBool::new(false),
        fail_next_update: AtomicBool::new(false),
        claim_before_update: AtomicBool::new(false),
        renew_release_races: AtomicUsize::new(0),
    });
    let store: Arc<dyn ObjectStore> = metered.clone();
    let mut lock = PushLock::acquire_internal(
        &store,
        "org/repo",
        GIT_OBJECT_LOCATOR_RESOURCE,
        Duration::from_secs(60),
    )
    .await
    .unwrap();
    metered.fail_next_get();

    lock.renew().await.unwrap();

    assert!(metered.fail_next_get.swap(false, Ordering::AcqRel));
    lock.release().await.unwrap();
    assert!(requests.load(Ordering::Relaxed) >= 3);
}

#[tokio::test]
async fn renewal_cannot_resurrect_an_explicitly_released_claim() {
    let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let prefix = "org/repo";
    let mut lock =
        PushLock::acquire_ref(&store, prefix, "refs/heads/main", Duration::from_secs(60))
            .await
            .unwrap();
    PushLock::release_ref_if_holder(&store, prefix, "refs/heads/main", lock.holder())
        .await
        .unwrap();
    let path = Path::from(lock.path());
    let before = get_with_version(&store, &path).await.unwrap();
    let cached_result = lock.renew().await;
    let uncached_result =
        PushLock::renew_if_holder(&store, lock.path(), lock.holder(), lock.ttl()).await;
    let after = get_with_version(&store, &path).await.unwrap();
    lock.release().await.unwrap();

    assert!(
        cached_result.is_err() && uncached_result.is_err(),
        "release revokes the old holder's renewal authority"
    );
    assert_eq!(
        after, before,
        "a rejected renewal must not rewrite the tombstone"
    );
}

#[tokio::test]
async fn lock_renewal_retry_budget_cancels_slow_operation() {
    let deadline = Instant::now() + Duration::from_millis(20);
    let result: Result<()> = retry_coordination_operation_until(
        "org/repo/locks/internal/git-object-locator/lock",
        "holder",
        deadline,
        || async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            Err(CoordinationError::Configuration {
                key: "test".to_owned(),
                origin: "operation should have timed out".to_owned(),
            })
        },
    )
    .await;

    assert!(matches!(
        result,
        Err(CoordinationError::RetryDeadline { .. })
    ));
}

#[tokio::test]
async fn lock_renewal_deadline_preserves_last_transient_error() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);
    let deadline = Instant::now() + Duration::from_millis(20);
    let result: Result<()> = retry_coordination_operation_until(
        "org/repo/locks/internal/git-object-locator/lock",
        "holder",
        deadline,
        move || {
            let calls = Arc::clone(&calls_ref);
            async move {
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err(CoordinationError::ObjectStore {
                        path: "org/repo/lock".to_owned(),
                        source: object_store::Error::Generic {
                            store: "test",
                            source: "connection reset".into(),
                        },
                    })
                } else {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    Err(CoordinationError::Configuration {
                        key: "test".to_owned(),
                        origin: "operation should have timed out".to_owned(),
                    })
                }
            }
        },
    )
    .await;

    let Err(CoordinationError::RetryDeadline { source, .. }) = result else {
        panic!("expected retry deadline with the last transient source");
    };
    assert!(matches!(
        *source,
        CoordinationError::ObjectStore {
            source: object_store::Error::Generic { .. },
            ..
        }
    ));
}

#[tokio::test]
async fn stale_owner_release_does_not_clear_reacquired_lock() {
    let store = memory_store();
    let first = PushLock::acquire_ref_default(&store, "org/repo", "refs/heads/main")
        .await
        .unwrap();
    let stale_holder = first.holder().to_owned();
    let path = first.path().to_owned();
    release_if_holder(&store, &path, &stale_holder)
        .await
        .unwrap();

    let second = PushLock::acquire_ref_default(&store, "org/repo", "refs/heads/main")
        .await
        .unwrap();
    first.release().await.unwrap();

    let (body, _) = get_with_version(&store, &Path::from(path)).await.unwrap();
    let payload: PushLockPayload = serde_json::from_slice(&body).unwrap();
    assert_eq!(payload.holder, second.holder());
    assert!(!payload.is_released());
    second.release().await.unwrap();
}

#[tokio::test]
async fn checked_release_retries_same_holder_renewal_race() {
    let backend = RequestCountingStore::with_release_races(1);
    let store: Arc<dyn ObjectStore> = backend.clone();
    let mut lock = PushLock::acquire_ref_default(&store, "org/repo", "refs/heads/main")
        .await
        .unwrap();
    let path = Path::from(lock.path());
    // A cancelled renewal can leave the owner without its newest CAS token.
    lock.etag = None;
    lock.release().await.unwrap();
    let body = backend
        .inner
        .get(&path)
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert!(
        serde_json::from_slice::<PushLockPayload>(&body)
            .unwrap()
            .is_released()
    );
}

#[tokio::test]
async fn checked_release_reports_exhausted_same_holder_races() {
    let backend =
        RequestCountingStore::with_release_races(COORDINATION_RETRY_MAX_ATTEMPTS as usize + 1);
    let store: Arc<dyn ObjectStore> = backend.clone();
    let mut lock = PushLock::acquire_ref_default(&store, "org/repo", "refs/heads/main")
        .await
        .unwrap();
    lock.etag = None;
    assert!(
        lock.release().await.is_err(),
        "unfinished release must not report success"
    );
    assert!(backend.renew_release_races.load(Ordering::Acquire) > 0);
}

#[tokio::test]
async fn checked_release_racing_takeover_preserves_successor() {
    let backend = RequestCountingStore::with_release_races(0);
    let store: Arc<dyn ObjectStore> = backend.clone();
    let mut lock = PushLock::acquire_ref_default(&store, "org/repo", "refs/heads/main")
        .await
        .unwrap();
    let path = Path::from(lock.path());
    lock.etag = None;
    backend.claim_before_update.store(true, Ordering::Release);
    lock.release().await.unwrap();
    let body = backend
        .inner
        .get(&path)
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let payload: PushLockPayload = serde_json::from_slice(&body).unwrap();
    assert_eq!(payload.holder, "successor");
    assert!(!payload.is_released());
}

#[tokio::test]
async fn checked_ref_release_requires_current_holder() {
    let store = memory_store();
    let lock = PushLock::acquire_ref_default(&store, "org/repo", "refs/heads/main")
        .await
        .unwrap();

    assert!(
        !PushLock::release_ref_if_holder(
            &store,
            "org/repo",
            "refs/heads/main",
            "different-holder",
        )
        .await
        .unwrap()
    );
    assert!(
        PushLock::release_ref_if_holder(&store, "org/repo", "refs/heads/main", lock.holder(),)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn ref_claim_probe_tracks_acquire_and_release_without_creating_a_lock() {
    let store = memory_store();

    assert!(
        !PushLock::ref_lease_is_claimed(&store, "org/repo", "refs/heads/main")
            .await
            .unwrap()
    );
    let lock = PushLock::acquire_ref_default(&store, "org/repo", "refs/heads/main")
        .await
        .unwrap();
    assert!(
        PushLock::ref_lease_is_claimed(&store, "org/repo", "refs/heads/main")
            .await
            .unwrap()
    );

    lock.release().await.unwrap();
    assert!(
        !PushLock::ref_lease_is_claimed(&store, "org/repo", "refs/heads/main")
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn internal_active_probe_tracks_generation_owner_lease() {
    let store = memory_store();

    assert!(
        !PushLock::internal_lease_is_active(&store, "org/repo", GIT_GENERATION_OWNER_RESOURCE,)
            .await
            .unwrap()
    );
    let lock =
        PushLock::acquire_internal_default(&store, "org/repo", GIT_GENERATION_OWNER_RESOURCE)
            .await
            .unwrap();
    assert!(
        PushLock::internal_lease_is_active(&store, "org/repo", GIT_GENERATION_OWNER_RESOURCE,)
            .await
            .unwrap()
    );

    lock.release().await.unwrap();
    assert!(
        !PushLock::internal_lease_is_active(&store, "org/repo", GIT_GENERATION_OWNER_RESOURCE,)
            .await
            .unwrap()
    );

    let path = internal_lock_path("org/repo", GIT_GENERATION_OWNER_RESOURCE).unwrap();
    let expired = serialize_payload(
        &path,
        &PushLockPayload::new("expired-owner", unix_now().saturating_sub(1), 60),
    )
    .unwrap();
    store.put(&Path::from(path), expired.into()).await.unwrap();
    assert!(
        !PushLock::internal_lease_is_active(&store, "org/repo", GIT_GENERATION_OWNER_RESOURCE,)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn try_internal_contention_skips_backend_clock_for_live_holder() {
    let inner = Arc::new(InMemory::new());
    let setup_store: Arc<dyn ObjectStore> = inner.clone();
    let blocker = PushLock::acquire_internal(
        &setup_store,
        "org/repo",
        GIT_MANIFEST_RESOURCE,
        Duration::from_secs(60),
    )
    .await
    .unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let metered_store: Arc<dyn ObjectStore> = Arc::new(RequestCountingStore {
        inner,
        requests: Arc::clone(&requests),
        fail_next_create: AtomicBool::new(false),
        fail_next_get: AtomicBool::new(false),
        fail_next_update: AtomicBool::new(false),
        claim_before_update: AtomicBool::new(false),
        renew_release_races: AtomicUsize::new(0),
    });
    let mut context = PushLockAcquireContext::new(metered_store);

    let blocked = context
        .try_acquire_internal("org/repo", GIT_MANIFEST_RESOURCE, Duration::from_secs(60))
        .await;
    assert!(matches!(
        blocked,
        Err(CoordinationError::PushLockHeld { .. })
    ));
    assert_eq!(requests.load(Ordering::Relaxed), 2);

    let clock_path = Path::from(format!("{}/clock", blocker.path()));
    assert!(matches!(
        setup_store.head(&clock_path).await,
        Err(object_store::Error::NotFound { .. })
    ));
    blocker.release().await.unwrap();
}

#[tokio::test]
async fn try_internal_reuses_the_release_version_without_a_read() {
    let inner = Arc::new(InMemory::new());
    let setup_store: Arc<dyn ObjectStore> = inner.clone();
    PushLock::acquire_internal(
        &setup_store,
        "org/repo",
        GIT_MANIFEST_RESOURCE,
        Duration::from_secs(60),
    )
    .await
    .unwrap()
    .release()
    .await
    .unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let metered_store: Arc<dyn ObjectStore> = Arc::new(RequestCountingStore {
        inner,
        requests: Arc::clone(&requests),
        fail_next_create: AtomicBool::new(false),
        fail_next_get: AtomicBool::new(false),
        fail_next_update: AtomicBool::new(false),
        claim_before_update: AtomicBool::new(false),
        renew_release_races: AtomicUsize::new(0),
    });
    let mut context = PushLockAcquireContext::new(metered_store);

    for expected_requests in [3, 1] {
        requests.store(0, Ordering::Relaxed);
        let lease = context
            .try_acquire_internal("org/repo", GIT_MANIFEST_RESOURCE, Duration::from_secs(60))
            .await
            .unwrap();
        let acquisition_requests = requests.load(Ordering::Relaxed);
        lease.release().await.unwrap();
        assert_eq!(acquisition_requests, expected_requests);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn warm_ref_claim_uses_one_cas_and_cannot_replace_a_successor() {
    let backend = RequestCountingStore::with_release_races(0);
    let store: Arc<dyn ObjectStore> = backend.clone();
    let acquire = || PushLock::acquire_ref_default(&store, "repo", "refs/heads/main");
    acquire().await.unwrap().release().await.unwrap();
    backend.requests.store(0, Ordering::Relaxed);
    let lock = acquire().await.unwrap();
    assert_eq!(backend.requests.load(Ordering::Relaxed), 1);
    lock.release().await.unwrap();

    backend.claim_before_update.store(true, Ordering::Release);
    assert!(
        matches!(acquire().await, Err(CoordinationError::PushLockHeld { holder, .. }) if holder == "successor")
    );
}

#[tokio::test]
async fn try_internal_reclaim_preserves_a_successor_that_wins_the_cas() {
    let inner = Arc::new(InMemory::new());
    let path = internal_lock_path("org/repo", GIT_MANIFEST_RESOURCE).unwrap();
    inner
        .put(
            &Path::from(path.as_str()),
            serialize_payload(&path, &PushLockPayload::released("previous"))
                .unwrap()
                .into(),
        )
        .await
        .unwrap();
    let metered = Arc::new(RequestCountingStore {
        inner: inner.clone(),
        requests: Arc::new(AtomicUsize::new(0)),
        fail_next_create: AtomicBool::new(false),
        fail_next_get: AtomicBool::new(false),
        fail_next_update: AtomicBool::new(false),
        claim_before_update: AtomicBool::new(true),
        renew_release_races: AtomicUsize::new(0),
    });
    let mut context = PushLockAcquireContext::new(metered);
    let result = context
        .try_acquire_internal("org/repo", GIT_MANIFEST_RESOURCE, Duration::from_secs(60))
        .await;
    assert!(matches!(
        result,
        Err(CoordinationError::PushLockHeld { holder, .. }) if holder == "successor"
    ));
    let body = inner
        .get(&Path::from(path.as_str()))
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let payload = deserialize_payload(&path, &body).unwrap();
    assert_eq!(payload.holder, "successor");
    assert!(!payload.is_released());
}

#[tokio::test]
async fn try_internal_diagnostic_expiry_cannot_reclaim_a_backend_live_lease() {
    let store = memory_store();
    let path = internal_lock_path("org/repo", GIT_MANIFEST_RESOURCE).unwrap();
    let body = serialize_payload(&path, &PushLockPayload::new("live-holder", 1, 60)).unwrap();
    create_strict(&store, &Path::from(path), body)
        .await
        .unwrap();
    let mut context = PushLockAcquireContext::new(store);

    assert!(matches!(
        context
            .try_acquire_internal("org/repo", GIT_MANIFEST_RESOURCE, Duration::from_secs(60))
            .await,
        Err(CoordinationError::PushLockHeld { holder, .. }) if holder == "live-holder"
    ));
}

#[tokio::test]
async fn try_internal_contention_retries_transient_probe() {
    let inner = Arc::new(InMemory::new());
    let setup_store: Arc<dyn ObjectStore> = inner.clone();
    let blocker = PushLock::acquire_internal(
        &setup_store,
        "org/repo",
        GIT_MANIFEST_RESOURCE,
        Duration::from_secs(60),
    )
    .await
    .unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let metered = Arc::new(RequestCountingStore {
        inner,
        requests: Arc::clone(&requests),
        fail_next_create: AtomicBool::new(false),
        fail_next_get: AtomicBool::new(false),
        fail_next_update: AtomicBool::new(false),
        claim_before_update: AtomicBool::new(false),
        renew_release_races: AtomicUsize::new(0),
    });
    let metered_store: Arc<dyn ObjectStore> = metered.clone();
    let mut context = PushLockAcquireContext::new(metered_store);
    metered.fail_next_get();

    let blocked = context
        .try_acquire_internal("org/repo", GIT_MANIFEST_RESOURCE, Duration::from_secs(60))
        .await;

    assert!(matches!(
        blocked,
        Err(CoordinationError::PushLockHeld { .. })
    ));
    assert!(requests.load(Ordering::Relaxed) >= 3);
    blocker.release().await.unwrap();
}

#[tokio::test]
async fn try_internal_contention_retries_transient_create_probe() {
    let inner = Arc::new(InMemory::new());
    let setup_store: Arc<dyn ObjectStore> = inner.clone();
    let blocker = PushLock::acquire_internal(
        &setup_store,
        "org/repo",
        GIT_MANIFEST_RESOURCE,
        Duration::from_secs(60),
    )
    .await
    .unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let metered = Arc::new(RequestCountingStore {
        inner,
        requests: Arc::clone(&requests),
        fail_next_create: AtomicBool::new(false),
        fail_next_get: AtomicBool::new(false),
        fail_next_update: AtomicBool::new(false),
        claim_before_update: AtomicBool::new(false),
        renew_release_races: AtomicUsize::new(0),
    });
    let metered_store: Arc<dyn ObjectStore> = metered.clone();
    let mut context = PushLockAcquireContext::new(metered_store);
    metered.fail_next_create();

    let blocked = context
        .try_acquire_internal("org/repo", GIT_MANIFEST_RESOURCE, Duration::from_secs(60))
        .await;

    assert!(matches!(
        blocked,
        Err(CoordinationError::PushLockHeld { .. })
    ));
    assert!(requests.load(Ordering::Relaxed) >= 2);
    blocker.release().await.unwrap();
}

#[tokio::test]
async fn ref_successor_marker_is_scoped_to_the_observed_predecessor() {
    let store = memory_store();
    PushLock::announce_ref_successor(&store, "org/repo", "refs/heads/main", "holder-a")
        .await
        .unwrap();

    assert!(
        PushLock::ref_successor_was_announced(&store, "org/repo", "refs/heads/main", "holder-a",)
            .await
            .unwrap()
    );
    assert!(
        !PushLock::ref_successor_was_announced(&store, "org/repo", "refs/heads/main", "holder-b",)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn released_tombstone_reacquire_skips_backend_clock_probe() {
    let store = memory_store();
    let first = PushLock::acquire_ref_default(&store, "org/repo", "refs/heads/main")
        .await
        .unwrap();
    let lock_path = first.path().to_owned();
    first.release().await.unwrap();

    let second = PushLock::acquire_ref_default(&store, "org/repo", "refs/heads/main")
        .await
        .unwrap();

    let clock_path = Path::from(format!("{lock_path}/clock"));
    assert!(matches!(
        store.head(&clock_path).await,
        Err(object_store::Error::NotFound { .. })
    ));
    second.release().await.unwrap();
}

#[tokio::test]
async fn backend_age_prevents_fast_client_from_reclaiming_live_lock() {
    let store = memory_store();
    let path = push_lock_path("org/repo", "refs/heads/main").unwrap();
    let body = serde_json::to_vec(&PushLockPayload::new("live-holder", 1, 60)).unwrap();
    create_strict(&store, &Path::from(path.as_str()), Bytes::from(body))
        .await
        .unwrap();

    let contender = PushLock::acquire_ref_default(&store, "org/repo", "refs/heads/main").await;

    assert!(matches!(
        contender,
        Err(CoordinationError::PushLockHeld { holder, .. }) if holder == "live-holder"
    ));
}

#[tokio::test]
async fn repeated_contender_reuses_existing_path_and_backend_clock() {
    let inner = Arc::new(InMemory::new());
    let setup_store: Arc<dyn ObjectStore> = inner.clone();
    let blocker = PushLock::acquire_ref_default(&setup_store, "org/repo", "refs/heads/main")
        .await
        .unwrap();
    let lock_path = Path::from(blocker.path());
    let requests = Arc::new(AtomicUsize::new(0));
    let metered_store: Arc<dyn ObjectStore> = Arc::new(RequestCountingStore {
        inner,
        requests: Arc::clone(&requests),
        fail_next_create: AtomicBool::new(false),
        fail_next_get: AtomicBool::new(false),
        fail_next_update: AtomicBool::new(false),
        claim_before_update: AtomicBool::new(false),
        renew_release_races: AtomicUsize::new(0),
    });
    let mut context = PushLockAcquireContext::new(metered_store);

    for _ in 0..2 {
        assert!(matches!(
            context
                .acquire_ref("org/repo", "refs/heads/main", Duration::from_secs(60),)
                .await,
            Err(CoordinationError::PushLockHeld { .. })
        ));
    }

    assert_eq!(requests.load(Ordering::Relaxed), 5);
    blocker.release().await.unwrap();
    setup_store.delete(&lock_path).await.unwrap();
    context
        .acquire_ref("org/repo", "refs/heads/main", Duration::from_secs(60))
        .await
        .expect("known path may disappear between attempts")
        .release()
        .await
        .unwrap();
}

#[tokio::test]
async fn expired_lock_can_be_reacquired_and_repaired() {
    let store = memory_store();
    let path = push_lock_path("org/repo", "refs/heads/main").unwrap();
    let body = serde_json::to_vec(&PushLockPayload::new("dead-holder", 1, 1)).unwrap();
    create_strict(&store, &Path::from(path.as_str()), Bytes::from(body))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;

    let lock = PushLock::acquire_ref_default(&store, "org/repo", "refs/heads/main")
        .await
        .unwrap();
    lock.release().await.unwrap();

    let repaired = PushLock::repair_expired(&store, &path).await.unwrap();
    assert!(!repaired, "released tombstones are not expired live leases");
}

#[tokio::test]
async fn expired_legacy_payload_does_not_hold_ref_forever() {
    let store = memory_store();
    let path = push_lock_path("org/repo", "refs/heads/main").unwrap();
    create_strict(
        &store,
        &Path::from(path.as_str()),
        Bytes::from_static(br#"{"holder":"legacy-holder","expires_at":1}"#),
    )
    .await
    .unwrap();

    let lock = PushLock::acquire_ref_default(&store, "org/repo", "refs/heads/main")
        .await
        .unwrap();

    lock.release().await.unwrap();
}

#[tokio::test]
async fn backend_clock_uses_one_reusable_object() {
    let store = memory_store();
    let anchor = Path::from("org/repo/locks/internal/push-admission/slots");

    backend_unix_time(&store, &anchor).await.unwrap();
    backend_unix_time(&store, &anchor).await.unwrap();

    let objects = store
        .list(Some(&anchor))
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<object_store::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(objects.len(), 1);
    assert_eq!(objects[0].location.as_ref(), format!("{anchor}/clock"));
}

#[tokio::test]
async fn repair_marks_expired_live_lock_released() {
    let store = memory_store();
    let path = push_lock_path("org/repo", "refs/heads/main").unwrap();
    let body = serde_json::to_vec(&PushLockPayload::new("dead-holder", 1, 1)).unwrap();
    create_strict(&store, &Path::from(path.as_str()), Bytes::from(body))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;

    assert!(PushLock::repair_expired(&store, &path).await.unwrap());
    let (body, _) = get_with_version(&store, &Path::from(path.as_str()))
        .await
        .unwrap();
    let payload: PushLockPayload = serde_json::from_slice(&body).unwrap();
    assert!(payload.is_released());
}

#[test]
fn payload_round_trips_json() {
    let payload = PushLockPayload::new("holder-a", 42, 30);

    let bytes = serde_json::to_vec(&payload).unwrap();
    let parsed: PushLockPayload = serde_json::from_slice(&bytes).unwrap();

    assert_eq!(parsed, payload);
}

#[test]
fn released_payload_uses_zero_expiry() {
    let payload = PushLockPayload::released("holder-a");

    assert_eq!(payload.holder, "holder-a");
    assert!(payload.is_released());
    assert!(!payload.is_expired_at(100));
}

#[test]
fn expiry_ignores_released_tombstones() {
    let payload = PushLockPayload::new("holder-a", 99, 30);

    assert!(!payload.is_expired_at(98));
    assert!(payload.is_expired_at(99));
    assert!(payload.is_expired_at(100));
}

#[test]
fn push_lock_key_layout_is_stable() {
    assert_eq!(
        push_lock_path("org/repo", "refs/heads/main").unwrap(),
        "org/repo/locks/refs/heads/main/lock"
    );
    assert_eq!(
        internal_lock_path("org/repo", GIT_OBJECT_LOCATOR_RESOURCE).unwrap(),
        "org/repo/locks/internal/git-object-locator/lock"
    );
    assert_eq!(
        internal_lock_path("org/repo", GIT_MANIFEST_RESOURCE).unwrap(),
        "org/repo/locks/internal/git-manifest/lock"
    );
    assert_eq!(
        internal_lock_path("org/repo", REPOSITORY_MAINTENANCE_RESOURCE).unwrap(),
        "org/repo/locks/internal/repository-maintenance/lock"
    );
    assert_eq!(push_locks_prefix("org/repo").unwrap(), "org/repo/locks");
}

#[test]
fn scoped_repo_prefix_preserves_relative_lock_layout() {
    let prefix = "org/repo/acl-views/v1/scope/7-deadbeef";

    assert_eq!(
        push_lock_path(prefix, "refs/tags/releases/v1").unwrap(),
        "org/repo/acl-views/v1/scope/7-deadbeef/locks/refs/tags/releases/v1/lock"
    );
    assert_eq!(
        internal_lock_path(prefix, REPOSITORY_MAINTENANCE_RESOURCE).unwrap(),
        "org/repo/acl-views/v1/scope/7-deadbeef/locks/internal/repository-maintenance/lock"
    );
}

#[test]
fn lock_target_validation_rejects_ambiguous_paths() {
    for ref_name in ["heads/main", "refs/refs/heads/main", "refs/heads/../main"] {
        assert!(push_lock_path("org/repo", ref_name).is_err(), "{ref_name}");
    }
    for resource in ["", "Git-Locator", "git_locator", "git--locator"] {
        assert!(
            internal_lock_path("org/repo", resource).is_err(),
            "{resource}"
        );
    }
    assert!(push_lock_path("org//repo", "refs/heads/main").is_err());
    assert!(push_locks_prefix("org//repo").is_err());
}

#[tokio::test]
async fn ref_lock_writes_renews_and_releases_only_canonical_key() {
    let store = memory_store();
    let mut lock = PushLock::acquire_ref_default(&store, "org/repo", "refs/heads/main")
        .await
        .unwrap();
    let path = lock.path().to_owned();
    assert_eq!(path, "org/repo/locks/refs/heads/main/lock");
    let holder = lock.holder().to_owned();

    lock.renew().await.unwrap();
    let (body, _) = get_with_version(&store, &Path::from(path.as_str()))
        .await
        .unwrap();
    let payload: PushLockPayload = serde_json::from_slice(&body).unwrap();
    assert_eq!(payload.holder, holder);
    assert!(!payload.is_released());

    lock.release().await.unwrap();
    let (body, _) = get_with_version(&store, &Path::from(path.as_str()))
        .await
        .unwrap();
    let payload: PushLockPayload = serde_json::from_slice(&body).unwrap();
    assert!(payload.is_released());

    let retired = Path::from("org/repo/locks/refs/refs/heads/main/lock");
    assert!(matches!(
        store.get(&retired).await,
        Err(object_store::Error::NotFound { .. })
    ));
}
