use super::*;
use crate::identity::StorageProviderKind;
use futures_util::TryStreamExt as _;
use futures_util::stream::BoxStream;
use object_store::memory::InMemory;
use object_store::multipart::{MultipartStore, PartId};
use object_store::{
    Attribute, CopyOptions, GetOptions, GetResult, ListResult, MultipartId, PutMultipartOptions,
    PutOptions, PutPayload, PutResult,
};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

#[derive(Default)]
struct TestJournal {
    row: std::sync::Mutex<Option<TestJournalRow>>,
    claims: AtomicU64,
    renewals: AtomicU64,
}

struct TestJournalRow {
    target: crate::multipart::MultipartTarget,
    claim: crate::multipart::JournalClaim,
    expires_at: i64,
}

impl TestJournal {
    fn owned_mut<'a>(
        row: &'a mut Option<TestJournalRow>,
        lease: &crate::multipart::JournalLease,
        now: i64,
    ) -> Option<&'a mut TestJournalRow> {
        row.as_mut()
            .filter(|row| row.claim.lease == *lease && row.expires_at > now)
    }

    fn deadline(now: i64, duration: Duration) -> i64 {
        now.saturating_add(i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
    }
}

#[async_trait::async_trait]
impl crate::multipart::MultipartJournal for TestJournal {
    async fn claim(
        &self,
        target: &crate::multipart::MultipartTarget,
        payload_hash: &[u8],
        expected_hash: &[u8; 32],
        size: u64,
        part_size: usize,
        owner_token: &str,
        now: i64,
        lease_duration: Duration,
    ) -> crate::multipart::JournalResult<crate::multipart::JournalClaimOutcome> {
        self.claims.fetch_add(1, Ordering::Relaxed);
        let mut row = self.row.lock().unwrap();
        if let Some(existing) = row.as_mut() {
            assert_eq!(&existing.target, target);
            if existing.expires_at > now && existing.claim.lease.owner_token != owner_token {
                return Ok(crate::multipart::JournalClaimOutcome::Busy);
            }
            existing.claim.lease.owner_token = owner_token.to_owned();
            existing.expires_at = Self::deadline(now, lease_duration);
            return Ok(crate::multipart::JournalClaimOutcome::Acquired(
                existing.claim.clone(),
            ));
        }
        let claim = crate::multipart::JournalClaim {
            lease: crate::multipart::JournalLease {
                entry_id: "entry".to_owned(),
                owner_token: owner_token.to_owned(),
            },
            upload_id: None,
            payload_hash: payload_hash.to_vec(),
            expected_hash: *expected_hash,
            size,
            part_size,
            parts: Vec::new(),
        };
        *row = Some(TestJournalRow {
            target: target.clone(),
            claim: claim.clone(),
            expires_at: Self::deadline(now, lease_duration),
        });
        Ok(crate::multipart::JournalClaimOutcome::Acquired(claim))
    }

    async fn bind_upload(
        &self,
        lease: &crate::multipart::JournalLease,
        upload_id: &str,
        now: i64,
        lease_duration: Duration,
    ) -> crate::multipart::JournalResult<bool> {
        let mut row = self.row.lock().unwrap();
        let Some(row) = Self::owned_mut(&mut row, lease, now) else {
            return Ok(false);
        };
        row.claim.upload_id = Some(upload_id.to_owned());
        row.expires_at = Self::deadline(now, lease_duration);
        Ok(true)
    }

    async fn renew(
        &self,
        lease: &crate::multipart::JournalLease,
        now: i64,
        lease_duration: Duration,
    ) -> crate::multipart::JournalResult<bool> {
        self.renewals.fetch_add(1, Ordering::Relaxed);
        let mut row = self.row.lock().unwrap();
        let Some(row) = Self::owned_mut(&mut row, lease, now) else {
            return Ok(false);
        };
        row.expires_at = Self::deadline(now, lease_duration);
        Ok(true)
    }

    async fn record_part(
        &self,
        lease: &crate::multipart::JournalLease,
        part: &crate::multipart::JournalPart,
        now: i64,
        lease_duration: Duration,
    ) -> crate::multipart::JournalResult<bool> {
        let mut row = self.row.lock().unwrap();
        let Some(row) = Self::owned_mut(&mut row, lease, now) else {
            return Ok(false);
        };
        row.claim
            .parts
            .retain(|saved| saved.part_idx != part.part_idx);
        row.claim.parts.push(part.clone());
        row.expires_at = Self::deadline(now, lease_duration);
        Ok(true)
    }

    async fn reset_owned(
        &self,
        lease: &crate::multipart::JournalLease,
        payload_hash: &[u8],
        expected_hash: &[u8; 32],
        size: u64,
        part_size: usize,
        now: i64,
        lease_duration: Duration,
    ) -> crate::multipart::JournalResult<bool> {
        let mut row = self.row.lock().unwrap();
        let Some(row) = Self::owned_mut(&mut row, lease, now) else {
            return Ok(false);
        };
        row.claim.upload_id = None;
        row.claim.payload_hash = payload_hash.to_vec();
        row.claim.expected_hash = *expected_hash;
        row.claim.size = size;
        row.claim.part_size = part_size;
        row.claim.parts.clear();
        row.expires_at = Self::deadline(now, lease_duration);
        Ok(true)
    }

    async fn complete_owned(
        &self,
        lease: &crate::multipart::JournalLease,
        now: i64,
    ) -> crate::multipart::JournalResult<bool> {
        let mut row = self.row.lock().unwrap();
        if Self::owned_mut(&mut row, lease, now).is_none() {
            return Ok(false);
        }
        *row = None;
        Ok(true)
    }

    async fn abandon_owned(
        &self,
        lease: &crate::multipart::JournalLease,
        now: i64,
    ) -> crate::multipart::JournalResult<bool> {
        let mut row = self.row.lock().unwrap();
        if Self::owned_mut(&mut row, lease, now).is_none() {
            return Ok(false);
        }
        *row = None;
        Ok(true)
    }

    async fn release_owned(
        &self,
        lease: &crate::multipart::JournalLease,
        now: i64,
    ) -> crate::multipart::JournalResult<bool> {
        let mut row = self.row.lock().unwrap();
        let Some(row) = row.as_mut().filter(|row| row.claim.lease == *lease) else {
            return Ok(false);
        };
        row.expires_at = now;
        Ok(true)
    }
}

#[derive(Clone, Copy)]
enum CompleteBehavior {
    Normal,
    ErrorAfterCommit,
    CorruptAfterCommit,
}

struct TestMultipartStore {
    inner: Arc<InMemory>,
    behavior: CompleteBehavior,
    gate_first_part: bool,
    part_started: Arc<tokio::sync::Semaphore>,
    part_release: Arc<tokio::sync::Semaphore>,
    creates: AtomicU64,
    parts: AtomicU64,
    completes: AtomicU64,
    aborts: AtomicU64,
    abort_failures: AtomicU64,
    missing_upload_ids: std::sync::Mutex<HashSet<String>>,
}

#[derive(Debug)]
enum ReadFault {
    Transient(AtomicU64),
    Body(Vec<Bytes>),
    BodyError,
    Range(Range<u64>),
    DistinctIdentities,
    CorruptReads { bad_reads: u64, attempts: AtomicU64 },
}

#[derive(Debug)]
struct ReadFaultStore {
    inner: Arc<InMemory>,
    fault: ReadFault,
}

impl fmt::Display for ReadFaultStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("read-fault-store")
    }
}

#[async_trait::async_trait]
impl ObjectStore for ReadFaultStore {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        options: PutOptions,
    ) -> object_store::Result<PutResult> {
        let mut result = self.inner.put_opts(location, payload, options).await?;
        if matches!(self.fault, ReadFault::DistinctIdentities) {
            result.e_tag = Some("put-etag".to_owned());
            result.version = Some("put-version".to_owned());
        }
        Ok(result)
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
        if !options.head
            && let ReadFault::Transient(remaining_failures) = &self.fault
            && remaining_failures
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |remaining| {
                    remaining.checked_sub(1)
                })
                .is_ok()
        {
            return Err(object_store::Error::Generic {
                store: "test",
                source: "transient body read".into(),
            });
        }
        let head = options.head;
        let mut response = self.inner.get_opts(location, options).await?;
        if !head {
            match &self.fault {
                ReadFault::Body(chunks) => {
                    response.payload = object_store::GetResultPayload::Stream(
                        futures_util::stream::iter(chunks.clone().into_iter().map(Ok)).boxed(),
                    );
                }
                ReadFault::BodyError => {
                    response.payload = object_store::GetResultPayload::Stream(
                        futures_util::stream::iter([
                            Ok(Bytes::from_static(b"012")),
                            Err(object_store::Error::Generic {
                                store: "test",
                                source: Box::new(std::io::Error::new(
                                    std::io::ErrorKind::ConnectionReset,
                                    "body interrupted",
                                )),
                            }),
                        ])
                        .boxed(),
                    );
                }
                ReadFault::Range(range) => response.range = range.clone(),
                ReadFault::Transient(_) => {}
                ReadFault::DistinctIdentities => {
                    response.meta.e_tag = Some("get-etag".to_owned());
                    response.meta.version = Some("get-version".to_owned());
                }
                ReadFault::CorruptReads {
                    bad_reads,
                    attempts,
                } => {
                    let attempt = attempts.fetch_add(1, Ordering::Relaxed) + 1;
                    response.meta.e_tag = Some(format!("get-{attempt}-etag"));
                    response.meta.version = Some(format!("get-{attempt}-version"));
                    if attempt <= *bad_reads {
                        response.payload = object_store::GetResultPayload::Stream(
                            futures_util::stream::iter([Ok(Bytes::from_static(b"changed!!"))])
                                .boxed(),
                        );
                    }
                }
            }
        }
        Ok(response)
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

