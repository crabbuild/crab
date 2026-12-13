use super::*;
use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::body::to_bytes;
use crab_xet::xorb::format::Chunk;
use object_store::memory::InMemory;
use object_store::{ObjectStore, ObjectStoreExt};

use crate::auth::{AuthPolicy, PolicyRule};
use crate::cache_store::CacheStore;
use crate::chunk_index::ChunkIndex;
use crate::config::{AuthConfig, CacheServerConfig};
use crate::db::{CACHE_DB_FILE, CacheDb};
use crate::metrics::CacheMetrics;
use crate::origin_client::OriginClient;
use crab_xet::hash::compute_data_hash;
use crab_xet::xorb::builder::{RunId, XorbBuilder};

struct TestDedupState {
    state: AppState,
    _tempdir: tempfile::TempDir,
}

struct DedupXorbFixture {
    chunk_hash: [u8; 32],
    xorb_hash_hex: String,
    bytes: Bytes,
    location: ChunkLocation,
}

fn hex_hash(byte: char) -> String {
    byte.to_string().repeat(64)
}

fn global_path(kind: &str, hash: &str) -> String {
    format!(".crab/{kind}/{}/{hash}", &hash[..2])
}

fn test_dedup_state() -> TestDedupState {
    test_dedup_state_with_origin(Arc::new(InMemory::new()))
}

fn test_dedup_state_with_origin(origin: Arc<dyn ObjectStore>) -> TestDedupState {
    let tempdir = tempfile::tempdir().unwrap();
    let cache_root = tempdir.path().join("cache");
    let db = CacheDb::open_or_create(&cache_root.join(CACHE_DB_FILE)).unwrap();
    let cache_store = Arc::new(
        CacheStore::open(cache_root.clone(), 1_073_741_824, db.connect().unwrap()).unwrap(),
    );
    let chunk_index = ChunkIndex::open(db.connect().unwrap()).unwrap();

    let psk_hash = blake3::hash(b"dedup-test-key");
    let config = CacheServerConfig {
        listen_addr: "127.0.0.1:0".parse().unwrap(),
        tls: None,
        auth: AuthConfig::Psk {
            key_hash: *psk_hash.as_bytes(),
        },
        origin_url: "memory://".to_string(),
        cache_root,
        max_cache_bytes: 1_073_741_824,
        dedup_scope: DedupScope::All,
        drain_timeout: Duration::from_secs(1),
        mutable_path_mode: MutablePathMode::Strict,
        high_water_ratio: 0.95,
        low_water_ratio: 0.90,
        policy_path: None,
    };

    TestDedupState {
        state: AppState {
            cache_store,
            chunk_index,
            origin: OriginClient::from_store(origin),
            config,
            metrics: CacheMetrics::stub(),
            policy: None,
            evictor_notify: Arc::new(tokio::sync::Notify::new()),
            origin_healthy: AtomicBool::new(true),
            origin_health_checked_at: tokio::sync::Mutex::new(tokio::time::Instant::now()),
            cache_miss_locks: std::sync::Mutex::new(HashMap::new()),
            push_warming_body_permits: tokio::sync::Semaphore::new(8),
            dedup_index_rebuild: DedupIndexRebuildStats {
                status: "not_run".to_string(),
                entries: 0,
                error: None,
            },
            dedup_last_ingestion_error: tokio::sync::RwLock::new(None),
        },
        _tempdir: tempdir,
    }
}

fn dedup_xorb_fixture() -> DedupXorbFixture {
    let chunk = Chunk::new(Bytes::from_static(b"cache service dedup proof"));
    let mut builder = XorbBuilder::new();
    builder.push(&chunk, RunId(0)).unwrap();
    let mut xorbs = builder.finalize().unwrap();
    let xorb = xorbs.pop().unwrap();
    let placement = xorb.placements[0].clone();

    DedupXorbFixture {
        chunk_hash: chunk.hash.into(),
        xorb_hash_hex: xorb.hash.hex(),
        bytes: xorb.bytes,
        location: ChunkLocation {
            xorb_hash: xorb.hash.into(),
            chunk_index: placement.chunk_index,
            length: placement.uncompressed_size,
        },
    }
}

fn cached_xorb_key(fixture: &DedupXorbFixture) -> ServerObjectKey {
    ServerObjectKey {
        bucket: String::new(),
        repo_path: ".crab".to_string(),
        object_type: ObjectType::Xorb,
        hash: fixture.xorb_hash_hex.clone(),
    }
}

fn test_identity() -> ClientIdentity {
    ClientIdentity {
        principal: "test-client".to_string(),
    }
}

#[tokio::test]
async fn cancelled_cache_miss_fill_releases_registration() {
    let TestDedupState { state, _tempdir } = test_dedup_state();
    let state = Arc::new(state);
    let key = cache_miss_lock_key(&ServerObjectKey {
        bucket: String::new(),
        repo_path: ".crab".to_owned(),
        object_type: ObjectType::Pack,
        hash: hex_hash('a'),
    });
    let state_for_fill = Arc::clone(&state);

    let result = tokio::time::timeout(Duration::from_millis(10), async move {
        let (registration, joined_existing_fill, inflight_misses) =
            CacheMissRegistration::new(&state_for_fill, key);
        assert!(!joined_existing_fill);
        assert_eq!(inflight_misses, 1);
        let _guard = registration.entry.lock.lock().await;
        std::future::pending::<()>().await;
    })
    .await;

    assert!(result.is_err());
    assert_eq!(cache_miss_lock_count(&state), 0);
    assert_eq!(state.metrics.snapshot().inflight_misses, 0);
}

#[test]
fn cache_miss_waiter_release_keeps_active_fill_registered() {
    let TestDedupState { state, _tempdir } = test_dedup_state();
    let key = cache_miss_lock_key(&ServerObjectKey {
        bucket: String::new(),
        repo_path: ".crab".to_owned(),
        object_type: ObjectType::Pack,
        hash: hex_hash('b'),
    });

    let (first, first_joined, _) = CacheMissRegistration::new(&state, key.clone());
    let (second, second_joined, _) = CacheMissRegistration::new(&state, key);
    assert!(!first_joined);
    assert!(second_joined);
    assert_eq!(cache_miss_lock_count(&state), 1);

    drop(second);
    assert_eq!(cache_miss_lock_count(&state), 1);
    drop(first);
    assert_eq!(cache_miss_lock_count(&state), 0);
}

fn read_policy_for(repos: &[&str]) -> AuthPolicy {
    AuthPolicy {
        rules: vec![PolicyRule {
            principal: "test-client".to_string(),
            repos: repos.iter().map(|repo| (*repo).to_string()).collect(),
            actions: vec!["read".to_string()],
        }],
    }
}

#[test]
fn dedup_response_marks_index_hit_unknown_when_xorb_not_cached() {
    let fixture = dedup_xorb_fixture();
    let test = test_dedup_state();
    let result = DedupResult {
        known: vec![(0, fixture.location)],
        unknown: Vec::new(),
    };

    let response = build_verified_dedup_response(&test.state, &[fixture.chunk_hash], result);

    assert!(response.known.is_empty());
    assert_eq!(response.unknown, vec![0]);
}

#[test]
fn dedup_response_verifies_cached_xorb_before_known() {
    let fixture = dedup_xorb_fixture();
    let test = test_dedup_state();
    test.state
        .cache_store
        .put_unverified(&cached_xorb_key(&fixture), fixture.bytes.clone())
        .unwrap();
    let result = DedupResult {
        known: vec![(0, fixture.location)],
        unknown: Vec::new(),
    };

    let response = build_verified_dedup_response(&test.state, &[fixture.chunk_hash], result);

    assert!(response.unknown.is_empty());
    assert_eq!(response.known.len(), 1);
    let known = &response.known[0];
    assert_eq!(known.index, 0);
    assert_eq!(known.xorb_hash, fixture.xorb_hash_hex);
    assert_eq!(known.chunk_index, 0);
    assert_eq!(known.length, b"cache service dedup proof".len() as u32);
    assert!(known.cache_verified);
}

#[test]
fn dedup_response_marks_mismatched_cached_xorb_unknown() {
    let fixture = dedup_xorb_fixture();
    let test = test_dedup_state();
    test.state
        .cache_store
        .put_unverified(&cached_xorb_key(&fixture), fixture.bytes.clone())
        .unwrap();
    let mut location = fixture.location;
    location.length += 1;
    let result = DedupResult {
        known: vec![(0, location)],
        unknown: Vec::new(),
    };

    let response = build_verified_dedup_response(&test.state, &[fixture.chunk_hash], result);

    assert!(response.known.is_empty());
    assert_eq!(response.unknown, vec![0]);
}

#[tokio::test]
async fn head_object_reports_cache_hit_without_origin_body() {
    let fixture = dedup_xorb_fixture();
    let TestDedupState { state, _tempdir } = test_dedup_state();
    let key = cached_xorb_key(&fixture);
    state
        .cache_store
        .put_unverified(&key, fixture.bytes.clone())
        .unwrap();
    let path = global_path("xorbs", &fixture.xorb_hash_hex);
    let state = Arc::new(state);

    let response = head_object(
        State(Arc::clone(&state)),
        Path(path),
        axum::Extension(test_identity()),
    )
    .await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(CACHE_STATUS_HEADER).unwrap(),
        CACHE_HIT
    );
    assert_eq!(
        response.headers().get(header::CONTENT_LENGTH).unwrap(),
        fixture.bytes.len().to_string().as_str()
    );
    assert_eq!(
        response.headers().get(header::ETAG).unwrap(),
        format!("\"{}\"", fixture.xorb_hash_hex).as_str()
    );
    assert_eq!(state.metrics.snapshot().cache_hits, 1);
    assert_eq!(state.metrics.snapshot().cache_misses, 0);
    assert_eq!(state.metrics.snapshot().origin_head_requests, 0);
}

#[tokio::test]
async fn head_object_reports_cache_miss_from_origin_metadata() {
    let fixture = dedup_xorb_fixture();
    let origin = Arc::new(InMemory::new());
    let path = global_path("xorbs", &fixture.xorb_hash_hex);
    origin
        .put(
            &ObjectPath::from(path.clone()),
            fixture.bytes.clone().into(),
        )
        .await
        .unwrap();
    let TestDedupState { state, _tempdir } = test_dedup_state_with_origin(origin);
    let state = Arc::new(state);

    let response = head_object(
        State(Arc::clone(&state)),
        Path(path),
        axum::Extension(test_identity()),
    )
    .await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(CACHE_STATUS_HEADER).unwrap(),
        CACHE_MISS
    );
    assert_eq!(
        response.headers().get(header::CONTENT_LENGTH).unwrap(),
        fixture.bytes.len().to_string().as_str()
    );
    assert_eq!(state.metrics.snapshot().cache_hits, 0);
    assert_eq!(state.metrics.snapshot().cache_misses, 1);
    assert_eq!(state.metrics.snapshot().origin_head_requests, 1);
    assert_eq!(
        state
            .metrics
            .snapshot()
            .by_object_type
            .xorb
            .origin_head_requests,
        1
    );
}