impl TestMultipartStore {
    fn new(inner: Arc<InMemory>, behavior: CompleteBehavior, gate_first_part: bool) -> Self {
        Self {
            inner,
            behavior,
            gate_first_part,
            part_started: Arc::new(tokio::sync::Semaphore::new(0)),
            part_release: Arc::new(tokio::sync::Semaphore::new(0)),
            creates: AtomicU64::new(0),
            parts: AtomicU64::new(0),
            completes: AtomicU64::new(0),
            aborts: AtomicU64::new(0),
            abort_failures: AtomicU64::new(0),
            missing_upload_ids: std::sync::Mutex::new(HashSet::new()),
        }
    }
}

#[async_trait::async_trait]
impl MultipartStore for TestMultipartStore {
    async fn create_multipart(&self, path: &Path) -> object_store::Result<MultipartId> {
        self.creates.fetch_add(1, Ordering::Relaxed);
        self.inner.create_multipart(path).await
    }

    async fn put_part(
        &self,
        path: &Path,
        id: &MultipartId,
        part_idx: usize,
        data: PutPayload,
    ) -> object_store::Result<PartId> {
        if self
            .missing_upload_ids
            .lock()
            .unwrap()
            .contains(id.as_str())
        {
            return Err(object_store::Error::NotFound {
                path: path.to_string(),
                source: "provider multipart session is absent".into(),
            });
        }
        let call = self.parts.fetch_add(1, Ordering::Relaxed);
        if self.gate_first_part && call == 0 {
            self.part_started.add_permits(1);
            let permit =
                self.part_release
                    .acquire()
                    .await
                    .map_err(|_| object_store::Error::Generic {
                        store: "test",
                        source: "multipart test gate closed".into(),
                    })?;
            permit.forget();
        }
        self.inner.put_part(path, id, part_idx, data).await
    }

    async fn complete_multipart(
        &self,
        path: &Path,
        id: &MultipartId,
        parts: Vec<PartId>,
    ) -> object_store::Result<PutResult> {
        self.completes.fetch_add(1, Ordering::Relaxed);
        let result = self.inner.complete_multipart(path, id, parts).await?;
        match self.behavior {
            CompleteBehavior::Normal => Ok(result),
            CompleteBehavior::ErrorAfterCommit => Err(object_store::Error::Generic {
                store: "test",
                source: "response lost after commit".into(),
            }),
            CompleteBehavior::CorruptAfterCommit => {
                self.inner
                    .put(path, Bytes::from_static(b"corrupt").into())
                    .await?;
                Ok(result)
            }
        }
    }

    async fn abort_multipart(&self, path: &Path, id: &MultipartId) -> object_store::Result<()> {
        self.aborts.fetch_add(1, Ordering::Relaxed);
        if self
            .abort_failures
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |remaining| {
                remaining.checked_sub(1)
            })
            .is_ok()
        {
            return Err(object_store::Error::Generic {
                store: "test",
                source: "transient abort failure".into(),
            });
        }
        self.inner.abort_multipart(path, id).await
    }
}

fn resumable_store(multipart: Arc<TestMultipartStore>) -> Store {
    let inner: Arc<dyn ObjectStore> = multipart.inner.clone();
    let multipart_handle: Arc<dyn MultipartStore> = multipart;
    let identity = BucketIdentity::new(StorageProviderKind::S3, "s3.example.test", "bucket");
    memory_store_with_inner(inner)
        .with_bucket_identity(identity.clone())
        .with_multipart(multipart_handle, identity)
}

fn memory_store_with_inner(inner: Arc<dyn ObjectStore>) -> Store {
    Store::with_retry(
        inner,
        RetryPolicy {
            max_attempts: 2,
            base: Duration::from_millis(1),
            cap: Duration::from_millis(5),
        },
    )
}

fn memory_store() -> Store {
    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    // Keep the test retry budget small so failure cases return quickly.
    let policy = RetryPolicy {
        max_attempts: 2,
        base: std::time::Duration::from_millis(1),
        cap: std::time::Duration::from_millis(5),
    };
    Store::with_retry(inner, policy)
}

#[tokio::test]
async fn heartbeat_refuses_to_poll_provider_after_ownership_is_lost() {
    let journal = TestJournal::default();
    let lease = crate::multipart::JournalLease {
        entry_id: "retired-entry".into(),
        owner_token: "former-owner".into(),
    };
    let provider_calls = AtomicU64::new(0);
    let result = await_with_heartbeat(
        &journal,
        &lease,
        &tokio_util::sync::CancellationToken::new(),
        async { provider_calls.fetch_add(1, Ordering::Relaxed) },
    )
    .await;

    assert!(matches!(result, Err(StorageError::StateConflict { .. })));
    assert_eq!(provider_calls.load(Ordering::Relaxed), 0);
}

#[tokio::test(start_paused = true)]
async fn heartbeat_renews_ownership_through_a_slow_phase() {
    use crate::multipart::MultipartJournal as _;

    let journal = TestJournal::default();
    let target = crate::multipart::MultipartTarget {
        provider: "s3".into(),
        host: "endpoint".into(),
        container: "bucket".into(),
        key: "key".into(),
    };
    let crate::multipart::JournalClaimOutcome::Acquired(claim) = journal
        .claim(
            &target,
            &[0; 32],
            &[0; 32],
            0,
            8,
            "owner",
            unix_now(),
            MULTIPART_LEASE_DURATION,
        )
        .await
        .unwrap()
    else {
        panic!("fresh journal must be acquirable");
    };
    await_with_heartbeat(
        &journal,
        &claim.lease,
        &tokio_util::sync::CancellationToken::new(),
        tokio::time::sleep(MULTIPART_HEARTBEAT_INTERVAL * 2 + Duration::from_secs(1)),
    )
    .await
    .unwrap();

    assert_eq!(journal.renewals.load(Ordering::Relaxed), 3);
}

#[tokio::test]
async fn create_only_copy_reports_existing_destination_after_one_attempt() {
    let inner = Arc::new(crate::test_support::CountingObjectStore::new(Arc::new(
        InMemory::new(),
    )));
    let store = Store::new(inner.clone());
    let from = Path::from("staging");
    let to = Path::from("canonical");
    store.put(&from, Bytes::from_static(b"new")).await.unwrap();
    store.put(&to, Bytes::from_static(b"old")).await.unwrap();
    assert!(matches!(
        store.copy_if_not_exists(&from, &to).await,
        Err(StorageError::StateConflict { .. })
    ));
    assert_eq!(inner.copy_requests(), 1);
}

#[tokio::test]
async fn put_then_get_roundtrips_bytes() {
    let store = memory_store();
    let path = Path::from("blobs/hello");
    let body = Bytes::from_static(b"hello world");

    store.put(&path, body.clone()).await.unwrap();
    let (got, _etag) = store.get_with_etag(&path).await.unwrap();
    assert_eq!(got, body);
}

#[tokio::test]
async fn bounded_get_rejects_objects_before_consuming_oversized_body() {
    let store = memory_store();
    let path = Path::from("blobs/oversized");
    store
        .put(&path, Bytes::from_static(b"0123456789"))
        .await
        .unwrap();

    let error = store
        .get_with_etag_bounded(&path, 9)
        .await
        .expect_err("bounded read must reject an oversized object");
    assert!(matches!(error, StorageError::CorruptObject { .. }));
}

#[tokio::test]
async fn bounded_get_roundtrips_objects_at_the_limit() {
    let store = memory_store();
    let path = Path::from("blobs/bounded");
    let body = Bytes::from_static(b"0123456789");
    store.put(&path, body.clone()).await.unwrap();

    let (got, _etag) = store
        .get_with_etag_bounded(&path, body.len() as u64)
        .await
        .unwrap();
    assert_eq!(got, body);
}

#[tokio::test]
async fn bounded_version_read_requires_the_provider_to_prove_the_version() {
    let store = memory_store();
    let path = Path::from("blobs/versioned");
    store.put(&path, Bytes::from_static(b"data")).await.unwrap();
    let error = store
        .get_version_bounded(&path, "requested", 64)
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::CorruptObject { .. }));
}

#[tokio::test]
async fn bounded_download_rejects_oversized_objects_before_creating_file() {
    let store = memory_store();
    let path = Path::from("blobs/oversized-download");
    store
        .put(&path, Bytes::from_static(b"0123456789"))
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("download");

    let error = store
        .download_to_path_bounded(&path, &dest, 9)
        .await
        .expect_err("bounded download must reject an oversized object");

    assert!(matches!(error, StorageError::CorruptObject { .. }));
    assert!(!dest.exists());
}

#[tokio::test]
async fn bounded_download_roundtrips_objects_at_the_limit() {
    let store = memory_store();
    let path = Path::from("blobs/bounded-download");
    let body = Bytes::from_static(b"0123456789");
    store.put(&path, body.clone()).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("download");

    let size = store
        .download_to_path_bounded(&path, &dest, body.len() as u64)
        .await
        .unwrap();

    assert_eq!(size, body.len() as u64);
    assert_eq!(std::fs::read(dest).unwrap(), body);
}

#[test]
fn read_prefix_target_proof_excludes_overlapping_routes_and_staging() {
    let store = Store::new(Arc::new(InMemory::new())).with_target_identity([1; 32]);
    let prefix = Path::from("repo/v2/refs");
    assert_eq!(store.read_prefix_target_identity(&prefix), Some(&[1; 32]));
    for (route, expected) in [
        ("repo", None),
        ("repo/v2/refs", None),
        ("repo/v2/refs/one", None),
        ("repo/v2/refs-other", Some(&[1; 32])),
        ("repo/v2/payloads", Some(&[1; 32])),
    ] {
        let routed = store
            .clone()
            .with_read_routes(vec![(route.to_owned(), Arc::new(InMemory::new()))]);
        let staged = store.clone().with_staging_writes(route.to_owned());
        assert_eq!(routed.read_prefix_target_identity(&Path::from("")), None);
        assert_eq!(
            (
                routed.read_prefix_target_identity(&prefix),
                staged.read_prefix_target_identity(&prefix)
            ),
            (expected, expected),
            "{route}"
        );
    }
}