#[tokio::test]
async fn mutable_origin_response_does_not_poll_body_before_client_consumes_it() {
    let TestDedupState { state, _tempdir } = test_dedup_state();
    let state = Arc::new(state);
    let origin = InMemory::new();
    let path = ObjectPath::from("refs/heads/main");
    let data = Bytes::from_static(b"streamed mutable object");
    origin.put(&path, data.clone().into()).await.unwrap();
    let mut get_result = origin.get(&path).await.unwrap();
    let body_polled = Arc::new(AtomicBool::new(false));
    let body_polled_for_stream = Arc::clone(&body_polled);
    get_result.payload = object_store::GetResultPayload::Stream(
        futures_util::stream::once(async move {
            body_polled_for_stream.store(true, Ordering::Relaxed);
            Ok::<_, object_store::Error>(data)
        })
        .boxed(),
    );

    let response = build_mutable_origin_response(get_result, Arc::clone(&state));

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(header::CONTENT_LENGTH).unwrap(),
        b"streamed mutable object".len().to_string().as_str()
    );
    assert!(!body_polled.load(Ordering::Relaxed));
    assert_eq!(state.metrics.snapshot().mutable_proxy_bytes, 0);

    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();

    assert_eq!(body.as_ref(), b"streamed mutable object");
    assert!(body_polled.load(Ordering::Relaxed));
    assert_eq!(
        state.metrics.snapshot().mutable_proxy_bytes,
        b"streamed mutable object".len() as u64
    );
}

#[tokio::test]
async fn transparent_mutable_get_proxies_after_repo_policy_allows() {
    let origin = Arc::new(InMemory::new());
    origin
        .put(
            &ObjectPath::from("org/repo/manifest"),
            Bytes::from_static(b"manifest bytes").into(),
        )
        .await
        .unwrap();
    let TestDedupState {
        mut state,
        _tempdir,
    } = test_dedup_state_with_origin(origin);
    state.config.mutable_path_mode = MutablePathMode::Transparent;
    state.policy = Some(read_policy_for(&["org/repo"]));
    let state = Arc::new(state);

    let response = read_object(
        State(Arc::clone(&state)),
        Path("org/repo/manifest".to_string()),
        HeaderMap::new(),
        axum::Extension(test_identity()),
    )
    .await;

    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(body.as_ref(), b"manifest bytes");
    assert_eq!(state.metrics.snapshot().mutable_proxy_gets, 1);
}

#[tokio::test]
async fn transparent_mutable_get_enforces_repo_policy_before_origin_proxy() {
    let origin = Arc::new(InMemory::new());
    origin
        .put(
            &ObjectPath::from("org/private/manifest"),
            Bytes::from_static(b"secret manifest").into(),
        )
        .await
        .unwrap();
    let TestDedupState {
        mut state,
        _tempdir,
    } = test_dedup_state_with_origin(origin);
    state.config.mutable_path_mode = MutablePathMode::Transparent;
    state.policy = Some(read_policy_for(&["org/allowed"]));
    let state = Arc::new(state);

    let response = read_object(
        State(Arc::clone(&state)),
        Path("org/private/manifest".to_string()),
        HeaderMap::new(),
        axum::Extension(test_identity()),
    )
    .await;

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(state.metrics.snapshot().mutable_proxy_gets, 0);
    assert_eq!(state.metrics.snapshot().mutable_proxy_bytes, 0);
}

#[tokio::test]
async fn transparent_mutable_head_enforces_repo_policy_before_origin_proxy() {
    let origin = Arc::new(InMemory::new());
    origin
        .put(
            &ObjectPath::from("org/private/manifest"),
            Bytes::from_static(b"secret manifest").into(),
        )
        .await
        .unwrap();
    let TestDedupState {
        mut state,
        _tempdir,
    } = test_dedup_state_with_origin(origin);
    state.config.mutable_path_mode = MutablePathMode::Transparent;
    state.policy = Some(read_policy_for(&["org/allowed"]));
    let state = Arc::new(state);

    let response = head_object(
        State(Arc::clone(&state)),
        Path("org/private/manifest".to_string()),
        axum::Extension(test_identity()),
    )
    .await;

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(state.metrics.snapshot().mutable_proxy_heads, 0);
}

#[tokio::test]
async fn transparent_mutable_get_rejects_policy_path_without_repo_scope() {
    let TestDedupState {
        mut state,
        _tempdir,
    } = test_dedup_state();
    state.config.mutable_path_mode = MutablePathMode::Transparent;
    state.policy = Some(read_policy_for(&["*"]));
    let state = Arc::new(state);

    let response = read_object(
        State(Arc::clone(&state)),
        Path("opaque-control-object".to_string()),
        HeaderMap::new(),
        axum::Extension(test_identity()),
    )
    .await;

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(state.metrics.snapshot().mutable_proxy_gets, 0);
}

#[tokio::test]
async fn read_object_rejects_malformed_range_before_cache_or_origin() {
    let fixture = dedup_xorb_fixture();
    let TestDedupState { state, _tempdir } = test_dedup_state();
    let mut headers = HeaderMap::new();
    headers.insert(header::RANGE, "bytes=abc-def".parse().unwrap());
    let state = Arc::new(state);

    let response = read_object(
        State(Arc::clone(&state)),
        Path(global_path("xorbs", &fixture.xorb_hash_hex)),
        headers,
        axum::Extension(test_identity()),
    )
    .await;

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(response.headers().get(CACHE_STATUS_HEADER).is_none());
    assert_eq!(state.metrics.snapshot().cache_hits, 0);
    assert_eq!(state.metrics.snapshot().cache_misses, 0);
    assert_eq!(state.metrics.snapshot().origin_fetches, 0);
}

#[tokio::test]
async fn read_object_clips_range_end_past_cached_object_size() {
    let fixture = dedup_xorb_fixture();
    let TestDedupState { state, _tempdir } = test_dedup_state();
    let key = cached_xorb_key(&fixture);
    state
        .cache_store
        .put_unverified(&key, fixture.bytes.clone())
        .unwrap();
    let start = 5usize;
    let requested_last = fixture.bytes.len() + 99;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::RANGE,
        format!("bytes={start}-{requested_last}").parse().unwrap(),
    );
    let state = Arc::new(state);

    let response = read_object(
        State(Arc::clone(&state)),
        Path(global_path("xorbs", &fixture.xorb_hash_hex)),
        headers,
        axum::Extension(test_identity()),
    )
    .await;

    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        response.headers().get(header::CONTENT_RANGE).unwrap(),
        format!(
            "bytes {}-{}/{}",
            start,
            fixture.bytes.len() - 1,
            fixture.bytes.len()
        )
        .as_str()
    );
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(body, fixture.bytes.slice(start..fixture.bytes.len()));
    assert_eq!(state.metrics.snapshot().cache_hits, 1);
    assert_eq!(state.metrics.snapshot().origin_fetches, 0);
}

#[tokio::test]
async fn fetch_and_cache_data_streams_origin_fill_to_cached_file() {
    let fixture = dedup_xorb_fixture();
    let origin = Arc::new(InMemory::new());
    let object_path = global_path("xorbs", &fixture.xorb_hash_hex);
    origin
        .put(
            &ObjectPath::from(object_path.clone()),
            fixture.bytes.clone().into(),
        )
        .await
        .unwrap();
    let TestDedupState { state, _tempdir } = test_dedup_state_with_origin(origin);
    let key = cached_xorb_key(&fixture);

    let fetched = match fetch_and_cache_data(
        &state,
        &key,
        &object_path,
        &fixture.xorb_hash_hex,
        Instant::now(),
    )
    .await
    {
        Ok(fetched) => fetched,
        Err(response) => panic!("origin fill failed with HTTP {}", response.status()),
    };

    assert_eq!(fetched.cache_status, CACHE_MISS);
    let CachedFetchBody::CachedFile { path, size } = fetched.body else {
        panic!("cold origin fill should return a committed cache file");
    };
    assert_eq!(size, fixture.bytes.len() as u64);
    assert_eq!(
        Bytes::from(tokio::fs::read(&path).await.unwrap()),
        fixture.bytes
    );

    let body = CachedFetchBody::CachedFile { path, size };
    let (slice, returned_range, total_size) =
        match slice_cached_fetch_body(&body, &(5..500)).await.unwrap() {
            Some(slice) => slice,
            None => panic!("cached file range should be satisfiable"),
        };
    assert_eq!(slice, fixture.bytes.slice(5..fixture.bytes.len()));
    assert_eq!(returned_range, 5..fixture.bytes.len() as u64);
    assert_eq!(total_size, fixture.bytes.len() as u64);
}

#[tokio::test]
async fn fetch_and_cache_data_keeps_pack_origin_fill_file_backed() {
    let body = Bytes::from_static(b"pack origin fill remains file backed");
    let object_path = "org/repo/packs/pack-pack-fill.pack";
    let origin = Arc::new(InMemory::new());
    origin
        .put(&ObjectPath::from(object_path), body.clone().into())
        .await
        .unwrap();
    let TestDedupState { state, _tempdir } = test_dedup_state_with_origin(origin);
    let key = ServerObjectKey {
        bucket: String::new(),
        repo_path: "org/repo".to_string(),
        object_type: ObjectType::Pack,
        hash: "pack-fill".to_string(),
    };

    let fetched = fetch_and_cache_data(&state, &key, object_path, "pack-fill", Instant::now())
        .await
        .unwrap();
    let CachedFetchBody::OpenFile { file, size } = fetched.body else {
        panic!("cold pack fill should return an open cache file");
    };
    assert_eq!(size, body.len() as u64);
    let fetched_body = CachedFetchBody::OpenFile { file, size };

    let (slice, returned_range, total_size) = slice_cached_fetch_body(&fetched_body, &(5..500))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(slice, body.slice(5..body.len()));
    assert_eq!(returned_range, 5..body.len() as u64);
    assert_eq!(total_size, body.len() as u64);
}