#[tokio::test]
async fn read_routes_get_and_head_matching_prefix() {
    let default_inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let routed_inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(default_inner)
        .with_read_routes(vec![("repo/metadata".to_owned(), routed_inner.clone())]);
    let path = Path::from("repo/metadata/pack/indexes/hash.json");
    let body = Bytes::from_static(b"index");

    routed_inner.put(&path, body.clone().into()).await.unwrap();

    let (got, _etag) = store.get_with_etag(&path).await.unwrap();
    let meta = store.head(&path).await.unwrap();
    assert_eq!(got, body);
    assert_eq!(meta.location, path);
}

#[tokio::test]
async fn put_is_idempotent_for_identical_content() {
    let store = memory_store();
    let path = Path::from("blobs/same");
    let body = Bytes::from_static(b"same content");

    store.put(&path, body.clone()).await.unwrap();
    // Second call must succeed: the object is already there with
    // matching content, which is the idempotent-retry case.
    store.put(&path, body).await.unwrap();
}

#[tokio::test]
async fn put_if_absent_reports_created_then_reused() {
    let store = memory_store();
    let path = Path::from("blobs/create-outcome");
    let body = Bytes::from_static(b"same content");

    assert!(store.put_if_absent(&path, body.clone()).await.unwrap());
    assert!(!store.put_if_absent(&path, body).await.unwrap());
}

#[tokio::test]
async fn logical_immutable_create_returns_different_existing_encoding() {
    let store = memory_store();
    let path = Path::from("blobs/logical-content-address");
    let existing = Bytes::from_static(b"existing valid encoding");
    store.put(&path, existing.clone()).await.unwrap();

    let outcome = store
        .create_or_read_immutable(&path, Bytes::from_static(b"alternate valid encoding"), 1024)
        .await
        .unwrap();

    let observed = store.head(&path).await.unwrap();
    assert_eq!(
        outcome,
        ImmutableCreateOutcome::Existing {
            bytes: existing,
            identity: ETag {
                e_tag: observed.e_tag,
                version: observed.version
            },
        }
    );
}

#[tokio::test]
async fn logical_immutable_identity_belongs_to_the_verified_operation() {
    for (existing, verification) in [
        (false, ImmutableWriteVerification::Sha256Checksum),
        (false, ImmutableWriteVerification::ReadbackRequired),
        (true, ImmutableWriteVerification::ReadbackRequired),
    ] {
        let inner = Arc::new(InMemory::new());
        let path = Path::from("blobs/operation-identity");
        let bytes = Bytes::from_static(b"candidate");
        if existing {
            inner.put(&path, bytes.clone().into()).await.unwrap();
        }
        let store = memory_store_with_inner(Arc::new(ReadFaultStore {
            inner,
            fault: ReadFault::DistinctIdentities,
        }))
        .with_immutable_write_verification(verification);
        let outcome = store
            .create_or_read_immutable(&path, bytes.clone(), 1024)
            .await
            .unwrap();
        let observed = if existing || verification == ImmutableWriteVerification::ReadbackRequired {
            "get"
        } else {
            "put"
        };
        let identity = ETag {
            e_tag: Some(format!("{observed}-etag")),
            version: Some(format!("{observed}-version")),
        };
        let expected = if existing {
            ImmutableCreateOutcome::Existing { bytes, identity }
        } else {
            ImmutableCreateOutcome::Created(identity)
        };
        assert_eq!(
            outcome, expected,
            "existing={existing}, verification={verification:?}"
        );
    }
}

#[tokio::test]
async fn logical_immutable_create_withholds_identity_when_readback_is_corrupt() {
    let store = memory_store_with_inner(Arc::new(ReadFaultStore {
        inner: Arc::new(InMemory::new()),
        fault: ReadFault::Body(vec![Bytes::from_static(b"changed!!")]),
    }));
    let error = store
        .create_or_read_immutable(
            &Path::from("blobs/corrupt-readback"),
            Bytes::from_static(b"candidate"),
            1024,
        )
        .await
        .expect_err("invalid bytes cannot acquire a verified identity");
    assert!(matches!(error, StorageError::CorruptObject { .. }));
}

#[tokio::test]
async fn logical_immutable_create_retries_one_corrupt_readback() {
    let inner = Arc::new(ReadFaultStore {
        inner: Arc::new(InMemory::new()),
        fault: ReadFault::CorruptReads {
            bad_reads: 1,
            attempts: AtomicU64::new(0),
        },
    });
    let store = memory_store_with_inner(inner);
    let outcome = store
        .create_or_read_immutable(
            &Path::from("blobs/transient-corrupt-readback"),
            Bytes::from_static(b"candidate"),
            1024,
        )
        .await
        .unwrap();
    assert_eq!(
        outcome,
        ImmutableCreateOutcome::Created(ETag {
            e_tag: Some("get-2-etag".to_owned()),
            version: Some("get-2-version".to_owned()),
        })
    );
}

#[tokio::test]
async fn immutable_readback_retries_only_reads_and_still_rejects_persistent_corruption() {
    for logical in [false, true] {
        for bad_reads in 0..=2 {
            let inner = Arc::new(crate::test_support::CountingObjectStore::new(Arc::new(
                ReadFaultStore {
                    inner: Arc::new(InMemory::new()),
                    fault: ReadFault::CorruptReads {
                        bad_reads,
                        attempts: AtomicU64::new(0),
                    },
                },
            )));
            let store = memory_store_with_inner(inner.clone());
            let path = Path::from("blobs/verified-create");
            let body = Bytes::from_static(b"candidate");
            let outcome = if logical {
                store
                    .create_or_read_immutable(&path, body, 1024)
                    .await
                    .map(|_| ())
            } else {
                store.put_if_absent_verified(&path, body).await.map(|_| ())
            };
            let success = outcome.is_ok();
            let corrupt = matches!(outcome, Err(StorageError::CorruptObject { .. }));
            assert_eq!(
                (success, corrupt, inner.put_requests(), inner.counts().full),
                (
                    bad_reads < 2,
                    bad_reads == 2,
                    1,
                    if bad_reads == 0 { 1 } else { 2 }
                ),
                "logical={logical}, bad_reads={bad_reads}"
            );
        }
    }
}

#[tokio::test]
async fn logical_immutable_create_rejects_oversized_existing_body() {
    let store = memory_store();
    let path = Path::from("blobs/oversized-logical-content-address");
    store
        .put(&path, Bytes::from_static(b"too large"))
        .await
        .unwrap();

    let error = store
        .create_or_read_immutable(&path, Bytes::from_static(b"candidate"), 4)
        .await
        .expect_err("existing bodies remain bounded");

    assert!(matches!(error, StorageError::CorruptObject { .. }));
}

#[tokio::test]
async fn logical_immutable_create_applies_attributes_on_create() {
    let inner = Arc::new(InMemory::new());
    let store = Store::new(inner.clone());
    let path = Path::from("blobs/classed-logical-content-address");
    let mut attributes = Attributes::new();
    attributes.insert(Attribute::StorageClass, "STANDARD_IA".to_owned().into());

    let outcome = store
        .create_or_read_immutable_with_attributes(
            &path,
            Bytes::from_static(b"candidate"),
            1024,
            attributes,
        )
        .await
        .unwrap();

    let result = inner.get(&path).await.unwrap();
    assert_eq!(
        outcome,
        ImmutableCreateOutcome::Created(ETag {
            e_tag: result.meta.e_tag.clone(),
            version: result.meta.version.clone(),
        })
    );
    assert_eq!(
        result.attributes.get(&Attribute::StorageClass),
        Some(&"STANDARD_IA".to_owned().into())
    );
}

#[tokio::test]
async fn logical_immutable_reuse_does_not_mutate_attributes() {
    let inner = Arc::new(InMemory::new());
    let store = Store::new(inner.clone());
    let path = Path::from("blobs/reused-classed-logical-content-address");
    let mut original = Attributes::new();
    original.insert(Attribute::StorageClass, "STANDARD_IA".to_owned().into());
    store
        .create_or_read_immutable_with_attributes(
            &path,
            Bytes::from_static(b"candidate"),
            1024,
            original,
        )
        .await
        .unwrap();
    let mut replacement = Attributes::new();
    replacement.insert(Attribute::StorageClass, "DEEP_ARCHIVE".to_owned().into());

    let outcome = store
        .create_or_read_immutable_with_attributes(
            &path,
            Bytes::from_static(b"candidate"),
            1024,
            replacement,
        )
        .await
        .unwrap();

    assert!(matches!(outcome, ImmutableCreateOutcome::Existing { .. }));
    let result = inner.get(&path).await.unwrap();
    assert_eq!(
        result.attributes.get(&Attribute::StorageClass),
        Some(&"STANDARD_IA".to_owned().into())
    );
}

#[tokio::test]
async fn create_strict_conflicts_even_for_identical_content() {
    let counter = Arc::new(crate::test_support::CountingObjectStore::new(Arc::new(
        object_store::memory::InMemory::new(),
    )));
    let store = Store::new(counter.clone());
    let path = Path::from("locks/refs/heads/main/lock");
    let body = Bytes::from_static(b"same payload");

    store.create_strict(&path, body.clone()).await.unwrap();
    counter.reset();
    let err = store
        .create_strict(&path, body)
        .await
        .expect_err("strict create must not be idempotent for mutable coordination objects");
    assert_eq!(counter.request_count(), 1);
    assert!(
        matches!(err, StorageError::StateConflict { .. }),
        "expected CasConflict, got {err:?}"
    );
}