#[tokio::test]
async fn cancelled_staged_commit_removes_its_queued_temp_file() {
    let TestDedupState { state, _tempdir } = test_dedup_state();
    let store = Arc::clone(&state.cache_store);
    let (entered, entering) = tokio::sync::oneshot::channel();
    let (release, released) = std::sync::mpsc::channel();
    let occupied = tokio::spawn(async move {
        store
            .run_mutation(move |_| {
                entered.send(()).unwrap();
                released.recv_timeout(Duration::from_secs(3)).unwrap();
                Ok(())
            })
            .await
    });
    entering.await.unwrap();
    let key = ServerObjectKey {
        bucket: String::new(),
        repo_path: "org/repo".into(),
        object_type: ObjectType::Pack,
        hash: "queued-pack".into(),
    };
    let temp_path = state.cache_store.create_temp_object_path(&key).unwrap();
    let path = temp_path.to_path_buf();
    std::fs::write(&path, b"queued bytes").unwrap();
    let staged = FileBackedBody {
        temp_path,
        size: 12,
        data_hash: None,
    };
    let mut commit = Box::pin(commit_staged_object(&state, &key, staged));
    assert!(futures_util::poll!(&mut commit).is_pending());
    drop(commit);
    release.send(()).unwrap();
    occupied.await.unwrap().unwrap();
    state.cache_store.shutdown_mutations().await;
    assert!(
        !path.exists(),
        "cancelled queued commit leaked its staged file"
    );
    assert!(state.cache_store.get(&key).unwrap().is_none());
}

#[tokio::test]
async fn oversized_origin_commit_serves_staged_bytes_without_publication() {
    let TestDedupState {
        mut state,
        _tempdir,
    } = test_dedup_state();
    let root = state.config.cache_root.clone();
    let db = CacheDb::open_or_create(&root.join(CACHE_DB_FILE)).unwrap();
    state.cache_store = Arc::new(CacheStore::open(root, 3, db.connect().unwrap()).unwrap());
    let key = ServerObjectKey {
        bucket: String::new(),
        repo_path: "org/repo".into(),
        object_type: ObjectType::Pack,
        hash: "oversized-pack".into(),
    };
    let temp_path = state.cache_store.create_temp_object_path(&key).unwrap();
    let path = temp_path.to_path_buf();
    std::fs::write(&path, b"payload").unwrap();
    let staged = FileBackedBody {
        temp_path,
        size: 7,
        data_hash: None,
    };
    let body = match commit_origin_fill_or_read_temp(&state, &key, staged, &key.hash).await {
        Ok(CachedFetchBody::Bytes(body)) => body,
        _ => panic!("oversized origin fill must preserve the staged response"),
    };
    assert_eq!(body.as_ref(), b"payload");
    assert!(!path.exists());
    assert_eq!(state.cache_store.current_bytes(), 0);
    assert!(state.cache_store.get(&key).unwrap().is_none());
}

#[tokio::test]
async fn recover_origin_fill_commit_failure_serves_staged_temp_body() {
    let TestDedupState { state, _tempdir } = test_dedup_state();
    let key = ServerObjectKey {
        bucket: String::new(),
        repo_path: "org/repo".to_string(),
        object_type: ObjectType::Pack,
        hash: "pack-recover".to_string(),
    };
    let body = b"staged origin fallback";
    let temp_path = state.cache_store.create_temp_object_path(&key).unwrap();
    let temp_file_path = temp_path.to_path_buf();
    tokio::fs::write(&temp_file_path, body).await.unwrap();

    let recovered = match recover_origin_fill_commit_failure(
        &state,
        &key,
        "pack-recover",
        CacheServiceError::DiskFull {
            reason: "test commit failure".to_string(),
        },
        TempPathCommitRecovery::TempPath(temp_path),
    )
    .await
    {
        Ok(recovered) => recovered,
        Err(response) => {
            panic!(
                "staged origin fallback failed with HTTP {}",
                response.status()
            )
        }
    };

    let CachedFetchBody::Bytes(data) = recovered else {
        panic!("staged temp file should be served as bytes");
    };
    assert_eq!(data.as_ref(), body);
    assert!(!temp_file_path.exists());
}

#[tokio::test]
async fn stream_chunks_to_temp_limits_only_when_configured() {
    let TestDedupState { state, _tempdir } = test_dedup_state();
    let key = ServerObjectKey {
        bucket: String::new(),
        repo_path: "org/repo".to_string(),
        object_type: ObjectType::Pack,
        hash: "pack-limit".to_string(),
    };
    let map_error = |error: Infallible| match error {};

    let limited = stream_chunks_to_temp(
        &state.cache_store,
        &key,
        futures_util::stream::iter([Ok::<_, Infallible>(Bytes::from_static(b"abcd"))]),
        Some(3),
        map_error,
    )
    .await;

    let response = match limited {
        Ok(_) => panic!("configured limit should reject oversized stream"),
        Err(response) => response,
    };
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);

    let staged = stream_chunks_to_temp(
        &state.cache_store,
        &key,
        futures_util::stream::iter([Ok::<_, Infallible>(Bytes::from_static(b"abcd"))]),
        None,
        map_error,
    )
    .await
    .expect("uncapped origin fill stream should be staged");

    assert_eq!(staged.size, 4);
    assert_eq!(
        tokio::fs::read(staged.temp_path.as_ref() as &FsPath)
            .await
            .unwrap(),
        b"abcd"
    );
}