#[tokio::test]
async fn put_conflicts_on_different_content() {
    let store = memory_store();
    let path = Path::from("blobs/diff");

    store
        .put(&path, Bytes::from_static(b"first"))
        .await
        .unwrap();
    let err = store
        .put(&path, Bytes::from_static(b"second"))
        .await
        .expect_err("conflicting content must not overwrite");
    assert!(
        matches!(err, StorageError::StateConflict { .. }),
        "expected CasConflict, got {err:?}"
    );
}

#[tokio::test]
async fn staging_put_records_canonical_mapping_and_only_writes_staged_object() {
    let store = memory_store().with_staging_writes("repo/staging/push-1".to_owned());
    let canonical = Path::from("repo/manifests/candidate.json");
    let staged = Path::from("repo/staging/push-1/objects/repo/manifests/candidate.json");
    let body = Bytes::from_static(b"candidate");
    let hash = *blake3::hash(&body).as_bytes();

    store.put(&canonical, body.clone()).await.unwrap();

    let err = store
        .get_with_etag(&canonical)
        .await
        .expect_err("protected store must not write canonical object");
    assert!(
        matches!(err, StorageError::NotFound { .. }),
        "expected NotFound for canonical object, got {err:?}"
    );
    let (got, _etag) = store.get_with_etag(&staged).await.unwrap();
    assert_eq!(got, body);
    assert_eq!(
        store.staged_writes(),
        vec![StagedWrite {
            canonical_key: canonical.to_string(),
            staged_key: staged.to_string(),
            blake3: hex_lower(&hash),
            size: body.len() as u64,
        }]
    );
}

#[tokio::test]
async fn flush_staged_writes_verifies_every_recorded_remote_object() {
    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(inner.clone()).with_staging_writes("repo/staging/push-1".to_owned());
    let canonical = Path::from("repo/xorbs/xorb-a");
    let staged = Path::from("repo/staging/push-1/objects/repo/xorbs/xorb-a");

    store
        .put(&canonical, Bytes::from_static(b"durable"))
        .await
        .unwrap();
    let flushed = store.flush_staged_writes(4).await.unwrap();
    assert_eq!(flushed, store.staged_writes());

    inner
        .put(&staged, Bytes::from_static(b"short").into())
        .await
        .unwrap();
    let error = store.flush_staged_writes(4).await.unwrap_err();
    assert!(matches!(error, StorageError::CorruptObject { .. }));
}

#[tokio::test]
async fn staging_control_file_reads_use_write_store_without_recording() {
    let read_inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let write_inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(read_inner.clone())
        .with_staging_write_store("repo/staging/push-1".to_owned(), write_inner.clone());
    let plan = Path::from("repo/staging/push-1/push-plan.json");
    let body = Bytes::from_static(br#"{"schema_version":1}"#);

    store.put_exact(&plan, body.clone()).await.unwrap();

    let err = read_inner
        .get(&plan)
        .await
        .expect_err("canonical read store should not receive staging control writes");
    assert!(
        matches!(err, object_store::Error::NotFound { .. }),
        "expected NotFound from read store, got {err:?}"
    );
    let got = write_inner.get(&plan).await.unwrap().bytes().await.unwrap();
    assert_eq!(got, body);
    let (got_through_staged_route, _) = store.get_with_etag(&plan).await.unwrap();
    assert_eq!(got_through_staged_route, body);
    assert!(store.staged_writes().is_empty());
}

#[tokio::test]
async fn staging_put_exact_canonical_file_records_staged_mapping() {
    let store = memory_store().with_staging_writes("repo/staging/push-1".to_owned());
    let canonical = Path::from("repo/metadata/pack/segments/hash.json");
    let staged = Path::from("repo/staging/push-1/objects/repo/metadata/pack/segments/hash.json");
    let body = Bytes::from_static(b"segment");
    let hash = *blake3::hash(&body).as_bytes();

    store.put_exact(&canonical, body.clone()).await.unwrap();

    let err = store
        .get_with_etag(&canonical)
        .await
        .expect_err("put_exact must stage canonical writes in protected mode");
    assert!(
        matches!(err, StorageError::NotFound { .. }),
        "expected NotFound for canonical object, got {err:?}"
    );
    let (got, _etag) = store.get_with_etag(&staged).await.unwrap();
    assert_eq!(got, body);
    assert_eq!(
        store.staged_writes(),
        vec![StagedWrite {
            canonical_key: canonical.to_string(),
            staged_key: staged.to_string(),
            blake3: hex_lower(&hash),
            size: body.len() as u64,
        }]
    );
}

#[tokio::test]
async fn read_routes_use_longest_matching_prefix() {
    let broad: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let narrow: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let fallback: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let path = Path::from("repo/metadata/pack/index.json");
    broad
        .put(&path, Bytes::from_static(b"broad").into())
        .await
        .unwrap();
    narrow
        .put(&path, Bytes::from_static(b"narrow").into())
        .await
        .unwrap();
    let store = Store::new(fallback).with_read_routes(vec![
        ("repo/metadata".to_owned(), broad),
        ("repo/metadata/pack".to_owned(), narrow),
    ]);

    let (got, _etag) = store.get_with_etag(&path).await.unwrap();
    assert_eq!(got.as_ref(), b"narrow");
}

#[tokio::test]
async fn scoped_reads_do_not_grant_canonical_writes() {
    let read_inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let write_inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let canonical = Path::from("repo/packs/pack-1.pack");
    let staged = Path::from("repo/staging/push-1/objects/repo/packs/pack-1.pack");
    read_inner
        .put(&canonical, Bytes::from_static(b"existing").into())
        .await
        .unwrap();
    let store = Store::new(read_inner.clone())
        .with_read_routes(vec![("repo/packs".to_owned(), read_inner.clone())])
        .with_staging_write_store("repo/staging/push-1".to_owned(), write_inner.clone());

    let (got, _etag) = store.get_with_etag(&canonical).await.unwrap();
    assert_eq!(got.as_ref(), b"existing");
    store
        .put(&canonical, Bytes::from_static(b"candidate"))
        .await
        .unwrap();
    let (still_canonical, _etag) = store.get_with_etag(&canonical).await.unwrap();
    assert_eq!(still_canonical.as_ref(), b"existing");
    let staged_body = write_inner
        .get(&staged)
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(staged_body.as_ref(), b"candidate");
}

#[tokio::test]
async fn staging_multipart_uses_write_store_and_records_mapping() {
    let read_inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let write_inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(read_inner.clone())
        .with_staging_write_store("repo/staging/push-1".to_owned(), write_inner.clone());
    let canonical = Path::from("repo/xorbs/abc");
    let staged = Path::from("repo/staging/push-1/objects/repo/xorbs/abc");
    let body = Bytes::from_static(b"large enough for multipart test");
    let hash = *blake3::hash(&body).as_bytes();
    let cancel = tokio_util::sync::CancellationToken::new();

    store
        .put_multipart_retry(&canonical, body.clone(), 5, &cancel, None)
        .await
        .unwrap();

    let err = store
        .get_with_etag(&canonical)
        .await
        .expect_err("protected multipart upload must not write canonical object");
    assert!(
        matches!(err, StorageError::NotFound { .. }),
        "expected NotFound for canonical object, got {err:?}"
    );
    let got = write_inner
        .get(&staged)
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(got, body);
    assert_eq!(
        store.staged_writes(),
        vec![StagedWrite {
            canonical_key: canonical.to_string(),
            staged_key: staged.to_string(),
            blake3: hex_lower(&hash),
            size: body.len() as u64,
        }]
    );
}

#[tokio::test]
async fn staging_multipart_file_uses_write_store_and_records_mapping() {
    let read_inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let write_inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(read_inner.clone())
        .with_staging_write_store("repo/staging/push-1".to_owned(), write_inner.clone());
    let canonical = Path::from("repo/xorbs/file-backed");
    let staged = Path::from("repo/staging/push-1/objects/repo/xorbs/file-backed");
    let body = Bytes::from_static(b"file-backed multipart body");
    let hash = *blake3::hash(&body).as_bytes();
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("payload.xorb");
    tokio::fs::write(&source, &body).await.unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();

    store
        .put_multipart_file_retry(
            &canonical,
            &source,
            body.len() as u64,
            hash,
            5,
            &cancel,
            None,
        )
        .await
        .unwrap();

    let err = store
        .get_with_etag(&canonical)
        .await
        .expect_err("protected multipart upload must not write canonical object");
    assert!(
        matches!(err, StorageError::NotFound { .. }),
        "expected NotFound for canonical object, got {err:?}"
    );
    let got = write_inner
        .get(&staged)
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(got, body);
    assert_eq!(
        store.staged_writes(),
        vec![StagedWrite {
            canonical_key: canonical.to_string(),
            staged_key: staged.to_string(),
            blake3: hex_lower(&hash),
            size: body.len() as u64,
        }]
    );
}

struct MemoryUploadSource {
    bytes: Bytes,
    largest_read: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl MultipartUploadSource for MemoryUploadSource {
    async fn byte_len(&self) -> Result<u64> {
        Ok(self.bytes.len() as u64)
    }

    async fn read_exact(&self, offset: u64, length: usize) -> Result<Bytes> {
        self.largest_read
            .fetch_max(length, std::sync::atomic::Ordering::SeqCst);
        let start = usize::try_from(offset).map_err(|error| StorageError::ReadRejected {
            source: Box::new(error),
        })?;
        let end = start
            .checked_add(length)
            .ok_or_else(|| StorageError::Internal("test source range overflow".to_owned()))?;
        Ok(self.bytes.slice(start..end))
    }
}

#[tokio::test]
async fn multipart_source_is_range_bounded_and_hash_verified() {
    let store = memory_store();
    let path = Path::from("blobs/injected-source");
    let body = Bytes::from(vec![7; 65_537]);
    let largest_read = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let source: Arc<dyn MultipartUploadSource> = Arc::new(MemoryUploadSource {
        bytes: body.clone(),
        largest_read: Arc::clone(&largest_read),
    });
    let cancel = tokio_util::sync::CancellationToken::new();

    store
        .put_multipart_source_retry(
            &path,
            source,
            body.len() as u64,
            *blake3::hash(&body).as_bytes(),
            4_096,
            &cancel,
            None,
        )
        .await
        .unwrap();

    assert_eq!(
        largest_read.load(std::sync::atomic::Ordering::SeqCst),
        4_096
    );
    assert_eq!(store.get_with_etag(&path).await.unwrap().0, body);
}

#[tokio::test]
async fn multipart_file_rejects_hash_mismatch_before_completion() {
    let store = memory_store();
    let path = Path::from("blobs/file-hash-mismatch");
    let body = Bytes::from_static(b"file body");
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("payload");
    tokio::fs::write(&source, &body).await.unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();

    let error = store
        .put_multipart_file_retry(&path, &source, body.len() as u64, [0; 32], 3, &cancel, None)
        .await
        .expect_err("multipart file upload must verify its expected hash");
    assert!(matches!(error, StorageError::CorruptObject { .. }));
    assert!(matches!(
        store.head(&path).await,
        Err(StorageError::NotFound { .. })
    ));
}

#[tokio::test]
async fn multipart_file_rejects_size_mismatch_before_upload() {
    let store = memory_store();
    let path = Path::from("blobs/file-size-mismatch");
    let body = Bytes::from_static(b"file body");
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("payload");
    tokio::fs::write(&source, &body).await.unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();

    let error = store
        .put_multipart_file_retry(
            &path,
            &source,
            body.len() as u64 + 1,
            *blake3::hash(&body).as_bytes(),
            3,
            &cancel,
            None,
        )
        .await
        .expect_err("multipart file upload must verify its expected size");
    assert!(matches!(error, StorageError::CorruptObject { .. }));
    assert!(matches!(
        store.head(&path).await,
        Err(StorageError::NotFound { .. })
    ));
}

#[tokio::test]
async fn resumable_upload_rejects_hash_before_claim_or_provider_creation() {
    let inner = Arc::new(InMemory::new());
    let multipart = Arc::new(TestMultipartStore::new(
        inner,
        CompleteBehavior::Normal,
        false,
    ));
    let store = resumable_store(Arc::clone(&multipart));
    let journal = TestJournal::default();
    let body = b"verified before provider state";
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("payload");
    tokio::fs::write(&source, body).await.unwrap();

    let error = store
        .put_multipart_file_resumable(
            &Path::from("blobs/preverified"),
            &source,
            body.len() as u64,
            [9; 32],
            b"payload",
            5,
            &tokio_util::sync::CancellationToken::new(),
            None,
            Some(&journal),
        )
        .await
        .expect_err("wrong expected hash must fail before provider state exists");

    assert!(matches!(error, StorageError::CorruptObject { .. }));
    assert_eq!(journal.claims.load(Ordering::Relaxed), 0);
    assert_eq!(multipart.creates.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn resumable_existing_object_retries_transient_body_read() {
    let inner = Arc::new(InMemory::new());
    let body = Bytes::from_static(b"already durable");
    let path = Path::from("blobs/existing-after-transient-read");
    inner.put(&path, body.clone().into()).await.unwrap();
    let read_store: Arc<dyn ObjectStore> = Arc::new(ReadFaultStore {
        inner: Arc::clone(&inner),
        fault: ReadFault::Transient(AtomicU64::new(1)),
    });
    let multipart: Arc<dyn MultipartStore> = inner;
    let identity = BucketIdentity::new(StorageProviderKind::S3, "s3.example.test", "bucket");
    let store = memory_store_with_inner(read_store)
        .with_bucket_identity(identity.clone())
        .with_multipart(multipart, identity);
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("payload");
    tokio::fs::write(&source, &body).await.unwrap();
    let journal = TestJournal::default();
    let hash = *blake3::hash(&body).as_bytes();

    let outcome = store
        .put_multipart_file_resumable(
            &path,
            &source,
            body.len() as u64,
            hash,
            &hash,
            8,
            &tokio_util::sync::CancellationToken::new(),
            None,
            Some(&journal),
        )
        .await
        .unwrap();

    assert_eq!(
        outcome,
        crate::multipart::ResumableUploadOutcome::AlreadyPresent
    );
    assert_eq!(journal.claims.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn explicit_multipart_abort_retries_transient_failure() {
    let inner = Arc::new(InMemory::new());
    let multipart = Arc::new(TestMultipartStore::new(
        inner,
        CompleteBehavior::Normal,
        false,
    ));
    let store = resumable_store(Arc::clone(&multipart));
    let path = Path::from("blobs/abort-retry");
    let upload_id = multipart.create_multipart(&path).await.unwrap();
    multipart.abort_failures.store(1, Ordering::Relaxed);

    store
        .abort_explicit_multipart(&path, upload_id.as_ref())
        .await
        .unwrap();

    assert_eq!(multipart.aborts.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn resumable_upload_reuses_recorded_provider_parts() {
    use crate::multipart::MultipartJournal as _;

    let inner = Arc::new(InMemory::new());
    let multipart = Arc::new(TestMultipartStore::new(
        inner,
        CompleteBehavior::Normal,
        false,
    ));
    let store = resumable_store(Arc::clone(&multipart));
    let journal = TestJournal::default();
    let path = Path::from("blobs/resume");
    let body = b"resume exact provider parts";
    let hash = *blake3::hash(body).as_bytes();
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("payload");
    tokio::fs::write(&source, body).await.unwrap();
    let target = store.multipart_target(&path).unwrap();
    let now = unix_now();
    let claim = match journal
        .claim(
            &target,
            &hash,
            &hash,
            body.len() as u64,
            8,
            "first-owner",
            now,
            MULTIPART_LEASE_DURATION,
        )
        .await
        .unwrap()
    {
        crate::multipart::JournalClaimOutcome::Acquired(claim) => claim,
        crate::multipart::JournalClaimOutcome::Busy => panic!("new journal must be acquirable"),
    };
    let upload_id = multipart.create_multipart(&path).await.unwrap();
    assert!(
        journal
            .bind_upload(
                &claim.lease,
                upload_id.as_ref(),
                now,
                MULTIPART_LEASE_DURATION,
            )
            .await
            .unwrap()
    );
    let provider_part = multipart
        .put_part(
            &path,
            &upload_id,
            0,
            Bytes::copy_from_slice(&body[..8]).into(),
        )
        .await
        .unwrap();
    assert!(
        journal
            .record_part(
                &claim.lease,
                &crate::multipart::JournalPart {
                    part_idx: 0,
                    content_id: provider_part.content_id,
                    size: 8,
                },
                now,
                MULTIPART_LEASE_DURATION,
            )
            .await
            .unwrap()
    );
    assert!(journal.release_owned(&claim.lease, now).await.unwrap());

    let outcome = store
        .put_multipart_file_resumable(
            &path,
            &source,
            body.len() as u64,
            hash,
            &hash,
            8,
            &tokio_util::sync::CancellationToken::new(),
            None,
            Some(&journal),
        )
        .await
        .unwrap();

    assert_eq!(outcome, crate::multipart::ResumableUploadOutcome::Resumed);
    assert_eq!(multipart.creates.load(Ordering::Relaxed), 1);
    assert_eq!(multipart.parts.load(Ordering::Relaxed), 4);
    assert_eq!(
        store.get_with_etag(&path).await.unwrap().0,
        Bytes::copy_from_slice(body)
    );
}

#[tokio::test]
async fn resumable_upload_replaces_missing_provider_session() {
    use crate::multipart::MultipartJournal as _;

    let inner = Arc::new(InMemory::new());
    let multipart = Arc::new(TestMultipartStore::new(
        inner,
        CompleteBehavior::Normal,
        false,
    ));
    let store = resumable_store(Arc::clone(&multipart));
    let journal = TestJournal::default();
    let path = Path::from("blobs/provider-session-lost");
    let body = b"provider session vanishes after one durable part";
    let hash = *blake3::hash(body).as_bytes();
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("payload");
    tokio::fs::write(&source, body).await.unwrap();
    let target = store.multipart_target(&path).unwrap();
    let now = unix_now();
    let claim = match journal
        .claim(
            &target,
            &hash,
            &hash,
            body.len() as u64,
            8,
            "first-owner",
            now,
            MULTIPART_LEASE_DURATION,
        )
        .await
        .unwrap()
    {
        crate::multipart::JournalClaimOutcome::Acquired(claim) => claim,
        crate::multipart::JournalClaimOutcome::Busy => panic!("new journal must be acquirable"),
    };
    let lost_upload_id = multipart.create_multipart(&path).await.unwrap();
    assert!(
        journal
            .bind_upload(
                &claim.lease,
                lost_upload_id.as_ref(),
                now,
                MULTIPART_LEASE_DURATION,
            )
            .await
            .unwrap()
    );
    let provider_part = multipart
        .put_part(
            &path,
            &lost_upload_id,
            0,
            Bytes::copy_from_slice(&body[..8]).into(),
        )
        .await
        .unwrap();
    assert!(
        journal
            .record_part(
                &claim.lease,
                &crate::multipart::JournalPart {
                    part_idx: 0,
                    content_id: provider_part.content_id,
                    size: 8,
                },
                now,
                MULTIPART_LEASE_DURATION,
            )
            .await
            .unwrap()
    );
    assert!(journal.release_owned(&claim.lease, now).await.unwrap());
    multipart
        .abort_multipart(&path, &lost_upload_id)
        .await
        .unwrap();
    multipart
        .missing_upload_ids
        .lock()
        .unwrap()
        .insert(lost_upload_id.to_string());
    let credited = AtomicU64::new(0);
    let on_part = |bytes| {
        credited.fetch_add(bytes, Ordering::Relaxed);
    };

    let outcome = store
        .put_multipart_file_resumable(
            &path,
            &source,
            body.len() as u64,
            hash,
            &hash,
            8,
            &tokio_util::sync::CancellationToken::new(),
            Some(&on_part),
            Some(&journal),
        )
        .await
        .unwrap();

    assert_eq!(outcome, crate::multipart::ResumableUploadOutcome::Uploaded);
    assert_eq!(multipart.creates.load(Ordering::Relaxed), 2);
    assert_eq!(credited.load(Ordering::Relaxed), body.len() as u64);
    assert_eq!(
        store.get_with_etag(&path).await.unwrap().0,
        Bytes::copy_from_slice(body)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_resumable_uploads_have_one_provider_owner() {
    use crate::multipart::MultipartJournal as _;

    for resume_existing in [false, true] {
        let inner = Arc::new(InMemory::new());
        let multipart = Arc::new(TestMultipartStore::new(
            inner,
            CompleteBehavior::Normal,
            true,
        ));
        let store = resumable_store(Arc::clone(&multipart));
        let journal = Arc::new(TestJournal::default());
        let body = b"one owner completes this upload";
        let hash = *blake3::hash(body).as_bytes();
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("payload");
        tokio::fs::write(&source, body).await.unwrap();
        let path = Path::from("blobs/concurrent");

        if resume_existing {
            let target = store.multipart_target(&path).unwrap();
            let now = unix_now();
            let crate::multipart::JournalClaimOutcome::Acquired(claim) = journal
                .claim(
                    &target,
                    &hash,
                    &hash,
                    body.len() as u64,
                    64,
                    "original",
                    now,
                    MULTIPART_LEASE_DURATION,
                )
                .await
                .unwrap()
            else {
                panic!("new journal must be acquirable")
            };
            let upload_id = multipart.create_multipart(&path).await.unwrap();
            assert!(
                journal
                    .bind_upload(&claim.lease, &upload_id, now, MULTIPART_LEASE_DURATION)
                    .await
                    .unwrap()
            );
            assert!(journal.release_owned(&claim.lease, now).await.unwrap());
        }

        let first = {
            let store = store.clone();
            let journal = Arc::clone(&journal);
            let source = source.clone();
            let path = path.clone();
            tokio::spawn(async move {
                store
                    .put_multipart_file_resumable(
                        &path,
                        &source,
                        body.len() as u64,
                        hash,
                        &hash,
                        64,
                        &tokio_util::sync::CancellationToken::new(),
                        None,
                        Some(journal.as_ref()),
                    )
                    .await
            })
        };
        let started = multipart.part_started.acquire().await.unwrap();
        started.forget();
        let claims_before_second = journal.claims.load(Ordering::Relaxed);
        let second = {
            let store = store.clone();
            let journal = Arc::clone(&journal);
            let source = source.clone();
            let path = path.clone();
            tokio::spawn(async move {
                store
                    .put_multipart_file_resumable(
                        &path,
                        &source,
                        body.len() as u64,
                        hash,
                        &hash,
                        64,
                        &tokio_util::sync::CancellationToken::new(),
                        None,
                        Some(journal.as_ref()),
                    )
                    .await
            })
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            while journal.claims.load(Ordering::Relaxed) == claims_before_second {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        multipart.part_release.add_permits(1);
        let first = first.await.unwrap().unwrap();
        let second = second.await.unwrap().unwrap();

        let expected = if resume_existing {
            crate::multipart::ResumableUploadOutcome::Resumed
        } else {
            crate::multipart::ResumableUploadOutcome::Uploaded
        };
        assert_eq!(first, expected);
        assert_eq!(
            second,
            crate::multipart::ResumableUploadOutcome::AlreadyPresent
        );
        assert_eq!(multipart.creates.load(Ordering::Relaxed), 1);
        assert_eq!(multipart.completes.load(Ordering::Relaxed), 1);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelled_upload_releases_lease_and_resumes_same_provider_session() {
    let inner = Arc::new(InMemory::new());
    let multipart = Arc::new(TestMultipartStore::new(
        inner,
        CompleteBehavior::Normal,
        true,
    ));
    let store = resumable_store(Arc::clone(&multipart));
    let journal = Arc::new(TestJournal::default());
    let body = b"interrupted upload resumes its provider session";
    let hash = *blake3::hash(body).as_bytes();
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("payload");
    tokio::fs::write(&source, body).await.unwrap();
    let path = Path::from("blobs/interrupted");
    let cancel = tokio_util::sync::CancellationToken::new();

    let interrupted = {
        let store = store.clone();
        let journal = Arc::clone(&journal);
        let source = source.clone();
        let path = path.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move {
            store
                .put_multipart_file_resumable(
                    &path,
                    &source,
                    body.len() as u64,
                    hash,
                    &hash,
                    64,
                    &cancel,
                    None,
                    Some(journal.as_ref()),
                )
                .await
        })
    };
    let started = multipart.part_started.acquire().await.unwrap();
    started.forget();
    cancel.cancel();
    assert!(matches!(
        interrupted.await.unwrap(),
        Err(StorageError::Cancelled)
    ));
    assert!(journal.row.lock().unwrap().is_some());

    let outcome = store
        .put_multipart_file_resumable(
            &path,
            &source,
            body.len() as u64,
            hash,
            &hash,
            64,
            &tokio_util::sync::CancellationToken::new(),
            None,
            Some(journal.as_ref()),
        )
        .await
        .unwrap();

    assert_eq!(outcome, crate::multipart::ResumableUploadOutcome::Resumed);
    assert_eq!(multipart.creates.load(Ordering::Relaxed), 1);
    assert_eq!(multipart.completes.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn uncertain_completion_is_accepted_only_after_canonical_readback() {
    let inner = Arc::new(InMemory::new());
    let multipart = Arc::new(TestMultipartStore::new(
        inner,
        CompleteBehavior::ErrorAfterCommit,
        false,
    ));
    let store = resumable_store(multipart);
    let journal = TestJournal::default();
    let body = b"provider committed before response was lost";
    let hash = *blake3::hash(body).as_bytes();
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("payload");
    tokio::fs::write(&source, body).await.unwrap();

    let outcome = store
        .put_multipart_file_resumable(
            &Path::from("blobs/uncertain"),
            &source,
            body.len() as u64,
            hash,
            &hash,
            9,
            &tokio_util::sync::CancellationToken::new(),
            None,
            Some(&journal),
        )
        .await
        .unwrap();
    assert_eq!(outcome, crate::multipart::ResumableUploadOutcome::Uploaded);
    assert!(journal.row.lock().unwrap().is_none());
}

#[tokio::test]
async fn corrupt_provider_completion_is_repaired_once_then_rejected() {
    let inner = Arc::new(InMemory::new());
    let multipart = Arc::new(TestMultipartStore::new(
        inner,
        CompleteBehavior::CorruptAfterCommit,
        false,
    ));
    let store = resumable_store(Arc::clone(&multipart));
    let journal = TestJournal::default();
    let body = b"provider returns the wrong canonical bytes";
    let hash = *blake3::hash(body).as_bytes();
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("payload");
    tokio::fs::write(&source, body).await.unwrap();

    let error = store
        .put_multipart_file_resumable(
            &Path::from("blobs/corrupt-complete"),
            &source,
            body.len() as u64,
            hash,
            &hash,
            11,
            &tokio_util::sync::CancellationToken::new(),
            None,
            Some(&journal),
        )
        .await
        .expect_err("two corrupt completions must not be accepted");

    assert!(matches!(error, StorageError::CorruptObject { .. }));
    assert_eq!(multipart.creates.load(Ordering::Relaxed), 2);
    assert_eq!(multipart.completes.load(Ordering::Relaxed), 2);
    assert!(journal.row.lock().unwrap().is_none());
}

#[tokio::test]
async fn multipart_upload_rejects_zero_part_size() {
    let store = memory_store();
    let cancel = tokio_util::sync::CancellationToken::new();
    let error = store
        .put_multipart_retry(
            &Path::from("blobs/zero-part"),
            Bytes::from_static(b"body"),
            0,
            &cancel,
            None,
        )
        .await
        .expect_err("zero-sized multipart parts are invalid");
    assert!(matches!(error, StorageError::Internal(_)));
}

#[tokio::test]
async fn promote_staged_content_addressed_object_copies_missing_canonical() {
    let store = memory_store();
    let staged = Path::from("repo/staging/push-1/packs/tmp.pack");
    let canonical = Path::from("repo/packs/pack-a.pack");
    let body = Bytes::from_static(b"pack body");
    let hash = *blake3::hash(&body).as_bytes();
    store.put(&staged, body.clone()).await.unwrap();

    let promoted = store
        .promote_staged_content_addressed_object(&staged, &canonical, hash, body.len() as u64)
        .await
        .unwrap();

    assert!(promoted);
    let (got, _) = store.get_with_etag(&canonical).await.unwrap();
    assert_eq!(got, body);
}

#[tokio::test]
async fn promote_staged_content_addressed_object_accepts_matching_canonical() {
    let store = memory_store();
    let staged = Path::from("repo/staging/push-1/packs/tmp.pack");
    let canonical = Path::from("repo/packs/pack-a.pack");
    let body = Bytes::from_static(b"pack body");
    let hash = *blake3::hash(&body).as_bytes();
    store.put(&staged, body.clone()).await.unwrap();
    store.put(&canonical, body.clone()).await.unwrap();

    let promoted = store
        .promote_staged_content_addressed_object(&staged, &canonical, hash, body.len() as u64)
        .await
        .unwrap();

    assert!(!promoted);
}

#[tokio::test]
async fn promote_staged_content_addressed_object_rejects_different_canonical() {
    let store = memory_store();
    let staged = Path::from("repo/staging/push-1/packs/tmp.pack");
    let canonical = Path::from("repo/packs/pack-a.pack");
    let body = Bytes::from_static(b"pack body");
    let hash = *blake3::hash(&body).as_bytes();
    store.put(&staged, body).await.unwrap();
    store
        .put(&canonical, Bytes::from_static(b"different"))
        .await
        .unwrap();

    let err = store
        .promote_staged_content_addressed_object(&staged, &canonical, hash, 9)
        .await
        .expect_err("different canonical content must fail");

    assert!(
        matches!(err, StorageError::CorruptObject { .. }),
        "expected corrupt object, got {err:?}"
    );
}

#[tokio::test]
async fn update_with_stale_etag_returns_cas_conflict() {
    let store = memory_store();
    let path = Path::from("refs/heads/main");

    store.put(&path, Bytes::from_static(b"v1")).await.unwrap();
    let (_body, etag) = store.get_with_etag(&path).await.unwrap();

    // Mutate with the fresh etag — succeeds and yields a new etag.
    let new_etag = store
        .update(&path, Bytes::from_static(b"v2"), etag.clone())
        .await
        .unwrap();
    assert_ne!(new_etag, etag);

    // Re-applying the original (now stale) etag must conflict.
    let err = store
        .update(&path, Bytes::from_static(b"v3"), etag)
        .await
        .expect_err("stale etag must not win CAS");
    assert!(
        matches!(err, StorageError::StateConflict { .. }),
        "expected CasConflict, got {err:?}"
    );
}

#[tokio::test]
async fn verify_returns_bytes_when_hash_matches() {
    let store = memory_store();
    let path = Path::from("blobs/verified");
    let body = Bytes::from_static(b"trust but verify");
    let hash = *blake3::hash(&body).as_bytes();

    store.put(&path, body.clone()).await.unwrap();
    let got = store.verify(&path, &hash).await.unwrap();
    assert_eq!(got, body);
}

#[tokio::test]
async fn bounded_verification_preserves_hash_checks_without_extra_requests() {
    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let counting = Arc::new(crate::test_support::CountingObjectStore::new(inner));
    let store = memory_store_with_inner(counting.clone());
    let path = Path::from("blobs/bounded-verified");
    let body = Bytes::from_static(b"trust but verify");
    let hash = *blake3::hash(&body).as_bytes();
    store.put(&path, body.clone()).await.unwrap();
    counting.reset();
    let actual = store
        .verify_bounded(&path, &hash, body.len() as u64)
        .await
        .unwrap();
    assert_eq!(actual, body);
    assert_eq!(
        counting.counts(),
        crate::test_support::ObjectReadCounts {
            heads: 0,
            ranges: 0,
            full: 1,
        }
    );
    assert!(matches!(
        store
            .verify_bounded(&path, &[0; 32], body.len() as u64)
            .await,
        Err(StorageError::CorruptObject { .. })
    ));
}

#[tokio::test]
async fn bounded_verification_rejects_oversize_headers_and_misframed_bodies() {
    let path = Path::from("blobs/bounded-framing");
    let body = Bytes::from_static(b"0123456789");
    let hash = *blake3::hash(&body).as_bytes();
    for (budget, fault) in [
        // Polling this oversized object's body would return a transport
        // error, not corruption; metadata admission must happen first.
        (9, ReadFault::BodyError),
        (10, ReadFault::Body(vec![Bytes::from_static(b"012")])),
        (
            10,
            ReadFault::Body(vec![Bytes::from_static(b"01234567890")]),
        ),
    ] {
        let inner = Arc::new(InMemory::new());
        inner.put(&path, body.clone().into()).await.unwrap();
        let store = memory_store_with_inner(Arc::new(ReadFaultStore { inner, fault }));
        assert!(matches!(
            store.verify_bounded(&path, &hash, budget).await,
            Err(StorageError::CorruptObject { .. })
        ));
    }
}

#[tokio::test]
async fn verify_flags_corruption_when_hash_mismatches() {
    let store = memory_store();
    let path = Path::from("blobs/corrupt");
    let body = Bytes::from_static(b"actual content");
    let wrong_hash = [0u8; 32];

    store.put(&path, body).await.unwrap();
    let err = store
        .verify(&path, &wrong_hash)
        .await
        .expect_err("mismatched hash must surface as corruption");
    assert!(
        matches!(err, StorageError::CorruptObject { .. }),
        "expected CorruptObject, got {err:?}"
    );
}

#[tokio::test]
async fn size_and_hash_verification_uses_one_body_request() {
    let inner: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
    let counting = Arc::new(crate::test_support::CountingObjectStore::new(inner));
    let store = Store::new(counting.clone());
    let path = Path::from("blobs/stream-verified");
    let body = Bytes::from_static(b"one response carries metadata and bytes");
    let hash = *blake3::hash(&body).as_bytes();
    store.put(&path, body.clone()).await.unwrap();
    counting.reset();

    store
        .verify_size_and_hash(&path, body.len() as u64, &hash)
        .await
        .unwrap();

    assert_eq!(
        counting.counts(),
        crate::test_support::ObjectReadCounts {
            heads: 0,
            ranges: 0,
            full: 1,
        }
    );
}

#[tokio::test]
async fn range_get_returns_requested_slice() {
    let store = memory_store();
    let path = Path::from("blobs/range");
    let body = Bytes::from_static(b"0123456789");

    store.put(&path, body).await.unwrap();
    let slice = store.range_get(&path, 2..7).await.unwrap();
    assert_eq!(slice.as_ref(), b"23456");
}

#[tokio::test]
async fn read_request_observer_reports_bounded_kinds_without_paths() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let observer = Arc::clone(&observed);
    let store = memory_store().with_read_request_observer(Arc::new(move |kind| {
        observer.lock().expect("observer lock").push(kind);
    }));
    let path = Path::from("blobs/observed");
    store
        .put(&path, Bytes::from_static(b"observed"))
        .await
        .unwrap();

    store.head(&path).await.unwrap();
    store.range_get(&path, 0..4).await.unwrap();
    store.get_with_etag(&path).await.unwrap();

    assert_eq!(
        *observed.lock().expect("observer lock"),
        [
            StorageReadKind::Head,
            StorageReadKind::Range,
            StorageReadKind::Get,
        ]
    );
}

#[tokio::test]
async fn buffered_range_carries_the_version_and_rejects_incomplete_framing() {
    let inner = Arc::new(InMemory::new());
    let path = Path::from("blobs/observed-range");
    let written = inner
        .put(&path, Bytes::from_static(b"abcdef").into())
        .await
        .unwrap();
    let store = Store::new(inner.clone());
    let (bytes, meta) = store.range_get_with_meta(&path, 2..10).await.unwrap();
    assert_eq!(bytes, b"cdef"[..]);
    assert_eq!(meta.size, 6);
    assert_eq!(meta.e_tag, written.e_tag);
    for fault in [
        ReadFault::Range(1..5),
        ReadFault::Body(vec![Bytes::from_static(b"cd")]),
        ReadFault::Body(vec![Bytes::from_static(b"cdefg")]),
    ] {
        let store = Store::new(Arc::new(ReadFaultStore {
            inner: inner.clone(),
            fault,
        }));
        assert!(matches!(
            store.range_get_with_meta(&path, 2..6).await,
            Err(StorageError::CorruptObject { .. })
        ));
    }
}

#[tokio::test]
async fn streamed_range_preserves_metadata_and_accounts_consumed_bytes() {
    let bytes_read = Arc::new(AtomicU64::new(0));
    let observer = bytes_read.clone();
    let store = memory_store().with_read_byte_observer(Arc::new(move |bytes| {
        observer.fetch_add(bytes, Ordering::Relaxed);
    }));
    let path = Path::from("blobs/streamed-range");
    store
        .put(&path, Bytes::from_static(b"0123456789"))
        .await
        .unwrap();

    let (meta, range, stream) = store.get_stream(&path, Some(2..7)).await.unwrap();
    let chunks: Vec<Bytes> = stream.try_collect().await.unwrap();
    let body = chunks.into_iter().flatten().collect::<Vec<_>>();

    assert_eq!(meta.size, 10);
    assert_eq!(range, 2..7);
    assert_eq!(body, b"23456");
    assert_eq!(bytes_read.load(Ordering::Relaxed), 5);
}

#[tokio::test]
async fn streamed_reads_accept_complete_chunked_and_empty_bodies() {
    for (body, requested, returned, chunks, expected) in [
        (
            "0123456789",
            None,
            0..10,
            vec!["01", "", "23456789"],
            "0123456789",
        ),
        (
            "0123456789",
            Some(2..99),
            2..10,
            vec!["234", "56789"],
            "23456789",
        ),
        ("", None, 0..0, vec![""], ""),
    ] {
        let inner = Arc::new(InMemory::new());
        let path = Path::from("framing");
        inner
            .put(&path, Bytes::from_static(body.as_bytes()).into())
            .await
            .unwrap();
        let store = Store::new(Arc::new(ReadFaultStore {
            inner,
            fault: ReadFault::Body(
                chunks
                    .into_iter()
                    .map(|chunk| Bytes::from_static(chunk.as_bytes()))
                    .collect(),
            ),
        }));
        let (meta, range, stream) = store.get_stream(&path, requested).await.unwrap();
        let bytes = stream
            .try_fold(Vec::new(), |mut body, chunk| async move {
                body.extend_from_slice(&chunk);
                Ok(body)
            })
            .await
            .unwrap();
        assert_eq!(
            (meta.size, range, bytes),
            (body.len() as u64, returned, expected.as_bytes().to_vec())
        );
    }
}

#[tokio::test]
async fn streamed_reads_preserve_transport_error_after_partial_body() {
    let inner = Arc::new(InMemory::new());
    let path = Path::from("framing");
    inner
        .put(&path, Bytes::from_static(b"0123456789").into())
        .await
        .unwrap();
    let store = Store::new(Arc::new(ReadFaultStore {
        inner,
        fault: ReadFault::BodyError,
    }));
    let (_, _, mut stream) = store.get_stream(&path, None).await.unwrap();
    assert_eq!(stream.next().await.unwrap().unwrap(), b"012"[..]);
    let error = stream.next().await.unwrap().unwrap_err();
    let StorageError::NetworkTransient {
        source: object_store::Error::Generic { source, .. },
    } = error
    else {
        panic!("original transport error expected");
    };
    assert_eq!(
        source.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::ConnectionReset
    );
}

#[tokio::test]
async fn streamed_reads_reject_invalid_framing() {
    let mut failures = Vec::new();
    for (label, range, fault) in [
        (
            "truncated full body",
            None,
            ReadFault::Body(vec![Bytes::from_static(b"012")]),
        ),
        (
            "oversized full body",
            None,
            ReadFault::Body(vec![Bytes::from_static(b"01234567890")]),
        ),
        (
            "truncated range",
            Some(2..7),
            ReadFault::Body(vec![Bytes::from_static(b"23")]),
        ),
        (
            "oversized range",
            Some(2..7),
            ReadFault::Body(vec![Bytes::from_static(b"234567")]),
        ),
        ("wrong full range", None, ReadFault::Range(1..10)),
        ("wrong requested range", Some(2..7), ReadFault::Range(3..8)),
    ] {
        let inner = Arc::new(InMemory::new());
        let path = Path::from("framing");
        inner
            .put(&path, Bytes::from_static(b"0123456789").into())
            .await
            .unwrap();
        let store = Store::new(Arc::new(ReadFaultStore { inner, fault }));
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("download");
        for surface in ["stream", "download", "bounded"] {
            let result = match surface {
                "stream" => match store.get_stream(&path, range.clone()).await {
                    Ok((_, _, stream)) => stream.try_collect::<Vec<_>>().await.map(|_| ()),
                    Err(error) => Err(error),
                },
                "download" => store
                    .download_to_path(&path, &destination)
                    .await
                    .map(|_| ()),
                "bounded" => store
                    .download_to_path_bounded(&path, &destination, 100)
                    .await
                    .map(|_| ()),
                _ => unreachable!(),
            };
            if !matches!(result, Err(StorageError::CorruptObject { .. })) {
                failures.push(format!("{surface}/{label}: {result:?}"));
            }
            if surface != "stream" && destination.exists() {
                failures.push(format!("{surface}/{label}: partial file remains"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn bounded_listing_stops_before_buffering_an_unbounded_prefix() {
    let store = memory_store();
    let prefix = Path::from("bounded");
    for key in ["bounded/a", "bounded/b"] {
        store
            .put(&Path::from(key), Bytes::from_static(b"x"))
            .await
            .unwrap();
    }

    assert!(
        store
            .list_prefix_bounded(&prefix, 1)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store
            .list_prefix_bounded(&prefix, 2)
            .await
            .unwrap()
            .map(|objects| objects.len()),
        Some(2)
    );
}

#[tokio::test]
async fn streaming_listing_returns_only_the_exact_prefix() {
    let store = memory_store();
    for key in ["stream/a", "stream/nested/b", "stream-neighbor/c"] {
        store
            .put(&Path::from(key), Bytes::from_static(b"x"))
            .await
            .unwrap();
    }

    let mut locations = store
        .list_stream(&Path::from("stream"))
        .map_ok(|meta| meta.location.to_string())
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    locations.sort();
    assert_eq!(locations, ["stream/a", "stream/nested/b"]);
}

#[tokio::test]
async fn read_byte_observer_counts_successful_body_reads() {
    let bytes_read = Arc::new(AtomicU64::new(0));
    let observer = bytes_read.clone();
    let store = memory_store().with_read_byte_observer(Arc::new(move |bytes| {
        observer.fetch_add(bytes, Ordering::Relaxed);
    }));
    let path = Path::from("blobs/accounted");
    let body = Bytes::from_static(b"0123456789");
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("downloaded");

    store.put(&path, body).await.unwrap();
    let (whole, _etag) = store.get_with_etag(&path).await.unwrap();
    let slice = store.range_get(&path, 2..7).await.unwrap();
    let downloaded = store.download_to_path(&path, &dest).await.unwrap();

    assert_eq!(whole.len() as u64 + slice.len() as u64 + downloaded, 25);
    assert_eq!(bytes_read.load(Ordering::Relaxed), 25);
}

#[tokio::test]
async fn head_returns_metadata_for_existing_object() {
    let store = memory_store();
    let path = Path::from("blobs/head");
    let body = Bytes::from_static(b"meta check");

    store.put(&path, body.clone()).await.unwrap();
    let meta = store.head(&path).await.unwrap();
    assert_eq!(meta.location, path);
    assert_eq!(meta.size, body.len() as u64);
}

#[tokio::test]
async fn delete_removes_object() {
    let store = memory_store();
    let path = Path::from("blobs/bye");

    store.put(&path, Bytes::from_static(b"x")).await.unwrap();
    store.delete(&path).await.unwrap();

    let err = store
        .get_with_etag(&path)
        .await
        .expect_err("deleted object must not be readable");
    assert!(
        matches!(err, StorageError::NotFound { .. }),
        "expected NotFound, got {err:?}"
    );
}

// --- BucketIdentity ---

#[test]
fn bucket_identity_equal_across_case_and_trailing_slash() {
    // The same bucket written five different ways — host case,
    // container case, trailing slashes — must produce equal
    // identities. This is what makes same-bucket detection work
    // across `s3://My-Bucket` vs `crab://my-bucket/` vs
    // `S3://MY-BUCKET/`.
    let canonical = BucketIdentity::new(StorageProviderKind::S3, "my-bucket", "my-bucket");
    let variants = [
        BucketIdentity::new(StorageProviderKind::S3, "My-Bucket", "my-bucket"),
        BucketIdentity::new(StorageProviderKind::S3, "my-bucket/", "my-bucket"),
        BucketIdentity::new(StorageProviderKind::S3, "my-bucket", "MY-BUCKET/"),
        BucketIdentity::new(StorageProviderKind::S3, "MY-BUCKET/", "My-Bucket/"),
    ];
    for v in &variants {
        assert_eq!(&canonical, v, "expected equality for variant {v:?}");
    }
}

#[test]
fn bucket_identity_differs_across_clouds_for_same_name() {
    // A bucket literally named `foo` exists in every cloud. Same-
    // bucket detection must never cross clouds, so the cloud field
    // has to participate in equality.
    let s3 = BucketIdentity::new(StorageProviderKind::S3, "foo", "foo");
    let gcs = BucketIdentity::new(StorageProviderKind::Gcs, "foo", "foo");
    let azure = BucketIdentity::new(StorageProviderKind::Azure, "foo", "foo");
    let local = BucketIdentity::new(StorageProviderKind::Local, "foo", "foo");

    assert_ne!(s3, gcs);
    assert_ne!(s3, azure);
    assert_ne!(s3, local);
    assert_ne!(gcs, azure);
    assert_ne!(gcs, local);
    assert_ne!(azure, local);
}

#[test]
fn bucket_identity_hash_dedups_in_set() {
    // Hash stability under normalization: a HashSet must collapse
    // case/slash variants into a single entry, and treat different
    // clouds as distinct.
    use std::collections::HashSet;

    let mut set: HashSet<BucketIdentity> = HashSet::new();
    set.insert(BucketIdentity::new(
        StorageProviderKind::S3,
        "my-bucket",
        "my-bucket",
    ));
    set.insert(BucketIdentity::new(
        StorageProviderKind::S3,
        "MY-BUCKET",
        "my-bucket",
    ));
    set.insert(BucketIdentity::new(
        StorageProviderKind::S3,
        "my-bucket/",
        "MY-BUCKET",
    ));
    // Cross-cloud twin must NOT dedup.
    set.insert(BucketIdentity::new(
        StorageProviderKind::Gcs,
        "my-bucket",
        "my-bucket",
    ));

    assert_eq!(set.len(), 2, "expected 2 unique identities, got {set:?}");
}

#[test]
fn store_bucket_identity_defaults_to_local_unset() {
    // Test constructors don't set an identity; callers that care
    // get the sentinel Local identity, not a surprise S3 value.
    let store = memory_store();
    assert_eq!(store.bucket_identity(), BucketIdentity::local_unset());
}

#[test]
fn store_with_bucket_identity_is_preserved() {
    // Builder-set identity survives through the fluent chain so
    // provider construction can attach identity and callers read
    // it back unchanged.
    let identity = BucketIdentity::new(StorageProviderKind::S3, "my-bucket", "my-bucket");
    let store = memory_store().with_bucket_identity(identity.clone());
    assert_eq!(store.bucket_identity(), identity);
}

#[tokio::test]
async fn signed_url_without_signer_returns_unsupported_internal() {
    // Stores built without `with_signer` (every path except S3
    // provider construction) must fail `signed_url` with a
    // descriptive `Internal("presign unsupported...")` so the SDK
    // layer can map it into `Error::UrlUnsupported`. The exact
    // message is not load-bearing but the marker substring is —
    // the SDK matches on it.
    let store = memory_store();
    let path = Path::from("objects/artifact.bin");
    let err = store
        .signed_url(&path, std::time::Duration::from_secs(60))
        .await
        .expect_err("memory store cannot presign — must error");
    match err {
        StorageError::Internal(msg) => assert!(
            msg.contains("presign unsupported"),
            "expected 'presign unsupported' marker, got {msg:?}"
        ),
        other => panic!("expected Internal, got {other:?}"),
    }
}