#[tokio::test]
async fn stream_push_warming_shard_body_computes_data_hash() {
    let TestDedupState { state, _tempdir } = test_dedup_state();
    let body = Bytes::from_static(b"streamed shard bytes");
    let key = ServerObjectKey {
        bucket: String::new(),
        repo_path: ".crab".to_string(),
        object_type: ObjectType::Shard,
        hash: compute_data_hash(&body).hex(),
    };

    let staged =
        match stream_push_warming_body_to_temp(&state.cache_store, &key, Body::from(body)).await {
            Ok(staged) => staged,
            Err(response) => {
                panic!(
                    "streaming shard body failed with HTTP {}",
                    response.status()
                )
            }
        };

    assert_eq!(staged.size, b"streamed shard bytes".len() as u64);
    assert_eq!(
        staged.data_hash,
        Some(compute_data_hash(&Bytes::from_static(
            b"streamed shard bytes"
        )))
    );
    assert_eq!(
        Bytes::from(
            tokio::fs::read(staged.temp_path.as_ref() as &std::path::Path)
                .await
                .unwrap()
        ),
        Bytes::from_static(b"streamed shard bytes")
    );
}

#[tokio::test]
async fn stream_push_warming_pack_body_skips_data_hash() {
    let TestDedupState { state, _tempdir } = test_dedup_state();
    let body = Bytes::from_static(b"pack bytes");
    let key = ServerObjectKey {
        bucket: String::new(),
        repo_path: "org/repo".to_string(),
        object_type: ObjectType::Pack,
        hash: "pack-stream".to_string(),
    };

    let staged =
        match stream_push_warming_body_to_temp(&state.cache_store, &key, Body::from(body)).await {
            Ok(staged) => staged,
            Err(response) => {
                panic!("streaming pack body failed with HTTP {}", response.status())
            }
        };

    assert_eq!(staged.size, b"pack bytes".len() as u64);
    assert_eq!(staged.data_hash, None);
}

#[tokio::test]
async fn write_object_streams_xorb_body_and_commits_cache_entry() {
    let fixture = dedup_xorb_fixture();
    let TestDedupState { state, _tempdir } = test_dedup_state();
    let key = cached_xorb_key(&fixture);
    let state = Arc::new(state);

    let response = write_object(
        State(Arc::clone(&state)),
        Path(global_path("xorbs", &fixture.xorb_hash_hex)),
        axum::Extension(test_identity()),
        Body::from(fixture.bytes.clone()),
    )
    .await;

    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(state.cache_store.get(&key).unwrap().unwrap(), fixture.bytes);
    assert_eq!(
        state
            .metrics
            .snapshot()
            .by_object_type
            .xorb
            .push_warming_writes,
        1
    );
}

#[tokio::test]
async fn write_object_rejects_corrupt_streamed_xorb_body() {
    let fixture = dedup_xorb_fixture();
    let TestDedupState { state, _tempdir } = test_dedup_state();
    let key = cached_xorb_key(&fixture);
    let mut corrupt = fixture.bytes.to_vec();
    corrupt[0] ^= 0xFF;
    let state = Arc::new(state);

    let response = write_object(
        State(Arc::clone(&state)),
        Path(global_path("xorbs", &fixture.xorb_hash_hex)),
        axum::Extension(test_identity()),
        Body::from(Bytes::from(corrupt)),
    )
    .await;

    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert!(state.cache_store.get(&key).unwrap().is_none());
    assert_eq!(
        state
            .metrics
            .snapshot()
            .by_object_type
            .xorb
            .push_warming_writes,
        0
    );
}

#[tokio::test]
async fn write_object_rejects_corrupt_ref_transaction_body() {
    let valid = Bytes::from_static(br#"{"version":1,"edits":[]}"#);
    let hash = blake3::hash(&valid);
    let path = format!("org/repo/refs/journal/transactions/{}.json", hash.to_hex());
    let key = ServerObjectKey {
        bucket: String::new(),
        repo_path: "org/repo".to_string(),
        object_type: ObjectType::RefTransaction,
        hash: hash.to_hex().to_string(),
    };
    let TestDedupState { state, _tempdir } = test_dedup_state();
    let state = Arc::new(state);

    let response = write_object(
        State(Arc::clone(&state)),
        Path(path),
        axum::Extension(test_identity()),
        Body::from(Bytes::from_static(b"corrupt transaction")),
    )
    .await;

    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert!(state.cache_store.get(&key).unwrap().is_none());
}

#[tokio::test]
async fn write_object_waits_for_body_permit_before_polling_body() {
    let TestDedupState {
        mut state,
        _tempdir,
    } = test_dedup_state();
    state.push_warming_body_permits = tokio::sync::Semaphore::new(1);
    let state = Arc::new(state);
    let held_permit = state.push_warming_body_permits.acquire().await.unwrap();
    let body_polled = Arc::new(AtomicBool::new(false));
    let body_polled_for_stream = Arc::clone(&body_polled);
    let body = Body::from_stream(futures_util::stream::once(async move {
        body_polled_for_stream.store(true, Ordering::Relaxed);
        Ok::<_, Infallible>(Bytes::from_static(b"permit-bounded body"))
    }));

    let response = write_object(
        State(Arc::clone(&state)),
        Path("org/repo/packs/pack-permit.pack".to_string()),
        axum::Extension(test_identity()),
        body,
    );
    tokio::pin!(response);

    tokio::select! {
        response = &mut response => {
            panic!("write completed before body permit was released: {}", response.status());
        }
        _ = tokio::time::sleep(Duration::from_millis(25)) => {}
    }
    assert!(!body_polled.load(Ordering::Relaxed));

    drop(held_permit);
    let response = response.await;

    assert_eq!(response.status(), StatusCode::CREATED);
    assert!(body_polled.load(Ordering::Relaxed));
}

#[test]
fn reject_xet_xorb_path() {
    let hash_hex = hex_hash('a');
    assert!(parse_object_path(&format!("org/repo/xet/xorbs/{hash_hex}")).is_none());
}

#[test]
fn reject_single_segment_xet_xorb_path() {
    let hash_hex = hex_hash('a');
    assert!(parse_object_path(&format!("repo/xet/xorbs/{hash_hex}")).is_none());
}

#[test]
fn parse_global_crab_shard_path() {
    let hash_hex = hex_hash('b');
    let (bucket, repo, ot, hash) = parse_object_path(&global_path("shards", &hash_hex)).unwrap();
    assert_eq!(bucket, "");
    assert_eq!(repo, ".crab");
    assert_eq!(ot, ObjectType::Shard);
    assert_eq!(hash, hash_hex);
}

#[test]
fn parse_global_crab_xorb_path() {
    let hash_hex = hex_hash('c');
    let (bucket, repo, ot, hash) = parse_object_path(&global_path("xorbs", &hash_hex)).unwrap();
    assert_eq!(bucket, "");
    assert_eq!(repo, ".crab");
    assert_eq!(ot, ObjectType::Xorb);
    assert_eq!(hash, hash_hex);
}

#[test]
fn reject_xet_shard_path() {
    let hash_hex = hex_hash('d');
    assert!(parse_object_path(&format!("b/org/repo/xet/shards/{hash_hex}")).is_none());
}

#[test]
fn reject_xet_file_index_path() {
    let hash_hex = hex_hash('e');
    assert!(parse_object_path(&format!("b/org/repo/xet/file-index/{hash_hex}")).is_none());
}

#[test]
fn parse_pack_path() {
    let (bucket, repo, ot, hash) = parse_object_path("org/repo/packs/pack-abc.pack").unwrap();
    assert_eq!(bucket, "");
    assert_eq!(repo, "org/repo");
    assert_eq!(ot, ObjectType::Pack);
    assert_eq!(hash, "pack-abc");
}

#[test]
fn parse_pack_index_path() {
    let (bucket, repo, ot, hash) = parse_object_path("org/repo/packs/pack-abc.idx").unwrap();
    assert_eq!(bucket, "");
    assert_eq!(repo, "org/repo");
    assert_eq!(ot, ObjectType::PackIndex);
    assert_eq!(hash, "pack-abc");
}

#[test]
fn parse_ref_transaction_path() {
    let hash = hex_hash('d');
    let path = format!("org/repo/refs/journal/transactions/{hash}.json");
    let (bucket, repo, object_type, identity) = parse_object_path(&path).unwrap();
    assert_eq!(bucket, "");
    assert_eq!(repo, "org/repo");
    assert_eq!(object_type, ObjectType::RefTransaction);
    assert_eq!(identity, hash);
}

#[test]
fn parse_generated_pack_paths_use_distinct_cache_identities() {
    let hash = hex_hash('c');
    let artifact = format!("org/repo/generated-packs/v1/artifacts/cc/{hash}.pack");
    let request = format!("org/repo/generated-packs/v1/requests/cc/{hash}.json");
    let (_, artifact_repo, artifact_type, artifact_id) =
        parse_object_path(&artifact).expect("generated pack artifact");
    let (_, request_repo, request_type, request_id) =
        parse_object_path(&request).expect("generated pack request");

    assert_eq!(artifact_repo, "org/repo");
    assert_eq!(request_repo, "org/repo");
    assert_eq!(artifact_type, ObjectType::Pack);
    assert_eq!(request_type, ObjectType::Pack);
    assert_ne!(artifact_id, request_id);
}

#[test]
fn parse_file_index_sst_metadata_path() {
    let path = "org/repo/file_index_db/compacted/01KVK1S7EDDF30QW005R4TY0R4.sst";
    let (bucket, repo, ot, hash) = parse_object_path(path).unwrap();
    assert_eq!(bucket, "");
    assert_eq!(repo, "org/repo");
    assert_eq!(ot, ObjectType::Metadata);
    assert_eq!(hash, blake3::hash(path.as_bytes()).to_hex().to_string());
}

#[test]
fn parse_file_index_manifest_metadata_path() {
    let path = "org/repo/file_index_db/manifest/00000000000000000008.manifest";
    let (bucket, repo, ot, hash) = parse_object_path(path).unwrap();
    assert_eq!(bucket, "");
    assert_eq!(repo, "org/repo");
    assert_eq!(ot, ObjectType::Metadata);
    assert_eq!(hash, blake3::hash(path.as_bytes()).to_hex().to_string());
}

#[test]
fn parse_file_index_wal_metadata_path() {
    let path = "org/repo/file_index_db/wal/00000000000000000001.sst";
    let (bucket, repo, ot, hash) = parse_object_path(path).unwrap();
    assert_eq!(bucket, "");
    assert_eq!(repo, "org/repo");
    assert_eq!(ot, ObjectType::Metadata);
    assert_eq!(hash, blake3::hash(path.as_bytes()).to_hex().to_string());
}

#[test]
fn parse_file_index_compactions_metadata_path() {
    let path = "org/repo/file_index_db/compactions/00000000000000000001.compactions";
    let (bucket, repo, ot, hash) = parse_object_path(path).unwrap();
    assert_eq!(bucket, "");
    assert_eq!(repo, "org/repo");
    assert_eq!(ot, ObjectType::Metadata);
    assert_eq!(hash, blake3::hash(path.as_bytes()).to_hex().to_string());
}

#[test]
fn parse_chunk_index_metadata_path() {
    let path = ".crab/chunk_index_db/manifest/00000000000000000008.manifest";
    let (bucket, repo, ot, hash) = parse_object_path(path).unwrap();
    assert_eq!(bucket, "");
    assert_eq!(repo, ".crab");
    assert_eq!(ot, ObjectType::Metadata);
    assert_eq!(hash, blake3::hash(path.as_bytes()).to_hex().to_string());
}

#[test]
fn parse_invalid_path_returns_none() {
    assert!(parse_object_path("b/org/repo/refs/heads/main").is_none());
    assert!(parse_object_path("").is_none());
    assert!(parse_object_path("bucket-only").is_none());
    assert!(parse_object_path(".crab/shards/deadbeef").is_none());
    assert!(parse_object_path(&format!(".crab/file-index/{}", hex_hash('e'))).is_none());
    assert!(parse_object_path("b/org/repo/xet/xorbs/not-hex").is_none());
    assert!(parse_object_path("org/repo/packs/pack-abc.meta").is_none());
    assert!(parse_object_path("org/repo/packs/pack-abc").is_none());
    assert!(parse_object_path("org/repo/file_index_db/manifest/").is_none());
    assert!(parse_object_path(".crab/chunk_index_db/manifest/current").is_none());
}

#[test]
fn dedup_scope_matches_path_boundaries() {
    assert!(dedup_scope_error(&DedupScope::All, "any/repo").is_none());
    assert!(
        dedup_scope_error(
            &DedupScope::BucketPrefix("org/team".to_string()),
            "org/team/model"
        )
        .is_none()
    );
    assert!(
        dedup_scope_error(
            &DedupScope::Repos(vec!["org/repo".to_string()]),
            "org/repo/sub"
        )
        .is_none()
    );
    assert!(
        dedup_scope_error(
            &DedupScope::BucketPrefix("org/team".to_string()),
            "org/team2/model"
        )
        .is_some()
    );
    assert!(dedup_scope_error(&DedupScope::Repos(vec!["org/repo".to_string()]), "org").is_some());
}

#[test]
fn normalize_repo_path_rejects_empty_and_parent_segments() {
    assert_eq!(normalize_repo_path("/org/repo/").unwrap(), "org/repo");
    assert!(normalize_repo_path("").is_err());
    assert!(normalize_repo_path("org//repo").is_err());
    assert!(normalize_repo_path("org/../repo").is_err());
    assert!(normalize_repo_path("org/./repo").is_err());
}

#[test]
fn reject_leading_slash_xet_path() {
    let hash_hex = hex_hash('f');
    let result = parse_object_path(&format!("/b/org/repo/xet/xorbs/{hash_hex}"));
    assert!(result.is_none());
}

#[test]
fn reject_deep_xet_repo_path() {
    let hash_hex = hex_hash('1');
    assert!(parse_object_path(&format!("b/org/team/sub/repo/xet/xorbs/{hash_hex}")).is_none());
}

#[test]
fn range_header_parsing() {
    let mut headers = HeaderMap::new();
    headers.insert(header::RANGE, "bytes=0-99".parse().unwrap());
    let range = parse_range_header(&headers).unwrap().unwrap();
    assert_eq!(range, 0..100); // inclusive end → exclusive

    headers.insert(header::RANGE, "bytes=100-199".parse().unwrap());
    let range = parse_range_header(&headers).unwrap().unwrap();
    assert_eq!(range, 100..200);
}

#[test]
fn range_header_missing_returns_none() {
    let headers = HeaderMap::new();
    assert!(parse_range_header(&headers).unwrap().is_none());
}

#[test]
fn range_header_invalid_is_bad_request() {
    let mut headers = HeaderMap::new();
    headers.insert(header::RANGE, "bytes=abc-def".parse().unwrap());
    assert!(matches!(
        parse_range_header(&headers),
        Err(CacheServiceError::BadRequest { .. })
    ));

    headers.insert(header::RANGE, "items=0-10".parse().unwrap());
    assert!(matches!(
        parse_range_header(&headers),
        Err(CacheServiceError::BadRequest { .. })
    ));

    headers.insert(header::RANGE, "bytes=10-".parse().unwrap());
    assert!(matches!(
        parse_range_header(&headers),
        Err(CacheServiceError::BadRequest { .. })
    ));

    headers.insert(header::RANGE, "bytes=-10".parse().unwrap());
    assert!(matches!(
        parse_range_header(&headers),
        Err(CacheServiceError::BadRequest { .. })
    ));
}
