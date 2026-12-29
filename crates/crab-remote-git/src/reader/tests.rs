use crab_metadata::git_object_locator::{
    GitLocatorCoverage, GitObjectLocatorEntry, GitObjectLocatorWriter, GitPackLocatorRecord,
};
use object_store::memory::InMemory;

use super::*;

#[test]
fn delta_io_mapping_preserves_the_original_source() {
    let source = std::io::Error::new(std::io::ErrorKind::PermissionDenied, std::fmt::Error);
    let error = map_delta_error(
        delta::DeltaError::Io(source),
        gix_hash::ObjectId::empty_blob(gix_hash::Kind::Sha1),
    );
    assert!(
        matches!(error, Error::Storage(crab_storage::StorageError::Io { source })
        if source.kind() == std::io::ErrorKind::PermissionDenied
            && source.get_ref().is_some_and(|source| source.is::<std::fmt::Error>()))
    );
}

#[test]
fn rejects_reconstructed_bytes_with_wrong_object_id() {
    let error = verify_object(
        gix_hash::ObjectId::empty_blob(gix_hash::Kind::Sha1),
        gix_object::Kind::Blob,
        b"not empty",
    )
    .expect_err("object ID mismatch must fail");
    assert!(matches!(error, Error::ObjectIdMismatch { .. }));
}

async fn stored_pack_reader(
    runtime: Arc<RemoteGitRuntime>,
    namespace: &str,
) -> (RemoteGitReader, MerkleHash, Bytes) {
    let bytes = Bytes::from(b"0123456789abcdef".repeat(8192));
    let pack_id = MerkleHash::from_hex(blake3::hash(&bytes).to_hex().as_str()).unwrap();
    let store = Store::new(Arc::new(InMemory::new()));
    store
        .put(&repo_pack_path("repository", &pack_id), bytes.clone())
        .await
        .unwrap();
    let reader = RemoteGitReader::from_pinned(
        store,
        "repository",
        [GitPackInventoryEntry {
            pack_id,
            object_count: 1,
            pack_size: bytes.len() as u64,
        }],
        ReaderLimits::default(),
        runtime,
        RepositoryIdentity::new("provider", namespace, 1).unwrap(),
        1,
    )
    .unwrap();
    (reader, pack_id, bytes)
}

#[tokio::test]
async fn adjacent_pack_reads_reuse_bounded_source_bytes() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let (reader, pack_id, bytes) = stored_pack_reader(runtime.clone(), "repository").await;
    let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
    let cancellation = CancellationToken::new();
    let first = reader
        .read_pack_range(&pack_id, 12, 20, &budget, &cancellation, true)
        .await
        .unwrap();
    let second = reader
        .read_pack_range(&pack_id, 28, 36, &budget, &cancellation, true)
        .await
        .unwrap();
    runtime.shutdown().await;
    assert_eq!(
        (
            first,
            second,
            budget
                .usage()
                .await
                .amount(BudgetDimension::StorageRequests)
        ),
        (bytes.slice(12..20), bytes.slice(28..36), 1)
    );
}

#[tokio::test]
async fn directory_read_ahead_stops_at_the_last_selected_window_and_respects_admission() {
    for (limit, expected_reads, fetched) in [(32768, 2, 16384 + 8), (24, 3, 24)] {
        let runtime = Arc::new(RemoteGitRuntime::default());
        let (reader, pack, bytes) = stored_pack_reader(runtime.clone(), "directory").await;
        let mut budget = OperationBudget::new(
            crate::OperationLimits {
                max_fetched_bytes: limit,
                ..Default::default()
            },
            runtime.clone(),
        );
        budget.read_ahead = Some(PackReadAhead::Directory {
            pack,
            offsets: 12..12288,
        });
        let cancel = CancellationToken::new();
        for start in [12, 8200, 12288] {
            let actual = reader
                .read_pack_range(&pack, start, start + 8, &budget, &cancel, true)
                .await
                .unwrap();
            assert_eq!(actual, bytes.slice(start as usize..start as usize + 8));
        }
        let usage = budget.usage().await;
        runtime.shutdown().await;
        assert_eq!(
            (
                usage.amount(BudgetDimension::StorageRequests),
                usage.amount(BudgetDimension::FetchedBytes)
            ),
            (expected_reads, fetched)
        );
    }
}

#[tokio::test]
async fn concurrent_scan_reads_share_one_admitted_block() {
    for (limit, requests, fetched) in [(SCAN_BLOCK_BYTES * 2, 1, SCAN_BLOCK_BYTES + 8), (16, 2, 16)]
    {
        let runtime = Arc::new(RemoteGitRuntime::default());
        let (reader, pack_id, bytes) = stored_pack_reader(runtime.clone(), "repository").await;
        let mut budget = OperationBudget::new(
            crate::OperationLimits {
                max_fetched_bytes: limit,
                ..Default::default()
            },
            runtime.clone(),
        );
        budget.read_ahead = Some(crate::budget::PackReadAhead::Scan(Arc::default()));
        let cancel = CancellationToken::new();
        let (first, second) = tokio::try_join!(
            reader.read_pack_range(&pack_id, 12, 20, &budget, &cancel, true),
            reader.read_pack_range(&pack_id, 8200, 8208, &budget, &cancel, true),
        )
        .unwrap();
        let usage = budget.usage().await;
        runtime.shutdown().await;
        assert_eq!(
            (
                first,
                second,
                usage.amount(BudgetDimension::StorageRequests),
                usage.amount(BudgetDimension::FetchedBytes)
            ),
            (
                bytes.slice(12..20),
                bytes.slice(8200..8208),
                requests,
                fetched
            )
        );
    }
}

#[tokio::test]
async fn batches_of_a_scan_share_the_block_around_their_entries() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let (reader, pack_id, bytes) = stored_pack_reader(runtime.clone(), "repository").await;
    let mut budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
    budget.read_ahead = Some(crate::budget::PackReadAhead::Scan(Arc::default()));
    let mut read = Vec::new();
    for offsets in [[12, 8200], [4100, 16400]] {
        let entries = offsets.map(|offset| CoalescedRangeEntry {
            oid: gix_hash::ObjectId::from([4; 20]),
            locator: source_locator(pack_id, 0, offset, 8),
            source_start: offset,
        });
        let range = CoalescedRange {
            source: CoalescedRangeSource::Pack(pack_id),
            start: offsets[0],
            end: offsets[1] + 8,
            extra_bytes: offsets[1] - offsets[0] - 8,
            entries: entries.into(),
        };
        let cancel = CancellationToken::new();
        let part = reader.read_coalesced_range(&range, &budget, &cancel);
        read.push(part.await.unwrap());
    }
    let usage = budget.usage().await;
    runtime.shutdown().await;
    assert_eq!(
        (read, usage.amount(BudgetDimension::StorageRequests)),
        (vec![bytes.slice(12..8208), bytes.slice(4100..16408)], 1)
    );
}

#[tokio::test]
async fn exact_pack_reads_retain_only_their_complete_windows() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let (reader, pack_id, bytes) = stored_pack_reader(runtime.clone(), "repository").await;
    let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
    let cancellation = CancellationToken::new();
    reader
        .read_pack_range(&pack_id, 100, 8300, &budget, &cancellation, false)
        .await
        .unwrap();
    let mut reads = Vec::new();
    for start in [5000, 50] {
        reads.push(
            reader
                .read_pack_range(&pack_id, start, start + 8, &budget, &cancellation, true)
                .await
                .unwrap(),
        );
    }
    let usage = budget.usage().await;
    runtime.shutdown().await;
    assert_eq!(
        (reads, usage.amount(BudgetDimension::StorageRequests)),
        (vec![bytes.slice(5000..5008), bytes.slice(50..58)], 2)
    );
}

#[tokio::test]
async fn pack_reads_across_windows_are_served_from_joined_windows() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let (reader, pack_id, bytes) = stored_pack_reader(runtime.clone(), "repository").await;
    let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
    let cancellation = CancellationToken::new();
    reader
        .read_pack_range(&pack_id, 4090, 4110, &budget, &cancellation, true)
        .await
        .unwrap();
    let joined = reader
        .read_pack_range(&pack_id, 100, 8100, &budget, &cancellation, true)
        .await
        .unwrap();
    let usage = budget.usage().await;
    runtime.shutdown().await;
    assert_eq!(
        (
            joined,
            usage.amount(BudgetDimension::StorageRequests),
            usage.amount(BudgetDimension::FetchedBytes)
        ),
        (bytes.slice(100..8100), 1, 8192 + 8000)
    );
}

#[tokio::test]
async fn only_reads_within_the_retention_bound_keep_windows() {
    // A 256-KiB object cache leaves 32 KiB of windows and an 8-KiB bound.
    for (end, requests) in [(8 * 1024, 1), (12 * 1024, 2)] {
        let options = crate::RuntimeOptions {
            max_object_cache_bytes: 256 * 1024,
            ..Default::default()
        };
        let runtime =
            Arc::new(RemoteGitRuntime::new(options, Arc::new(crate::NoopMetrics)).unwrap());
        let (reader, pack_id, _) = stored_pack_reader(runtime.clone(), "repository").await;
        let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
        let cancellation = CancellationToken::new();
        reader
            .read_pack_range(&pack_id, 0, end, &budget, &cancellation, false)
            .await
            .unwrap();
        reader
            .read_pack_range(&pack_id, 100, 108, &budget, &cancellation, true)
            .await
            .unwrap();
        let usage = budget.usage().await;
        runtime.shutdown().await;
        assert_eq!(
            usage.amount(BudgetDimension::StorageRequests),
            requests,
            "{end}-byte read"
        );
    }
}

#[tokio::test]
async fn embedded_coalesced_reads_reuse_pack_windows() {
    let pack_id = MerkleHash::from_hex(&"11".repeat(32)).unwrap();
    let reader = reader_with_embedded_pack_sources(&[(pack_id, 1, 100, 64)]);
    let source = reader.pack_source(&pack_id).unwrap();
    let path = source.path.clone().unwrap();
    reader
        .store
        .put(&path, Bytes::from(vec![7; 300]))
        .await
        .unwrap();
    let budget = OperationBudget::new(crate::OperationLimits::default(), reader.runtime.clone());
    for offset in [12, 28] {
        let range = CoalescedRange {
            source: CoalescedRangeSource::Object(path.clone()),
            start: 100 + offset,
            end: 108 + offset,
            extra_bytes: 0,
            entries: vec![CoalescedRangeEntry {
                oid: gix_hash::ObjectId::from([4; 20]),
                locator: GitObjectLocator {
                    ordinal: 0,
                    pack_id,
                    location: GitObjectLocation {
                        pack_offset: offset,
                        entry_len: 8,
                        crc32: 0,
                    },
                    metadata: Default::default(),
                },
                source_start: 100 + offset,
            }],
        };
        let bytes = reader
            .read_coalesced_range(&range, &budget, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(bytes, Bytes::from(vec![7; 8]));
    }
    reader.runtime.shutdown().await;
    assert_eq!(
        budget
            .usage()
            .await
            .amount(BudgetDimension::StorageRequests),
        1
    );
}

#[tokio::test]
async fn coalesced_batches_keep_exact_miss_ranges() {
    for embedded in [false, true] {
        let pack_id = MerkleHash::from_hex(&"11".repeat(32)).unwrap();
        let reader = reader_with_embedded_pack_sources(&[(pack_id, 2, 100, 64)]);
        let path = reader.pack_source(&pack_id).unwrap().path.clone().unwrap();
        reader
            .store
            .put(&path, Bytes::from(vec![7; 300]))
            .await
            .unwrap();
        let source_offset = if embedded { 100 } else { 0 };
        let range = CoalescedRange {
            source: if embedded {
                CoalescedRangeSource::Object(path)
            } else {
                CoalescedRangeSource::Pack(pack_id)
            },
            start: source_offset + 12,
            end: source_offset + 36,
            extra_bytes: 8,
            entries: [12, 28]
                .into_iter()
                .map(|offset| CoalescedRangeEntry {
                    oid: gix_hash::ObjectId::from([offset as u8; 20]),
                    locator: GitObjectLocator {
                        ordinal: 0,
                        pack_id,
                        location: GitObjectLocation {
                            pack_offset: offset,
                            entry_len: 8,
                            crc32: 0,
                        },
                        metadata: Default::default(),
                    },
                    source_start: source_offset + offset,
                })
                .collect(),
        };
        let budget =
            OperationBudget::new(crate::OperationLimits::default(), reader.runtime.clone());
        reader
            .read_coalesced_range(&range, &budget, &CancellationToken::new())
            .await
            .unwrap();
        reader.runtime.shutdown().await;
        assert_eq!(
            budget.usage().await.amount(BudgetDimension::FetchedBytes),
            24
        );
    }
}

#[tokio::test]
async fn pack_read_ahead_preserves_tight_and_disabled_cache_admission() {
    for (options, maximum) in [
        (crate::RuntimeOptions::default(), 16),
        (
            crate::RuntimeOptions {
                max_object_cache_entries: 0,
                max_object_cache_bytes: 0,
                ..Default::default()
            },
            u64::MAX,
        ),
    ] {
        let runtime =
            Arc::new(RemoteGitRuntime::new(options, Arc::new(crate::NoopMetrics)).unwrap());
        let (reader, pack_id, _) = stored_pack_reader(runtime.clone(), "repository").await;
        let budget = OperationBudget::new(
            crate::OperationLimits {
                max_fetched_bytes: maximum,
                ..Default::default()
            },
            runtime.clone(),
        );
        for start in [12, 28] {
            reader
                .read_pack_range(
                    &pack_id,
                    start,
                    start + 8,
                    &budget,
                    &CancellationToken::new(),
                    true,
                )
                .await
                .unwrap();
        }
        let usage = budget.usage().await;
        runtime.shutdown().await;
        assert_eq!(
            (
                usage.amount(BudgetDimension::StorageRequests),
                usage.amount(BudgetDimension::FetchedBytes)
            ),
            (2, 16)
        );
    }
}

#[tokio::test]
async fn pack_window_hits_preserve_late_limits_and_cancellation() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let (reader, pack_id, _) = stored_pack_reader(runtime.clone(), "repository").await;
    let warm = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
    reader
        .read_pack_range(&pack_id, 12, 20, &warm, &CancellationToken::new(), true)
        .await
        .unwrap();
    let budget = OperationBudget::new(
        crate::OperationLimits {
            max_fetched_bytes: 8,
            ..Default::default()
        },
        runtime.clone(),
    );
    reader
        .read_pack_range(&pack_id, 12, 20, &budget, &CancellationToken::new(), true)
        .await
        .unwrap();
    let exhausted = reader
        .read_pack_range(&pack_id, 28, 36, &budget, &CancellationToken::new(), true)
        .await;
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    let cancelled = reader
        .read_pack_range(&pack_id, 12, 20, &warm, &cancellation, true)
        .await;
    let usage = budget.usage().await;
    runtime.shutdown().await;
    assert_eq!(
        (
            matches!(
                exhausted,
                Err(Error::LimitExceeded {
                    limit: "fetched bytes",
                    ..
                })
            ),
            matches!(cancelled, Err(Error::Cancelled)),
            usage.amount(BudgetDimension::StorageRequests),
            usage.amount(BudgetDimension::FetchedBytes)
        ),
        (true, true, 0, 8)
    );
}

#[tokio::test]
async fn pack_window_does_not_cross_repository_identity() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let (first, pack_id, _) = stored_pack_reader(runtime.clone(), "first").await;
    let (second, _, _) = stored_pack_reader(runtime.clone(), "second").await;
    let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
    first
        .read_pack_range(&pack_id, 12, 20, &budget, &CancellationToken::new(), true)
        .await
        .unwrap();
    second
        .read_pack_range(&pack_id, 12, 20, &budget, &CancellationToken::new(), true)
        .await
        .unwrap();
    runtime.shutdown().await;
    assert_eq!(
        budget
            .usage()
            .await
            .amount(BudgetDimension::StorageRequests),
        2
    );
}

#[tokio::test]
async fn pack_window_stays_inside_embedded_member() {
    let pack_id = MerkleHash::from_hex(&"11".repeat(32)).unwrap();
    let reader = reader_with_embedded_pack_sources(&[(pack_id, 1, 100, 64)]);
    let source = reader.pack_source(&pack_id).unwrap();
    let path = source.path.clone().unwrap();
    reader
        .store
        .put(&path, Bytes::from(vec![7; 300]))
        .await
        .unwrap();
    let budget = OperationBudget::new(crate::OperationLimits::default(), reader.runtime.clone());
    let bytes = reader
        .read_pack_range(&pack_id, 12, 20, &budget, &CancellationToken::new(), true)
        .await
        .unwrap();
    reader.runtime.shutdown().await;
    assert_eq!(
        (
            bytes,
            budget.usage().await.amount(BudgetDimension::FetchedBytes)
        ),
        (Bytes::from(vec![7; 8]), 64)
    );
}

#[tokio::test]
async fn corrupt_pack_window_is_discarded_before_retry() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let (reader, pack_id, bytes) = stored_pack_reader(runtime.clone(), "repository").await;
    let corrupt = runtime
        .reserve_bytes(crate::runtime::PACK_WINDOW_BYTES as usize)
        .await
        .unwrap()
        .bind(Bytes::from(vec![
            0;
            crate::runtime::PACK_WINDOW_BYTES as usize
        ]))
        .unwrap();
    runtime
        .cache_pack_windows(&reader.identity, pack_id, bytes.len() as u64, 0, &corrupt)
        .await;
    let oid = gix_hash::ObjectId::from([4; 20]);
    let locator = GitObjectLocator {
        ordinal: 0,
        pack_id,
        location: GitObjectLocation {
            pack_offset: 12,
            entry_len: 8,
            crc32: gix_features::hash::crc32(&bytes[12..20]),
        },
        metadata: Default::default(),
    };
    let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
    let cancellation = CancellationToken::new();
    let rejected = reader
        .fetch_packed_entry(oid, locator, &budget, &cancellation)
        .await;
    let retried = reader
        .fetch_packed_entry(oid, locator, &budget, &cancellation)
        .await;
    runtime.shutdown().await;
    assert_eq!(
        (
            matches!(rejected, Err(Error::PackedEntryCrcMismatch { .. })),
            retried.unwrap()
        ),
        (true, bytes.slice(12..20))
    );
}

#[tokio::test]
async fn a_local_copy_with_a_damaged_entry_is_not_read_again() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let (mut reader, pack_id, bytes) = stored_pack_reader(runtime.clone(), "repository").await;
    let file = tempfile::tempfile().unwrap();
    let blocks = crab_storage::LocalBlocks::new(file, 4 << 20);
    // Only a store that knows its transport target keeps such copies.
    let store = reader.store.clone().with_target_identity([3; 32]);
    reader.store = store.with_local_blocks(blocks);
    let path = repo_pack_path("repository", &pack_id);
    let damaged = Bytes::from(vec![0; bytes.len()]);
    reader.store.retain_local_blocks(&path, &damaged).await;
    let locator = GitObjectLocator {
        ordinal: 0,
        pack_id,
        location: GitObjectLocation {
            pack_offset: 12,
            entry_len: 8,
            crc32: gix_features::hash::crc32(&bytes[12..20]),
        },
        metadata: Default::default(),
    };
    let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
    let cancellation = CancellationToken::new();
    let read = || {
        let oid = gix_hash::ObjectId::from([4; 20]);
        reader.fetch_packed_entry(oid, locator, &budget, &cancellation)
    };
    let (rejected, retried) = (read().await, read().await);
    runtime.shutdown().await;
    assert_eq!(
        (
            matches!(rejected, Err(Error::PackedEntryCrcMismatch { .. })),
            retried.unwrap()
        ),
        (true, bytes.slice(12..20))
    );
}

#[tokio::test]
async fn missing_pack_index_does_not_charge_unreceived_body_bytes() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let identity = RepositoryIdentity::new("provider", "repository", 1).unwrap();
    let pack_id = MerkleHash::from_hex(&"11".repeat(32)).unwrap();
    runtime
        .insert_pack_index_source_size(
            crate::runtime::PackIndexCacheKey::new(&identity, pack_id),
            64,
        )
        .await;
    let reader = RemoteGitReader::from_pinned(
        Store::new(Arc::new(InMemory::new())),
        "repository",
        [GitPackInventoryEntry {
            pack_id,
            object_count: 1,
            pack_size: 100,
        }],
        ReaderLimits::default(),
        runtime.clone(),
        identity,
        1,
    )
    .unwrap();
    let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
    let result = reader
        .load_pack_index(pack_id, &budget, &CancellationToken::new())
        .await;
    runtime.shutdown().await;
    assert!(result.is_err());
    assert_eq!(
        budget.usage().await.amount(BudgetDimension::FetchedBytes),
        0
    );
}

#[tokio::test]
async fn missing_coalesced_range_charges_request_without_response_bytes() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let identity = RepositoryIdentity::new("provider", "repository", 1).unwrap();
    let reader = RemoteGitReader::from_pinned(
        Store::new(Arc::new(InMemory::new())),
        "repository",
        [],
        ReaderLimits::default(),
        Arc::clone(&runtime),
        identity,
        1,
    )
    .unwrap();
    let budget = OperationBudget::new(crate::OperationLimits::default(), runtime);
    let range = CoalescedRange {
        source: CoalescedRangeSource::Pack(MerkleHash::from_hex(&"11".repeat(32)).unwrap()),
        start: 0,
        end: 64,
        extra_bytes: 0,
        entries: Vec::new(),
    };
    assert!(
        reader
            .read_coalesced_range(&range, &budget, &CancellationToken::new())
            .await
            .is_err()
    );
    let usage = budget.usage().await;
    assert_eq!(usage.amount(BudgetDimension::StorageRequests), 1);
    assert_eq!(usage.amount(BudgetDimension::FetchedBytes), 0);
}

#[tokio::test]
async fn lazy_pack_sidecar_cdn_restarts_corruption_and_preserves_edge_denial() {
    use crab_storage::StoreLayout;
    use crab_storage::cdn::{CdnAccess, CdnRoute, CdnTransport};
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let target = [1; 32];
    let origin = Store::new(Arc::new(InMemory::new())).with_target_identity(target);
    let layout = StoreLayout::new(origin, "repository".to_owned());
    let path = layout.capsule_pack_layer_path(&"a".repeat(64));
    layout
        .store()
        .create_strict(&path, Bytes::from_static(b"pack-index-footer"))
        .await
        .unwrap();
    let sidecar = RemoteGitSidecarRange {
        offset: 5,
        length: 5,
        blake3: blake3::hash(b"index").to_hex().to_string(),
    };
    let runtime = Arc::new(RemoteGitRuntime::default());
    for (reply, restart) in [
        (b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 5-9/17\r\nContent-Length: 5\r\n\r\nwrong".as_slice(), true),
        (b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n".as_slice(), false),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let transport = CdnTransport::loopback_fixture(listener.local_addr().unwrap()).unwrap();
        let request_path = path.clone();
        let edge = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut request = String::new();
            while !request.ends_with("\r\n\r\n") {
                assert_ne!(stream.read_line(&mut request).await.unwrap(), 0);
            }
            assert!(request.starts_with(&format!("GET /{request_path} HTTP/1.1\r\n")));
            assert!(request.to_ascii_lowercase().contains("range: bytes=5-9\r\n"));
            stream.write_all(reply).await.unwrap();
        });
        let store = layout.store().clone().with_cdn_route(CdnRoute::new(
            target, layout.repo_prefix().to_owned(), None, CdnAccess::Public,
            transport, Duration::from_secs(2),
        )).unwrap();
        let cancel = CancellationToken::new();
        let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
        let result = read_lazy_range_from_store(
            &store, &runtime, &path, 17, &sidecar,
            budget.read_admission(cancel.clone()), &cancel,
        ).await;
        if restart {
            assert_eq!(result.unwrap(), Bytes::from_static(b"index"));
        } else {
            assert!(crab_storage::store::cdn_read_rejection(&result.unwrap_err()).is_some());
        }
        let usage = budget.usage().await;
        assert_eq!(usage.amount(BudgetDimension::StorageRequests), if restart { 2 } else { 1 });
        assert_eq!(usage.amount(BudgetDimension::FetchedBytes), if restart { 10 } else { 0 });
        tokio::time::timeout(Duration::from_secs(2), edge).await.unwrap().unwrap();
    }
    runtime.shutdown().await;
}

#[tokio::test]
async fn streamed_pack_charges_response_size_when_inventory_is_wrong() {
    use object_store::ObjectStoreExt as _;
    let runtime = Arc::new(RemoteGitRuntime::default());
    let identity = RepositoryIdentity::new("provider", "repository", 1).unwrap();
    let pack_id = MerkleHash::from_hex(&"11".repeat(32)).unwrap();
    let store = Arc::new(InMemory::new());
    store
        .put(
            &repo_pack_path("repository", &pack_id),
            Bytes::from(vec![0; 64]).into(),
        )
        .await
        .unwrap();
    let reader = RemoteGitReader::from_pinned(
        Store::new(store),
        "repository",
        [],
        ReaderLimits::default(),
        Arc::clone(&runtime),
        identity,
        1,
    )
    .unwrap();
    let budget = OperationBudget::new(crate::OperationLimits::default(), runtime);
    let destination = tempfile::NamedTempFile::new().unwrap();
    let result = reader
        .download_pack_to_path(
            pack_id,
            32,
            destination.path(),
            &budget,
            &CancellationToken::new(),
            None,
        )
        .await;
    assert!(matches!(
        result,
        Err(Error::Corrupt {
            stage: CorruptionStage::Inventory
        })
    ));
    assert_eq!(
        budget.usage().await.amount(BudgetDimension::FetchedBytes),
        64
    );
}

#[test]
fn streamed_pack_identity_matches_git_and_storage_hashes_across_chunks() {
    let mut content = b"PACK".to_vec();
    content.extend_from_slice(&2_u32.to_be_bytes());
    content.extend_from_slice(&3_u32.to_be_bytes());
    content.extend((0_u8..37).map(|value| value.wrapping_mul(7)));
    let trailer: [u8; 20] = Sha1::digest(&content).into();
    let mut pack = content;
    pack.extend_from_slice(&trailer);

    let mut verifier = PackStreamVerifier::default();
    for chunk in pack.chunks(7) {
        verifier.update(chunk);
    }

    assert_eq!(
        verifier.finish(None).expect("valid streamed pack"),
        VerifiedPackIdentity {
            git_sha1: trailer,
            content_hash: *blake3::hash(&pack).as_bytes(),
        }
    );
}

#[tokio::test]
async fn pack_download_sources_share_verified_bytes_and_cancellation_drain() {
    let mut pack = b"PACK".to_vec();
    pack.extend_from_slice(&2_u32.to_be_bytes());
    pack.extend_from_slice(&0_u32.to_be_bytes());
    let checksum: [u8; 20] = Sha1::digest(&pack).into();
    pack.extend_from_slice(&checksum);
    let pack = Bytes::from(pack);
    let pack_id = MerkleHash::from_hex(blake3::hash(&pack).to_hex().as_str()).unwrap();
    let embedded_path = ObjectPath::from("embedded");
    let sidecar = Bytes::from_static(b"unused by body-only transfer");
    let inline =
        RemoteGitPackSource::inline(pack.clone(), sidecar.clone(), sidecar.clone(), None).unwrap();
    let embedded = RemoteGitPackSource::embedded(
        embedded_path.clone(),
        6,
        pack.len() as u64,
        sidecar.clone(),
        sidecar,
        None,
    )
    .unwrap();
    for (source, cached) in [
        (None, false),
        (Some(inline), false),
        (Some(embedded.clone()), false),
        (Some(embedded), true),
    ] {
        for cancel_after_write in [false, true] {
            let runtime = Arc::new(RemoteGitRuntime::default());
            let store = Store::new(Arc::new(InMemory::new()));
            store
                .put(&repo_pack_path("repository", &pack_id), pack.clone())
                .await
                .unwrap();
            let mut body = b"prefix".to_vec();
            body.extend_from_slice(&pack);
            body.extend_from_slice(b"suffix");
            store.put(&embedded_path, Bytes::from(body)).await.unwrap();
            let sources = source
                .clone()
                .map(|source| (pack_id, source))
                .into_iter()
                .collect();
            let reader = RemoteGitReader::new(
                store,
                "repository",
                PackInventory::of(
                    [GitPackInventoryEntry {
                        pack_id,
                        pack_size: pack.len() as u64,
                        object_count: 0,
                    }],
                    sources,
                ),
                SnapshotLookupSources::default(),
                ReaderLimits::default(),
                runtime.clone(),
                RepositoryIdentity::new("memory", "repository", 1).unwrap(),
                1,
            )
            .unwrap();
            let mut budget =
                OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
            if cached {
                budget.read_ahead =
                    Some(PackReadAhead::Response(Arc::new(HashSet::from([pack_id]))));
                runtime
                    .cache_pack_windows(&reader.identity, pack_id, pack.len() as u64, 0, &pack)
                    .await;
            }
            let destination = tempfile::NamedTempFile::new().unwrap();
            let cancellation = CancellationToken::new();
            let progress = |_| {
                if cancel_after_write {
                    cancellation.cancel();
                }
            };
            let result = reader
                .download_pack_to_path(
                    pack_id,
                    pack.len() as u64,
                    destination.path(),
                    &budget,
                    &cancellation,
                    Some(&progress),
                )
                .await;
            if cached {
                let usage = budget.usage().await;
                assert_eq!(usage.amount(BudgetDimension::StorageRequests), 0);
                assert_eq!(
                    usage.amount(BudgetDimension::FetchedBytes),
                    pack.len() as u64
                );
            }
            runtime.shutdown().await;
            assert_eq!(std::fs::read(destination.path()).unwrap(), pack);
            if cancel_after_write {
                assert!(matches!(result, Err(Error::Cancelled)));
            } else {
                assert_eq!(
                    result.unwrap(),
                    VerifiedPackIdentity {
                        git_sha1: checksum,
                        content_hash: *blake3::hash(&pack).as_bytes(),
                    }
                );
            }
        }
    }
}

#[tokio::test]
async fn failed_pack_stream_drains_queued_writes_and_preserves_source_error() {
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use tokio::io::AsyncWrite;

    #[derive(Default)]
    struct DeferredWriter {
        pending: usize,
        flushed: usize,
        fail_flush: bool,
        cancel: Option<CancellationToken>,
    }

    impl AsyncWrite for DeferredWriter {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            bytes: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            self.pending += bytes.len();
            if let Some(cancel) = &self.cancel {
                cancel.cancel();
            }
            Poll::Ready(Ok(bytes.len()))
        }

        fn poll_flush(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            self.flushed += self.pending;
            self.pending = 0;
            if self.fail_flush {
                Poll::Ready(Err(std::io::Error::other("destination flush failed")))
            } else {
                Poll::Ready(Ok(()))
            }
        }

        fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            self.poll_flush(cx)
        }
    }

    for cancel_after_write in [false, true] {
        for fail_flush in [false, true] {
            let cancel = CancellationToken::new();
            let mut writer = DeferredWriter {
                fail_flush,
                cancel: cancel_after_write.then(|| cancel.clone()),
                ..DeferredWriter::default()
            };
            let chunks = stream::iter([
                Ok(Bytes::from_static(b"queued pack bytes")),
                Err(crab_storage::StorageError::Io {
                    source: std::io::Error::other("origin stream failed"),
                }),
            ])
            .boxed();
            let result = write_verified_pack_stream(
                &mut writer,
                chunks,
                &"11".repeat(32),
                64,
                None,
                &cancel,
                None,
            )
            .await;
            assert_eq!(writer.pending, 0);
            assert_eq!(writer.flushed, b"queued pack bytes".len());
            if cancel_after_write {
                assert!(matches!(result, Err(Error::Cancelled)));
            } else {
                assert!(
                    matches!(result, Err(Error::Storage(crab_storage::StorageError::Io { source }))
                    if source.to_string() == "origin stream failed")
                );
            }
        }
    }
    let mut writer =
        tokio::io::BufWriter::with_capacity(PACK_FILE_BUFFER_BYTES, DeferredWriter::default());
    let chunks = stream::iter([
        Ok(Bytes::from_static(b"buffered pack bytes")),
        Err(crab_storage::StorageError::Io {
            source: std::io::Error::other("buffered origin failed"),
        }),
    ])
    .boxed();
    let expected_hash = "11".repeat(32);
    let result = write_verified_pack_stream(
        &mut writer,
        chunks,
        &expected_hash,
        64,
        None,
        &CancellationToken::new(),
        None,
    )
    .await;
    let inner = writer.into_inner();
    assert_eq!(
        (inner.pending, inner.flushed),
        (0, b"buffered pack bytes".len())
    );
    assert!(
        matches!(result,Err(Error::Storage(crab_storage::StorageError::Io{source})) if source.to_string()=="buffered origin failed")
    );
}

#[test]
fn streamed_pack_identity_rejects_a_corrupt_trailer() {
    let mut pack = b"PACK\0\0\0\x02\0\0\0\0payload".to_vec();
    pack.extend_from_slice(&[0_u8; 20]);
    let mut verifier = PackStreamVerifier::default();
    verifier.update(&pack);

    assert!(matches!(
        verifier.finish(None),
        Err(Error::Corrupt {
            stage: CorruptionStage::PackEntry
        })
    ));
}

#[tokio::test]
async fn cached_metadata_avoids_origin_reads_and_keeps_pointer_body_limits() {
    for size in [4, crab_git::MAX_LFS_POINTER_SIZE + 1] {
        let runtime = Arc::new(RemoteGitRuntime::default());
        let identity = RepositoryIdentity::new("provider", "repository", 1).unwrap();
        let data = Bytes::from(vec![b'x'; size]);
        let oid =
            gix_object::compute_hash(gix_hash::Kind::Sha1, gix_object::Kind::Blob, &data).unwrap();
        let key = crate::runtime::ObjectCacheKey::new(&identity, 1, oid);
        runtime
            .insert_object(
                key,
                Arc::new(GitObject {
                    oid,
                    kind: gix_object::Kind::Blob,
                    data: data.clone(),
                    chain: None,
                }),
            )
            .await;
        let reader = Arc::new(
            RemoteGitReader::from_pinned(
                Store::new(Arc::new(InMemory::new())),
                "repository",
                [],
                ReaderLimits {
                    max_object_bytes: 1,
                    ..Default::default()
                },
                runtime.clone(),
                identity,
                1,
            )
            .unwrap(),
        );
        let budget = OperationBudget::new(
            crate::OperationLimits {
                max_storage_requests: 1,
                max_fetched_bytes: 1,
                max_inflated_bytes: 1,
                ..Default::default()
            },
            runtime.clone(),
        );
        let session = GitObjectLocatorSession::without_catalog();
        let cancel = CancellationToken::new();
        let metadata = reader
            .read_metadata_with_session(&session, oid, &budget, &cancel)
            .await
            .unwrap();
        assert_eq!(
            (metadata.oid, metadata.kind, metadata.size),
            (oid, gix_object::Kind::Blob, size as u64)
        );
        let pointer = reader
            .read_small_metadata_object_with_session(&session, oid, &budget, &cancel)
            .await;
        if size <= crab_git::MAX_LFS_POINTER_SIZE {
            assert_eq!(pointer.unwrap().data, data);
        } else {
            assert!(matches!(
                pointer,
                Err(Error::LimitExceeded {
                    limit: "decoded object bytes",
                    ..
                })
            ));
        }
        let usage = budget.usage().await;
        assert_eq!(
            (
                usage.amount(BudgetDimension::StorageRequests),
                usage.amount(BudgetDimension::FetchedBytes),
                usage.amount(BudgetDimension::InflatedBytes)
            ),
            (0, 0, 0)
        );
        runtime.shutdown().await;
    }
}

#[tokio::test]
async fn corrupt_cached_object_is_discarded_and_reported() {
    for data in [
        Bytes::from_static(b"not empty"),
        Bytes::from(vec![b'x'; 128 * 1024]),
    ] {
        for metadata in [false, true] {
            let runtime = Arc::new(RemoteGitRuntime::default());
            let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
            let oid = gix_hash::ObjectId::empty_blob(gix_hash::Kind::Sha1);
            let key = crate::runtime::ObjectCacheKey::new(&identity, 1, oid);
            runtime
                .insert_object(
                    key.clone(),
                    Arc::new(GitObject {
                        oid,
                        kind: gix_object::Kind::Blob,
                        data: data.clone(),
                        chain: None,
                    }),
                )
                .await;
            let object_store: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
            let reader = RemoteGitReader::from_pinned(
                Store::new(object_store),
                "repository",
                [],
                ReaderLimits::default(),
                Arc::clone(&runtime),
                identity,
                1,
            )
            .expect("reader");

            let cancel = CancellationToken::new();
            let result = if metadata {
                reader
                    .read_metadata_with_session(
                        &GitObjectLocatorSession::without_catalog(),
                        oid,
                        &OperationBudget::new(crate::OperationLimits::default(), runtime.clone()),
                        &cancel,
                    )
                    .await
                    .map(|_| ())
            } else {
                reader
                    .verified_cached_object(&key, u64::MAX, &cancel)
                    .await
                    .map(|_| ())
            };
            let error = result.expect_err("corrupt cache entry must fail");
            assert!(matches!(error, Error::CacheCorrupt { .. }));
            assert!(runtime.cached_object(&key).await.is_none());
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn large_cached_object_verification_preserves_async_progress_and_drains() {
    use std::sync::{atomic::AtomicU64, mpsc};
    use std::time::Duration;

    struct PausedVerification {
        bytes: AtomicU64,
        release: std::sync::Mutex<mpsc::Receiver<()>>,
    }
    impl crate::RemoteGitMetrics for PausedVerification {
        fn record(&self, observation: crate::MetricObservation) {
            if observation.kind == crate::MetricKind::CacheVerification {
                self.bytes.store(observation.value, Ordering::SeqCst);
                self.release
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .expect("verification released");
            }
        }
    }
    let (release, held) = mpsc::channel();
    let metrics = Arc::new(PausedVerification {
        bytes: AtomicU64::new(0),
        release: std::sync::Mutex::new(held),
    });
    let runtime = Arc::new(
        RemoteGitRuntime::new(
            crate::RuntimeOptions {
                max_decode_concurrency: 1,
                ..Default::default()
            },
            metrics.clone(),
        )
        .unwrap(),
    );
    let identity = RepositoryIdentity::new("memory", "repository", 1).unwrap();
    let data = Bytes::from(vec![b'x'; 128 * 1024]);
    let oid =
        gix_object::compute_hash(gix_hash::Kind::Sha1, gix_object::Kind::Blob, &data).unwrap();
    let key = crate::runtime::ObjectCacheKey::new(&identity, 1, oid);
    let object = Arc::new(GitObject {
        oid,
        kind: gix_object::Kind::Blob,
        data,
        chain: None,
    });
    let retained = Arc::downgrade(&object);
    runtime.insert_object(key.clone(), object).await;
    let reader = RemoteGitReader::from_pinned(
        Store::new(Arc::new(InMemory::new())),
        "repository",
        [],
        ReaderLimits::default(),
        runtime.clone(),
        identity,
        1,
    )
    .unwrap();
    let task_key = key.clone();
    let verification = tokio::spawn(async move {
        reader
            .verified_cached_object(&task_key, u64::MAX, &CancellationToken::new())
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while metrics.bytes.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("async executor progresses while the checksum worker is held");
    tokio::time::timeout(Duration::from_secs(2), tokio::spawn(async {}))
        .await
        .expect("unrelated work progresses on the sole async worker")
        .unwrap();
    assert_eq!(metrics.bytes.load(Ordering::SeqCst), 128 * 1024);
    runtime.remove_object(&key).await;
    verification.abort();
    assert!(verification.await.unwrap_err().is_cancelled());
    assert!(
        retained.upgrade().is_some(),
        "admitted worker retains the exact object"
    );

    let cancellation = CancellationToken::new();
    let queued = runtime.run_cpu(&cancellation, || -> Result<()> {
        panic!("cancelled pending CPU job must not run")
    });
    tokio::pin!(queued);
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut queued)
            .await
            .is_err()
    );
    let shutdown = runtime.shutdown();
    tokio::pin!(shutdown);
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut shutdown)
            .await
            .is_err()
    );
    assert!(matches!(queued.await, Err(Error::Cancelled)));
    assert!(retained.upgrade().is_some());
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), shutdown)
        .await
        .expect("worker drains");
    assert!(
        retained.upgrade().is_none(),
        "buffers release after actual completion"
    );
}

#[tokio::test]
async fn admitted_packed_read_rechecks_verified_cache_and_caller_limits() {
    for scenario in ["valid", "corrupt", "object_limit", "budget_limit"] {
        let runtime = Arc::new(
            RemoteGitRuntime::new(
                crate::RuntimeOptions {
                    max_object_flights: 1,
                    ..Default::default()
                },
                Arc::new(crate::NoopMetrics),
            )
            .unwrap(),
        );
        let identity = RepositoryIdentity::new("provider", "repository", 1).unwrap();
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let blocker_runtime = Arc::clone(&runtime);
        let blocker_started = Arc::clone(&started);
        let blocker_release = Arc::clone(&release);
        let blocker_key = crate::runtime::ObjectCacheKey::new(
            &identity,
            1,
            gix_hash::ObjectId::empty_tree(gix_hash::Kind::Sha1),
        );
        let blocker = tokio::spawn(async move {
            blocker_runtime
                .read_packed_singleflight(
                    blocker_key,
                    1024,
                    1024,
                    &CancellationToken::new(),
                    &OperationBudget::new(
                        crate::OperationLimits::default(),
                        blocker_runtime.clone(),
                    ),
                    move |_, _| async move {
                        blocker_started.notify_one();
                        blocker_release.notified().await;
                        Ok(PackedEntry {
                            header: Header::Tree,
                            inflated: Bytes::new(),
                            chain: None,
                        })
                    },
                )
                .await
        });
        started.notified().await;
        let reader = Arc::new(
            RemoteGitReader::from_pinned(
                Store::new(Arc::new(InMemory::new())),
                "repository",
                [],
                ReaderLimits::default(),
                Arc::clone(&runtime),
                identity.clone(),
                1,
            )
            .unwrap(),
        );
        let data = Bytes::from_static(b"cached base");
        let oid =
            gix_object::compute_hash(gix_hash::Kind::Sha1, gix_object::Kind::Blob, &data).unwrap();
        let key = crate::runtime::ObjectCacheKey::new(&identity, 1, oid);
        let budget = OperationBudget::new(
            crate::OperationLimits {
                max_inflated_bytes: if scenario == "budget_limit" { 1 } else { 1024 },
                ..Default::default()
            },
            Arc::clone(&runtime),
        );
        let cancel = CancellationToken::new();
        let read = reader.read_packed_entry(
            oid,
            GitObjectLocator {
                ordinal: 0,
                pack_id: MerkleHash::from_hex(&"11".repeat(32)).unwrap(),
                location: GitObjectLocation {
                    pack_offset: 12,
                    entry_len: 20,
                    crc32: 0,
                },
                metadata: Default::default(),
            },
            if scenario == "object_limit" { 1 } else { 1024 },
            &budget,
            &cancel,
        );
        tokio::pin!(read);
        assert!(futures_util::poll!(read.as_mut()).is_pending());
        // The object arrives after the caller missed it and queued for admission.
        runtime
            .insert_object(
                key.clone(),
                Arc::new(GitObject {
                    oid,
                    kind: gix_object::Kind::Blob,
                    data: if scenario == "corrupt" {
                        Bytes::from_static(b"corrupt")
                    } else {
                        data.clone()
                    },
                    chain: None,
                }),
            )
            .await;
        release.notify_one();
        blocker.await.unwrap().unwrap();
        let result = tokio::time::timeout(std::time::Duration::from_secs(2), read)
            .await
            .unwrap();
        if scenario == "valid" {
            let packed = result.unwrap();
            assert_eq!((packed.header, packed.inflated), (Header::Blob, data));
        } else {
            let error = result.err().unwrap();
            let mut error = &error;
            while let Error::SharedRead { source } = error {
                error = source;
            }
            match scenario {
                "corrupt" => {
                    assert!(matches!(error, Error::CacheCorrupt { .. }));
                    assert!(runtime.cached_object(&key).await.is_none());
                }
                "object_limit" => assert!(matches!(
                    error,
                    Error::LimitExceeded {
                        limit: "decoded object bytes",
                        ..
                    }
                )),
                "budget_limit" => assert!(matches!(error, Error::LimitExceeded { .. })),
                _ => unreachable!(),
            }
        }
        runtime.shutdown().await;
    }
}

#[test]
fn coalesces_nearby_entries_without_crossing_bounds() {
    let first_pack = MerkleHash::from_hex(&"11".repeat(32)).expect("first pack hash");
    let second_pack = MerkleHash::from_hex(&"22".repeat(32)).expect("second pack hash");
    let oid = gix_hash::ObjectId::empty_blob(gix_hash::Kind::Sha1);
    let locator = |pack_id, pack_offset, entry_len| GitObjectLocator {
        ordinal: 0,
        pack_id,
        location: crab_metadata::git_object_locator::GitObjectLocation {
            pack_offset,
            entry_len,
            crc32: 0,
        },
        metadata: crab_metadata::git_object_locator::GitObjectMetadata::default(),
    };
    let ranges = coalesce_ranges(vec![
        (oid, locator(first_pack, 100, 20)),
        (oid, locator(first_pack, 130, 20)),
        (oid, locator(first_pack, 100_000, 20)),
        (oid, locator(second_pack, 100, 20)),
    ])
    .expect("valid ranges");

    assert_eq!(ranges.len(), 3);
    let merged = ranges
        .iter()
        .find(|range| range.entries.len() == 2)
        .expect("nearby entries must share one range");
    assert_eq!(merged.start, 100);
    assert_eq!(merged.end, 150);
    assert_eq!(
        ranges
            .iter()
            .filter(|range| range.entries.len() == 1)
            .count(),
        2
    );
}

fn reader_with_embedded_pack_sources(sources: &[(MerkleHash, u64, u64, u64)]) -> RemoteGitReader {
    let path = ObjectPath::from("v2/capsules/run");
    let sidecar = |offset| RemoteGitSidecarRange {
        offset,
        length: 1,
        blake3: blake3::hash(b"x").to_hex().to_string(),
    };
    let mut pack_sources = HashMap::new();
    let mut inventory = Vec::with_capacity(sources.len());
    for (pack_id, object_count, object_offset, pack_size) in sources.iter().copied() {
        inventory.push(GitPackInventoryEntry {
            pack_id,
            object_count,
            pack_size,
        });
        pack_sources.insert(
            pack_id,
            RemoteGitPackSource::embedded_lazy(
                path.clone(),
                object_offset,
                pack_size,
                object_offset + pack_size + 3,
                sidecar(object_offset + pack_size),
                sidecar(object_offset + pack_size + 1),
                sidecar(object_offset + pack_size + 2),
            )
            .expect("valid lazy source"),
        );
    }
    RemoteGitReader::new(
        Store::new(Arc::new(InMemory::new())),
        "repository",
        PackInventory::of(inventory, pack_sources),
        SnapshotLookupSources::default(),
        ReaderLimits::default(),
        Arc::new(RemoteGitRuntime::default()),
        RepositoryIdentity::new("provider", "repository", 1).expect("identity"),
        1,
    )
    .expect("reader")
}

fn source_locator(
    pack_id: MerkleHash,
    ordinal: u32,
    pack_offset: u64,
    entry_len: u64,
) -> GitObjectLocator {
    GitObjectLocator {
        ordinal,
        pack_id,
        location: GitObjectLocation {
            pack_offset,
            entry_len,
            crc32: 0,
        },
        metadata: Default::default(),
    }
}

#[test]
fn coalesces_entries_from_pack_members_sharing_one_source() {
    let first_pack = MerkleHash::from_hex(&"11".repeat(32)).expect("first pack hash");
    let second_pack = MerkleHash::from_hex(&"22".repeat(32)).expect("second pack hash");
    let reader = reader_with_embedded_pack_sources(&[
        (first_pack, 1, 0, 100),
        (second_pack, 1, 50_000, 100),
    ]);
    let path = ObjectPath::from("v2/capsules/run");
    let oid = gix_hash::ObjectId::empty_blob(gix_hash::Kind::Sha1);
    let ranges = reader
        .coalesce_reader_ranges(vec![
            (oid, source_locator(first_pack, 0, 10, 5)),
            (oid, source_locator(second_pack, 0, 10, 5)),
        ])
        .expect("coalesced ranges");
    assert_eq!(ranges.len(), 1);
    assert!(matches!(
        &ranges[0].source,
        CoalescedRangeSource::Object(actual) if actual == &path
    ));
    assert_eq!(ranges[0].start, 10);
    assert_eq!(ranges[0].end, 50_015);
    assert_eq!(ranges[0].entries.len(), 2);
}

#[test]
fn source_coalescing_keeps_gaps_over_the_bound_in_separate_ranges() {
    let first_pack = MerkleHash::from_hex(&"11".repeat(32)).expect("first pack hash");
    let second_pack = MerkleHash::from_hex(&"22".repeat(32)).expect("second pack hash");
    let reader = reader_with_embedded_pack_sources(&[
        (first_pack, 1, 0, 100),
        (second_pack, 1, 70_000, 100),
    ]);
    let oid = gix_hash::ObjectId::empty_blob(gix_hash::Kind::Sha1);
    let ranges = reader
        .coalesce_reader_ranges(vec![
            (oid, source_locator(first_pack, 0, 10, 5)),
            (oid, source_locator(second_pack, 0, 10, 5)),
        ])
        .expect("coalesced ranges");

    assert_eq!(ranges.len(), 2);
    assert_eq!(
        ranges
            .iter()
            .map(|range| range.entries.len())
            .sum::<usize>(),
        2
    );
}

#[test]
fn source_coalescing_bounds_extra_bytes_and_preserves_large_entries() {
    let pack_id = MerkleHash::from_hex(&"11".repeat(32)).expect("pack hash");
    let oid = gix_hash::ObjectId::empty_blob(gix_hash::Kind::Sha1);
    let gap = 60 * 1024;
    let entry_count = 70_u64;
    let pack_size = (entry_count - 1) * (gap + 5) + 15;
    let reader = reader_with_embedded_pack_sources(&[(pack_id, entry_count, 0, pack_size)]);
    let entries = (0..entry_count)
        .map(|ordinal| {
            (
                oid,
                source_locator(
                    pack_id,
                    u32::try_from(ordinal).expect("ordinal fits u32"),
                    10 + ordinal * (gap + 5),
                    5,
                ),
            )
        })
        .collect();
    let ranges = reader
        .coalesce_reader_ranges(entries)
        .expect("coalesced ranges");

    assert_eq!(ranges.len(), 2);
    assert!(
        ranges
            .iter()
            .all(|range| range.extra_bytes <= MAX_COALESCED_SOURCE_EXTRA_BYTES)
    );
    assert_eq!(
        ranges
            .iter()
            .map(|range| range.entries.len())
            .sum::<usize>(),
        70
    );

    let large_entry_len = MAX_COALESCED_SOURCE_RANGE_BYTES + 1;
    let pack_size = large_entry_len + 15;
    let reader = reader_with_embedded_pack_sources(&[(pack_id, 2, 0, pack_size)]);
    let first_start = 10;
    let second_start = first_start + large_entry_len;
    let ranges = reader
        .coalesce_reader_ranges(vec![
            (
                oid,
                source_locator(pack_id, 0, first_start, large_entry_len),
            ),
            (oid, source_locator(pack_id, 1, second_start, 5)),
        ])
        .expect("large entries remain admitted");

    assert_eq!(ranges.len(), 2);
    assert_eq!(ranges[0].start, first_start);
    assert_eq!(ranges[0].end, second_start);
    assert_eq!(ranges[0].entries.len(), 1);
    assert_eq!(ranges[1].start, second_start);
    assert_eq!(ranges[1].end, second_start + 5);
}

#[test]
fn coalescing_preserves_entries_at_admission_boundaries() {
    let pack_id = MerkleHash::from_hex(&"11".repeat(32)).expect("pack hash");
    let oid = gix_hash::ObjectId::empty_blob(gix_hash::Kind::Sha1);
    let limit = MAX_COALESCED_RANGE_BYTES;
    for (name, locations, expected) in [
        (
            "exact merge limit",
            vec![(0, limit - 1), (limit - 1, 1)],
            vec![(0, limit)],
        ),
        (
            "past merge limit",
            vec![(0, limit), (limit, 1)],
            vec![(0, limit), (limit, limit + 1)],
        ),
        (
            "exact gap limit",
            vec![(0, 1), (1 + MAX_COALESCED_GAP_BYTES, 1)],
            vec![(0, 2 + MAX_COALESCED_GAP_BYTES)],
        ),
        (
            "past gap limit",
            vec![(0, 1), (2 + MAX_COALESCED_GAP_BYTES, 1)],
            vec![
                (0, 1),
                (2 + MAX_COALESCED_GAP_BYTES, 3 + MAX_COALESCED_GAP_BYTES),
            ],
        ),
        (
            "large admitted entry",
            vec![(0, limit + 1)],
            vec![(0, limit + 1)],
        ),
        (
            "last addressable byte",
            vec![(u64::MAX - 1, 1)],
            vec![(u64::MAX - 1, u64::MAX)],
        ),
    ] {
        let entries = locations
            .iter()
            .rev()
            .map(|&(pack_offset, entry_len)| {
                (
                    oid,
                    GitObjectLocator {
                        ordinal: 0,
                        pack_id,
                        location: GitObjectLocation {
                            pack_offset,
                            entry_len,
                            crc32: 0,
                        },
                        metadata: Default::default(),
                    },
                )
            })
            .collect();
        let ranges = coalesce_ranges(entries).expect(name);
        let actual: Vec<_> = ranges
            .iter()
            .map(|range| (range.start, range.end))
            .collect();
        assert_eq!(actual, expected, "{name}");
        let mut retained: Vec<_> = ranges
            .into_iter()
            .flat_map(|range| range.entries)
            .map(|entry| {
                (
                    entry.locator.location.pack_offset,
                    entry.locator.location.entry_len,
                )
            })
            .collect();
        retained.sort_unstable();
        assert_eq!(
            retained, locations,
            "{name}: no entry may be dropped or shortened"
        );
    }
    let overflow = GitObjectLocator {
        ordinal: 0,
        pack_id,
        location: GitObjectLocation {
            pack_offset: u64::MAX,
            entry_len: 1,
            crc32: 0,
        },
        metadata: Default::default(),
    };
    assert!(matches!(
        coalesce_ranges(vec![(oid, overflow)]),
        Err(Error::Corrupt {
            stage: CorruptionStage::PackEntry
        })
    ));
}

#[test]
fn pack_index_resolves_oid_locations_and_ofs_bases_without_a_map() {
    let oid = |value: u8| gix_hash::ObjectId::from([value; 20]);
    let index = PackIndex {
        _reservation: None,
        object_ids: vec![oid(1), oid(2), oid(3)],
        pack_offsets: vec![100, 300, 200],
        crc32: vec![11, 33, 22],
        offset_order: vec![0, 2, 1],
        pack_data_end: 400,
        pack_checksum: [0; 20],
        external_delta_bases: Vec::new(),
        kinds: Default::default(),
        source_bytes: 1,
    };

    let mut locations = [None, None];
    index_batch::visit_index_matches(
        &[(oid(1), 0), (oid(9), 1)],
        &index.object_ids,
        &CancellationToken::new(),
        |position, index_position| {
            locations[position] = Some(index.location_at(index_position)?);
            Ok(())
        },
    )
    .expect("locations");
    assert_eq!(
        locations,
        [
            Some(GitObjectLocation {
                pack_offset: 100,
                entry_len: 100,
                crc32: 11,
            }),
            None
        ]
    );
    assert_eq!(index.position_at_offset(200), Some(2));
    assert_eq!(index.position_at_offset(250), None);
}

/// Read one part as a response does.
async fn read_packed_part(
    reader: &RemoteGitReader,
    oids: &[gix_hash::ObjectId],
    locators: &[GitObjectLocator],
    budget: &OperationBudget,
) -> Result<Vec<RemoteGitPackedEntry>> {
    let cancellation = CancellationToken::new();
    let part = reader.admit_packed_part(oids, locators.to_vec(), &cancellation);
    let read = reader.read_admitted_part(part.await?, 1, budget, &cancellation);
    read.await.map(|(entries, _room)| entries)
}

#[tokio::test]
async fn packed_batch_rejects_conflicting_offset_identities() {
    let pack_id = MerkleHash::from_hex(&"11".repeat(32)).unwrap();
    let reader = Arc::new(reader_with_embedded_pack_sources(&[(pack_id, 2, 100, 64)]));
    let locator = source_locator(pack_id, 0, 12, 10);
    let budget = OperationBudget::new(crate::OperationLimits::default(), reader.runtime.clone());
    let oids = [[1; 20], [2; 20]].map(gix_hash::ObjectId::from);
    let result = read_packed_part(&reader, &oids, &[locator, locator], &budget).await;
    reader.runtime.shutdown().await;
    assert!(matches!(
        result,
        Err(Error::Corrupt {
            stage: CorruptionStage::Locator
        })
    ));
}

/// Store a pack without its index: a blob, an OFS delta of it and another blob.
async fn packed_batch_fixture() -> (
    Arc<RemoteGitReader>,
    [gix_hash::ObjectId; 3],
    [GitObjectLocator; 3],
) {
    use std::io::Write as _;

    use sha1::Digest as _;

    let encode = |header: Header, data: &[u8]| {
        let mut bytes = Vec::new();
        header.write_to(data.len() as u64, &mut bytes).unwrap();
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).unwrap();
        bytes.extend(encoder.finish().unwrap());
        bytes
    };
    let base = encode(Header::Blob, b"hello world");
    let base_distance = base.len() as u64;
    let delta = encode(
        Header::OfsDelta { base_distance },
        &[0x0b, 0x0c, 0x90, 0x0b, 0x01, b'!'],
    );
    let other = encode(Header::Blob, b"another blob");
    let mut pack = b"PACK\0\0\0\x02\0\0\0\x03".to_vec();
    let located = [base, delta, other].map(|bytes| {
        let pack_offset = pack.len() as u64;
        pack.extend_from_slice(&bytes);
        GitObjectLocation {
            pack_offset,
            entry_len: bytes.len() as u64,
            crc32: gix_features::hash::crc32(&bytes),
        }
    });
    let checksum = sha1::Sha1::digest(&pack);
    pack.extend_from_slice(&checksum);
    let pack_id = MerkleHash::from_hex(blake3::hash(&pack).to_hex().as_str()).unwrap();
    let pack_size = pack.len() as u64;
    let store = Store::new(Arc::new(InMemory::new()));
    store
        .put(&repo_pack_path("repository", &pack_id), Bytes::from(pack))
        .await
        .unwrap();
    let reader = RemoteGitReader::from_pinned(
        store,
        "repository",
        [GitPackInventoryEntry {
            pack_id,
            object_count: 3,
            pack_size,
        }],
        ReaderLimits::default(),
        Arc::new(RemoteGitRuntime::default()),
        RepositoryIdentity::new("provider", "repository", 1).unwrap(),
        1,
    )
    .unwrap();
    let contents: [&[u8]; 3] = [b"hello world", b"hello world!", b"another blob"];
    let oids = contents.map(|data| {
        gix_object::compute_hash(gix_hash::Kind::Sha1, gix_object::Kind::Blob, data).unwrap()
    });
    let locators = located.map(|location| GitObjectLocator {
        ordinal: 0,
        pack_id,
        location,
        metadata: Default::default(),
    });
    (Arc::new(reader), oids, locators)
}

#[tokio::test]
async fn packed_batch_resolves_selected_ofs_base_without_reloading_index() {
    // The batch owns authenticated locations even when its source index
    // has been evicted. A selected OFS base needs no second index request.
    for order in [[1, 0], [0, 1]] {
        let (reader, oids, locators) = packed_batch_fixture().await;
        let budget = OperationBudget::new(
            crate::OperationLimits {
                max_storage_requests: 1,
                ..Default::default()
            },
            reader.runtime.clone(),
        );
        let [base_oid, target_oid, _] = oids;
        let oids = order.map(|i| oids[i]);
        let locators = order.map(|i| locators[i]);
        let entries = read_packed_part(&reader, &oids, &locators, &budget)
            .await
            .expect("one body read resolves the selected delta base");
        assert_eq!(
            entries.iter().map(|entry| entry.oid).collect::<Vec<_>>(),
            oids
        );
        assert_eq!(
            entries
                .iter()
                .find(|entry| entry.oid == target_oid)
                .unwrap()
                .base_oid,
            Some(base_oid)
        );
        reader.runtime.shutdown().await;
    }
}

#[tokio::test]
async fn packed_batches_read_each_shared_entry_once() {
    let (reader, oids, locators) = packed_batch_fixture().await;
    let mut usages = Vec::new();
    for count in [2, 2, 3] {
        let budget =
            OperationBudget::new(crate::OperationLimits::default(), reader.runtime.clone());
        let entries = read_packed_part(&reader, &oids[..count], &locators[..count], &budget)
            .await
            .unwrap();
        let read = entries.iter().map(|entry| (entry.oid, entry.base_oid));
        let expected = [(oids[0], None), (oids[1], Some(oids[0])), (oids[2], None)];
        assert_eq!(read.collect::<Vec<_>>(), expected[..count]);
        let usage = budget.usage().await;
        usages.push((
            usage.amount(BudgetDimension::StorageRequests),
            usage.amount(BudgetDimension::FetchedBytes),
        ));
    }
    reader.runtime.shutdown().await;
    let [shared, repeated, extended] = usages[..] else {
        unreachable!("three batches ran")
    };
    // A hit costs its bytes but no request.
    assert_eq!((repeated, extended.0), ((0, shared.1), 1));
}

#[tokio::test]
async fn corrupt_cached_entry_is_discarded_before_retry() {
    let (reader, oids, locators) = packed_batch_fixture().await;
    let GitObjectLocation {
        pack_offset,
        entry_len,
        ..
    } = locators[1].location;
    let corrupt = Bytes::from(vec![0; entry_len as usize]);
    let entry = ((locators[1].pack_id, pack_offset), &corrupt);
    let runtime = reader.runtime.clone();
    runtime.cache_pack_entries(&reader.identity, std::iter::once(entry));
    let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
    let rejected = read_packed_part(&reader, &oids, &locators, &budget).await;
    let retried = read_packed_part(&reader, &oids, &locators, &budget).await;
    runtime.shutdown().await;
    assert_eq!(
        (
            matches!(rejected, Err(Error::PackedEntryCrcMismatch { .. })),
            retried.unwrap().len()
        ),
        (true, 3)
    );
}

#[tokio::test]
async fn batches_over_the_retention_bound_keep_no_entries() {
    let runtime = RemoteGitRuntime::default();
    let identity = RepositoryIdentity::new("provider", "repository", 1).unwrap();
    let pack_id = MerkleHash::from_hex(&"11".repeat(32)).unwrap();
    let half = runtime.pack_window_retention() / 2;
    let locators = [0, half].map(|offset| source_locator(pack_id, 0, offset, half));
    let cached = runtime.cached_pack_entries(&identity, &locators);
    runtime.shutdown().await;
    assert!(cached.is_none());
}

/// The index of a pack that holds only the object that repeats this byte.
fn one_object_index(value: u8) -> Vec<u8> {
    let mut index = b"\xfftOc".to_vec();
    index.extend_from_slice(&2_u32.to_be_bytes());
    for bucket in 0..256 {
        index.extend_from_slice(&u32::from(bucket >= usize::from(value)).to_be_bytes());
    }
    index.extend_from_slice(&[value; 20]);
    index.extend_from_slice(&0_u32.to_be_bytes());
    index.extend_from_slice(&12_u32.to_be_bytes());
    index.extend_from_slice(&[value; 20]);
    index.extend_from_slice(&Sha1::digest(&index));
    index
}

async fn lazy_index_fixture(gap: usize) -> (RemoteGitReader, u64) {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let store = Store::new(Arc::new(InMemory::new()));
    let path = ObjectPath::from("v2/capsules/index-batch");
    let mut body = vec![0; 100];
    let kinds = crab_git::encode_pack_kind_metadata(
        gix_hash::ObjectId::from([1; 20]),
        &[gix_object::Kind::Blob],
    )
    .unwrap();
    let kind_range = RemoteGitSidecarRange {
        offset: body.len() as u64,
        length: kinds.len() as u64,
        blake3: blake3::hash(&kinds).to_hex().to_string(),
    };
    body.extend_from_slice(&kinds);
    let start = body.len();
    let mut sources = HashMap::new();
    let mut inventory = Vec::new();
    for value in [1_u8, 2] {
        if value == 2 {
            body.resize(body.len() + gap, 0);
        }
        let pack_id = MerkleHash::from([value; 32]);
        let index = one_object_index(value);
        let range = RemoteGitSidecarRange {
            offset: body.len() as u64,
            length: index.len() as u64,
            blake3: blake3::hash(&index).to_hex().to_string(),
        };
        body.extend_from_slice(&index);
        sources.insert(
            pack_id,
            RemoteGitPackSource::embedded_lazy_index(
                path.clone(),
                0,
                100,
                body.len() as u64,
                range.clone(),
                range,
            )
            .unwrap()
            .with_lazy_kinds(kind_range.clone(), false)
            .unwrap(),
        );
        inventory.push(GitPackInventoryEntry {
            pack_id,
            object_count: 1,
            pack_size: 100,
        });
    }
    let window_size = (body.len() - start) as u64;
    store.put(&path, Bytes::from(body)).await.unwrap();
    let reader = RemoteGitReader::new(
        store,
        "repository",
        PackInventory::of(inventory, sources),
        SnapshotLookupSources::default(),
        ReaderLimits::default(),
        runtime.clone(),
        RepositoryIdentity::new("provider", "repository", 1).unwrap(),
        1,
    )
    .unwrap();
    (reader, window_size)
}

#[tokio::test]
async fn response_index_coalesces_only_selected_adjacent_verified_pack_bytes() {
    for case in [
        "adjacent",
        "gap",
        "tight",
        "disabled",
        "unselected",
        "ambiguous",
        "bad pack",
        "bad index",
    ] {
        let (mut reader, _) = lazy_index_fixture(0).await;
        let old_id = MerkleHash::from([1; 32]);
        let mut source = RemoteGitPackSource::clone(reader.pack_source(&old_id).unwrap());
        let lazy = source.lazy_index.as_mut().unwrap();
        let end = lazy.index.offset - u64::from(case == "gap");
        let length = source.pack_size;
        source.object_offset = end - length;
        let bytes = reader
            .store
            .range_get(source.path.as_ref().unwrap(), source.object_offset..end)
            .await
            .unwrap();
        let id = if case == "bad pack" {
            old_id
        } else {
            MerkleHash::from_hex(blake3::hash(&bytes).to_hex().as_str()).unwrap()
        };
        if case == "bad index" {
            lazy.index.blake3 = "0".repeat(64);
        }
        let index_bytes = lazy.index.length;
        let other_id = MerkleHash::from([2; 32]);
        let other = RemoteGitPackSource::clone(reader.pack_source(&other_id).unwrap());
        let pack = |pack_id| GitPackInventoryEntry {
            pack_id,
            object_count: 1,
            pack_size: length,
        };
        let mut inventory = PackInventory::default();
        inventory.add(pack(id), Some(source)).unwrap();
        inventory.add(pack(other_id), Some(other)).unwrap();
        inventory.place([([1; 20], id)]).unwrap();
        if case == "ambiguous" {
            inventory.place([([1; 20], other_id)]).unwrap();
        }
        reader.inventory = Arc::new(inventory);
        if case == "disabled" {
            reader.runtime.disable_pack_windows();
        }
        let mut limits = crate::OperationLimits::default();
        if case == "tight" {
            limits.max_fetched_bytes = index_bytes + length;
        }
        let mut budget = OperationBudget::new(limits, reader.runtime.clone());
        let value = if case == "unselected" { 2 } else { 1 };
        budget.read_ahead =
            reader.response_read_ahead(&[gix_hash::ObjectId::from([value; 20])], u64::MAX);
        let cancel = CancellationToken::new();
        let result = reader.load_pack_index(id, &budget, &cancel).await;
        if matches!(case, "bad pack" | "bad index") {
            assert!(matches!(result, Err(Error::Corrupt { .. })), "{case}");
            assert!(
                reader
                    .runtime
                    .cached_pack_range(&reader.identity, id, 0, length)
                    .await
                    .is_none()
            );
        } else {
            result.unwrap();
            let actual = reader
                .read_pack_range(&id, 0, length, &budget, &cancel, true)
                .await
                .unwrap();
            assert_eq!(actual, bytes, "{case}");
            let usage = budget.usage().await;
            let expected = if case == "adjacent" {
                (1, index_bytes + 2 * length)
            } else {
                (2, index_bytes + length)
            };
            assert_eq!(
                (
                    usage.amount(BudgetDimension::StorageRequests),
                    usage.amount(BudgetDimension::FetchedBytes)
                ),
                expected,
                "{case}"
            );
        }
        reader.runtime.shutdown().await;
    }
}

#[tokio::test]
async fn visible_object_kinds_share_one_read_and_reject_mismatched_pack_checksums() {
    let (reader, _) = lazy_index_fixture(64).await;
    let budget = OperationBudget::new(crate::OperationLimits::default(), reader.runtime.clone());
    let cancel = CancellationToken::new();
    let lookups = reader
        .lookup_batch_from_pack_indexes(&[[1; 20], [2; 20]], &budget, &cancel)
        .await
        .unwrap();
    let [GitObjectLookup::Hit(first), GitObjectLookup::Hit(second)] = lookups.as_slice() else {
        panic!("expected two indexed objects");
    };
    let oids = [gix_hash::ObjectId::from([1; 20]); 2];
    let read = || reader.object_kinds(vec![*first; 2], &oids, 4, &budget, &cancel);
    let (left, right) = tokio::try_join!(read(), read()).unwrap();
    let blob = Some(gix_object::Kind::Blob);
    assert_eq!((left, right), (vec![blob; 2], vec![blob; 2]));
    // A single coalesced index request and one kind range. Neither body exists.
    assert_eq!(
        budget
            .usage()
            .await
            .amount(BudgetDimension::StorageRequests),
        2
    );
    let oids = [gix_hash::ObjectId::from([2; 20])];
    assert!(matches!(
        reader
            .object_kinds(vec![*second], &oids, 4, &budget, &cancel)
            .await,
        Err(Error::Corrupt {
            stage: CorruptionStage::PackIndex
        })
    ));
    reader.runtime.shutdown().await;
}

#[tokio::test]
async fn resident_packs_tell_kinds_only_with_a_sidecar() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let kinds = crab_git::encode_pack_kind_metadata(
        gix_hash::ObjectId::from([1; 20]),
        &[gix_object::Kind::Tag],
    );
    let mut packs = PackInventory::default();
    for (value, kinds) in [(1, Some(Bytes::from(kinds.unwrap()))), (2, None)] {
        let index = Bytes::from(one_object_index(value));
        let (pack, reverse) = (Bytes::from(vec![0; 100]), Bytes::from_static(b"unread"));
        let source = RemoteGitPackSource::inline(pack, index, reverse, kinds).unwrap();
        let entry = GitPackInventoryEntry {
            pack_id: MerkleHash::from([value; 32]),
            object_count: 1,
            pack_size: 100,
        };
        packs.add(entry, Some(source)).unwrap();
    }
    let reader = RemoteGitReader::new(
        Store::new(Arc::new(InMemory::new())),
        "repository",
        Arc::new(packs),
        SnapshotLookupSources::default(),
        ReaderLimits::default(),
        runtime.clone(),
        RepositoryIdentity::new("provider", "repository", 1).unwrap(),
        1,
    )
    .unwrap();
    let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
    let cancel = CancellationToken::new();
    let oids = [1, 2].map(|value| gix_hash::ObjectId::from([value; 20]));
    let locators = [1, 2].map(|value| source_locator(MerkleHash::from([value; 32]), 0, 12, 68));
    let kinds = reader.object_kinds(locators.to_vec(), &oids, 4, &budget, &cancel);
    let kinds = kinds.await.unwrap();
    runtime.shutdown().await;
    assert_eq!(kinds, [Some(gix_object::Kind::Tag), None]);
}

#[tokio::test]
async fn nearby_embedded_indexes_share_one_bounded_origin_read() {
    let (reader, window_size) = lazy_index_fixture(64).await;
    let runtime = reader.runtime.clone();
    let budget = OperationBudget::new(
        crate::OperationLimits {
            max_storage_requests: 1,
            ..Default::default()
        },
        runtime.clone(),
    );
    let result = reader
        .lookup_batch_from_pack_indexes(&[[1; 20], [2; 20]], &budget, &CancellationToken::new())
        .await;
    runtime.shutdown().await;
    let lookups = result.expect("one source window must cover both verified indexes");
    assert!(
        lookups
            .iter()
            .all(|lookup| matches!(lookup, GitObjectLookup::Hit(_)))
    );
    assert_eq!(
        budget
            .usage()
            .await
            .amount(BudgetDimension::StorageRequests),
        1
    );
    assert_eq!(
        budget.usage().await.amount(BudgetDimension::FetchedBytes),
        window_size
    );
}

#[tokio::test]
async fn embedded_index_batch_preserves_unsorted_requests_duplicates_and_misses() {
    let (reader, _) = lazy_index_fixture(64).await;
    let budget = OperationBudget::new(
        crate::OperationLimits {
            max_storage_requests: 1,
            ..Default::default()
        },
        reader.runtime.clone(),
    );
    let result = reader
        .lookup_batch_from_pack_indexes(
            &[[2; 20], [9; 20], [1; 20], [2; 20]],
            &budget,
            &CancellationToken::new(),
        )
        .await;
    reader.runtime.shutdown().await;
    let actual = result
        .unwrap()
        .into_iter()
        .map(|lookup| match lookup {
            GitObjectLookup::Hit(locator) => Some(locator.pack_id),
            GitObjectLookup::Miss => None,
            GitObjectLookup::Corrupt => panic!("verified fixture must not be corrupt"),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        actual,
        vec![
            Some(MerkleHash::from([2; 32])),
            None,
            Some(MerkleHash::from([1; 32])),
            Some(MerkleHash::from([2; 32]))
        ]
    );
}

#[tokio::test]
async fn distant_embedded_indexes_do_not_overread_the_source() {
    let gap = MAX_COALESCED_SOURCE_GAP_BYTES as usize + 1;
    let (reader, window_size) = lazy_index_fixture(gap).await;
    let budget = OperationBudget::new(crate::OperationLimits::default(), reader.runtime.clone());
    reader
        .lookup_batch_from_pack_indexes(&[[1; 20], [2; 20]], &budget, &CancellationToken::new())
        .await
        .unwrap();
    reader.runtime.shutdown().await;
    assert_eq!(
        budget.usage().await.amount(BudgetDimension::FetchedBytes),
        window_size - gap as u64
    );
}

#[tokio::test]
async fn embedded_index_window_rejects_corrupt_sibling_before_caching() {
    let (mut reader, _) = lazy_index_fixture(0).await;
    let sibling = MerkleHash::from([2; 32]);
    let mut source = RemoteGitPackSource::clone(reader.pack_source(&sibling).unwrap());
    source.lazy_index.as_mut().unwrap().index.blake3 = blake3::hash(b"wrong").to_hex().to_string();
    let inventory = Arc::make_mut(&mut reader.inventory);
    inventory.bind(&sibling, source).unwrap();
    let budget = OperationBudget::new(crate::OperationLimits::default(), reader.runtime.clone());
    let error = reader
        .lookup_batch_from_pack_indexes(&[[1; 20], [2; 20]], &budget, &CancellationToken::new())
        .await
        .expect_err("one corrupt index invalidates the whole window");
    reader.runtime.shutdown().await;
    assert!(matches!(
        error,
        Error::Corrupt {
            stage: CorruptionStage::PackIndex
        }
    ));
    assert_eq!(reader.runtime.snapshot().await.pack_index_entries, 0);
}

#[tokio::test]
async fn embedded_index_window_charges_gaps_to_the_byte_budget() {
    let (reader, window_size) = lazy_index_fixture(64).await;
    let budget = OperationBudget::new(
        crate::OperationLimits {
            max_fetched_bytes: window_size - 1,
            ..Default::default()
        },
        reader.runtime.clone(),
    );
    let result = reader
        .lookup_batch_from_pack_indexes(&[[1; 20], [2; 20]], &budget, &CancellationToken::new())
        .await;
    reader.runtime.shutdown().await;
    assert!(
        result.is_err(),
        "coalescing must not hide overread from admission"
    );
    assert_eq!(reader.runtime.snapshot().await.pack_index_entries, 0);
}

#[tokio::test]
async fn embedded_index_windows_keep_participant_budgets_independent() {
    let (reader, window_size) = lazy_index_fixture(64).await;
    let tight = OperationBudget::new(
        crate::OperationLimits {
            max_fetched_bytes: window_size - 1,
            ..Default::default()
        },
        reader.runtime.clone(),
    );
    let generous = OperationBudget::new(crate::OperationLimits::default(), reader.runtime.clone());
    let cancel = CancellationToken::new();
    // Plan before either producer runs so both callers name the same cold window.
    let packs = reader.inventory.packs().copied().collect::<Vec<_>>();
    let mut first = reader
        .plan_pack_index_reads(packs.clone(), &cancel)
        .unwrap();
    let mut second = reader.plan_pack_index_reads(packs, &cancel).unwrap();
    assert_eq!(first.len(), 1);
    let (limited, accepted) = tokio::join!(
        reader.load_pack_index_read(first.remove(0), &tight, &cancel),
        reader.load_pack_index_read(second.remove(0), &generous, &cancel),
    );
    reader.runtime.shutdown().await;
    assert!(limited.is_err());
    assert_eq!(accepted.unwrap().len(), 2);
    assert_eq!(
        generous.usage().await.amount(BudgetDimension::FetchedBytes),
        window_size
    );
}

#[tokio::test]
async fn large_batch_lookup_uses_cached_pack_index_locations() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
    let pack_id = MerkleHash::from_hex(&"11".repeat(32)).expect("pack hash");
    let oid = |value: u8| gix_hash::ObjectId::from([value; 20]);
    runtime
        .insert_pack_index(
            crate::runtime::PackIndexCacheKey::new(&identity, pack_id),
            Arc::new(PackIndex {
                _reservation: None,
                object_ids: vec![oid(1)],
                pack_offsets: vec![100],
                crc32: vec![11],
                offset_order: vec![0],
                pack_data_end: 200,
                pack_checksum: [0; 20],
                external_delta_bases: Vec::new(),
                kinds: Default::default(),
                source_bytes: 1,
            }),
        )
        .await;
    let store = Store::new(Arc::new(InMemory::new()));
    let reader = RemoteGitReader::from_pinned(
        store,
        "repository",
        [GitPackInventoryEntry {
            pack_id,
            object_count: 1,
            pack_size: 220,
        }],
        ReaderLimits::default(),
        Arc::clone(&runtime),
        identity.clone(),
        1,
    )
    .expect("reader");
    let budget = OperationBudget::new(crate::OperationLimits::default(), runtime);
    let lookups = reader
        .lookup_batch_from_pack_indexes(&[[1; 20]], &budget, &CancellationToken::new())
        .await
        .expect("pack-index lookup");

    assert!(matches!(
        lookups.as_slice(),
        [GitObjectLookup::Hit(GitObjectLocator {
            pack_id: actual_pack,
            location: GitObjectLocation {
                pack_offset: 100,
                entry_len: 100,
                crc32: 11,
            },
            ..
        })] if *actual_pack == pack_id
    ));
}

#[tokio::test]
async fn frontier_admission_limits_index_probe_to_admitted_sources() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
    let admitted_pack = MerkleHash::from_hex(&"11".repeat(32)).expect("admitted pack");
    let unadmitted_pack = MerkleHash::from_hex(&"22".repeat(32)).expect("unadmitted pack");
    let oid = [1; 20];
    runtime
        .insert_pack_index(
            crate::runtime::PackIndexCacheKey::new(&identity, admitted_pack),
            Arc::new(PackIndex {
                _reservation: None,
                object_ids: vec![gix_hash::ObjectId::from(oid)],
                pack_offsets: vec![100],
                crc32: vec![11],
                offset_order: vec![0],
                pack_data_end: 200,
                pack_checksum: [0; 20],
                external_delta_bases: Vec::new(),
                kinds: Default::default(),
                source_bytes: 1,
            }),
        )
        .await;
    let mut inventory = PackInventory::of(
        [admitted_pack, unadmitted_pack].map(|pack_id| GitPackInventoryEntry {
            pack_id,
            object_count: 1,
            pack_size: 220,
        }),
        HashMap::new(),
    );
    Arc::make_mut(&mut inventory)
        .place([(oid, admitted_pack)])
        .unwrap();
    let reader = RemoteGitReader::new(
        Store::new(Arc::new(InMemory::new())),
        "repository",
        inventory,
        SnapshotLookupSources::default().with_inline_locators(HashMap::new()),
        ReaderLimits::default(),
        Arc::clone(&runtime),
        identity,
        1,
    )
    .expect("reader");
    let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
    let lookups = reader
        .lookup_batch_for_read(
            &GitObjectLocatorSession::without_catalog(),
            &[oid],
            &budget,
            &CancellationToken::new(),
        )
        .await
        .expect("admitted lookup");

    assert!(matches!(
        lookups.as_slice(),
        [GitObjectLookup::Hit(GitObjectLocator { pack_id, .. })]
            if *pack_id == admitted_pack
    ));
    runtime.shutdown().await;
}

/// A reader of two packs whose indexes are in memory: object 1 is whole in the second,
/// but objects 1 and 3 are deltas against another pack in the first.
async fn reader_with_external_deltas() -> (RemoteGitReader, OperationBudget, [MerkleHash; 2]) {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
    let packs = ["11", "22"].map(|id| MerkleHash::from_hex(&id.repeat(32)).expect("pack hash"));
    let [whole, base, delta] = [1, 2, 3].map(|value| gix_hash::ObjectId::from([value; 20]));
    for (pack_id, object_ids, external_delta_bases) in [
        (
            packs[0],
            vec![whole, delta],
            vec![(whole, base), (delta, base)],
        ),
        (packs[1], vec![whole], Vec::new()),
    ] {
        let count = object_ids.len() as u32;
        runtime
            .insert_pack_index(
                crate::runtime::PackIndexCacheKey::new(&identity, pack_id),
                Arc::new(PackIndex {
                    _reservation: None,
                    object_ids,
                    pack_offsets: (1..=count).map(|entry| u64::from(entry) * 100).collect(),
                    crc32: vec![11; count as usize],
                    offset_order: (0..count).collect(),
                    pack_data_end: u64::from(count + 1) * 100,
                    pack_checksum: [0; 20],
                    external_delta_bases,
                    kinds: Default::default(),
                    source_bytes: 1,
                }),
            )
            .await;
    }
    let reader = RemoteGitReader::from_pinned(
        Store::new(Arc::new(InMemory::new())),
        "repository",
        packs.map(|pack_id| GitPackInventoryEntry {
            pack_id,
            object_count: 1,
            pack_size: 320,
        }),
        ReaderLimits::default(),
        Arc::clone(&runtime),
        identity,
        1,
    )
    .expect("reader");
    let budget = OperationBudget::new(crate::OperationLimits::default(), runtime);
    (reader, budget, packs)
}

#[tokio::test]
async fn pack_index_lookup_prefers_a_self_contained_duplicate() {
    let (reader, budget, [_, whole_pack]) = reader_with_external_deltas().await;

    let lookups = reader
        .lookup_batch_from_pack_indexes(&[[1; 20]], &budget, &CancellationToken::new())
        .await
        .expect("pack-index lookup");

    assert!(matches!(
        lookups.as_slice(),
        [GitObjectLookup::Hit(GitObjectLocator {
            pack_id,
            metadata: crab_metadata::git_object_locator::GitObjectMetadata {
                delta_base_oid: None,
                ..
            },
            ..
        })] if *pack_id == whole_pack
    ));
}

#[tokio::test]
async fn resident_indexes_leave_entries_open_that_need_another_pack() {
    let (reader, _, [_, whole_pack]) = reader_with_external_deltas().await;
    let mut lookups = vec![GitObjectLookup::Miss; 2];

    reader
        .fill_from_resident_indexes(&mut lookups, &[[1; 20], [3; 20]], &CancellationToken::new())
        .await
        .expect("resident lookup");

    assert!(matches!(
        lookups.as_slice(),
        [GitObjectLookup::Hit(found), GitObjectLookup::Miss] if found.pack_id == whole_pack
    ));
}

#[tokio::test]
async fn a_pack_is_exact_only_with_all_its_bases_and_nothing_else() {
    let runtime = Arc::new(RemoteGitRuntime::default());
    let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
    let [object, other, base] = [1, 2, 3].map(|byte| gix_hash::ObjectId::from([byte; 20]));
    let [complete, thin] = [0x33, 0x44].map(|byte| MerkleHash::from([byte; 32]));
    for (pack_id, external_delta_bases) in [(complete, Vec::new()), (thin, vec![(other, base)])] {
        let index = PackIndex {
            _reservation: None,
            object_ids: vec![object, other],
            pack_offsets: vec![100, 150],
            crc32: vec![11, 12],
            offset_order: vec![0, 1],
            pack_data_end: 200,
            pack_checksum: [7; 20],
            external_delta_bases,
            kinds: Default::default(),
            source_bytes: 1,
        };
        let key = crate::runtime::PackIndexCacheKey::new(&identity, pack_id);
        runtime.insert_pack_index(key, Arc::new(index)).await;
    }
    let reader = RemoteGitReader::from_pinned(
        Store::new(Arc::new(InMemory::new())),
        "repository",
        [complete, thin].map(|pack_id| GitPackInventoryEntry {
            pack_id,
            object_count: 2,
            pack_size: 220,
        }),
        ReaderLimits::default(),
        Arc::clone(&runtime),
        identity,
        1,
    )
    .expect("reader");
    let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
    let cancellation = CancellationToken::new();

    for (pack_id, objects, expected) in [
        (complete, vec![other, object], Some([7; 20])),
        (complete, vec![object], None),
        (complete, vec![object, base], None),
        (thin, vec![other, object], None),
    ] {
        let pack = reader.pack_of_exact_objects(pack_id, &objects, &budget, &cancellation);
        let pack = pack.await.expect("pack index");
        assert_eq!(pack, expected, "{pack_id} {objects:?}");
    }
    runtime.shutdown().await;
}

#[tokio::test]
async fn a_pack_whose_index_is_read_alone_is_exact_only_if_it_is_known_to_have_its_bases() {
    let (mut reader, _) = lazy_index_fixture(0).await;
    let pack_id = MerkleHash::from([1; 32]);
    let objects = [gix_hash::ObjectId::from([1; 20])];
    let budget = OperationBudget::new(crate::OperationLimits::default(), reader.runtime.clone());
    let cancellation = CancellationToken::new();
    let mut found = Vec::new();
    for lacks_bases in [Some(false), Some(true), None] {
        let mut source = RemoteGitPackSource::clone(reader.pack_source(&pack_id).unwrap());
        let lazy = source.lazy_index.as_mut().unwrap();
        let kinds = lazy.kinds.take().zip(lacks_bases);
        lazy.kinds = kinds.map(|(kinds, lacks_bases)| LazyPackKinds {
            lacks_bases,
            ..kinds
        });
        let inventory = Arc::make_mut(&mut reader.inventory);
        inventory.bind(&pack_id, source).unwrap();
        let pack = reader.pack_of_exact_objects(pack_id, &objects, &budget, &cancellation);
        found.push(pack.await.unwrap().is_some());
    }
    reader.runtime.shutdown().await;
    assert_eq!(found, [true, false, false]);
}

#[tokio::test]
async fn large_batch_prefers_catalog_and_falls_back_for_catalog_misses() {
    let store: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let pack_id = MerkleHash::from_hex(&"11".repeat(32)).expect("pack hash");
    let pack_index_hash = MerkleHash::from_hex(&"22".repeat(32)).expect("index hash");
    let pack = GitPackLocatorRecord {
        pack_id,
        committed_generation: 1,
        pack_index_hash,
        object_count: 2,
        pack_size: 220,
    };
    let catalog_oid = [1; 20];
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open catalog writer");
    let binding = writer.bind_packs(&[pack]).await.expect("bind pack")[0];
    writer
        .write_locations(
            binding,
            &[GitObjectLocatorEntry {
                oid: catalog_oid,
                location: GitObjectLocation {
                    pack_offset: 12,
                    entry_len: 96,
                    crc32: 7,
                },
                metadata: Default::default(),
            }],
        )
        .await
        .expect("write catalog row");
    writer.flush_objects().await.expect("flush catalog row");
    writer
        .set_coverage(GitLocatorCoverage {
            generation: pack.committed_generation,
            pack_index_hash,
        })
        .await
        .expect("publish catalog coverage");
    writer.close().await.expect("close catalog writer");

    let session = GitObjectLocatorSession::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open catalog reader");
    assert!(session.is_available());
    assert_eq!(
        session.coverage(),
        Some(GitLocatorCoverage {
            generation: pack.committed_generation,
            pack_index_hash,
        })
    );

    let runtime = Arc::new(RemoteGitRuntime::default());
    let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
    runtime
        .insert_pack_index(
            crate::runtime::PackIndexCacheKey::new(&identity, pack_id),
            Arc::new(PackIndex {
                _reservation: None,
                object_ids: vec![gix_hash::ObjectId::from([2; 20])],
                pack_offsets: vec![100],
                crc32: vec![11],
                offset_order: vec![0],
                pack_data_end: 200,
                pack_checksum: [0; 20],
                external_delta_bases: Vec::new(),
                kinds: Default::default(),
                source_bytes: 1,
            }),
        )
        .await;
    let reader = RemoteGitReader::from_pinned(
        Store::new(Arc::clone(&store)),
        "org/repo",
        [GitPackInventoryEntry {
            pack_id,
            object_count: pack.object_count,
            pack_size: pack.pack_size,
        }],
        ReaderLimits::default(),
        Arc::clone(&runtime),
        identity,
        pack.committed_generation,
    )
    .expect("reader");
    let budget = OperationBudget::new(crate::OperationLimits::default(), runtime);
    let catalog_request = vec![catalog_oid; PACK_INDEX_LOOKUP_MIN_OBJECTS];
    let catalog_lookups = reader
        .lookup_batch_for_read(
            &session,
            &catalog_request,
            &budget,
            &CancellationToken::new(),
        )
        .await
        .expect("catalog lookup");
    assert!(
        catalog_lookups
            .iter()
            .all(|lookup| matches!(lookup, GitObjectLookup::Hit(_)))
    );
    let catalog_oids = vec![gix_hash::ObjectId::from(catalog_oid); PACK_INDEX_LOOKUP_MIN_OBJECTS];
    let catalog_locators = reader
        .lookup_packed_locators_with_session(
            &session,
            &catalog_oids,
            &budget,
            &CancellationToken::new(),
        )
        .await
        .expect("packed locator lookup");
    assert_eq!(catalog_locators.len(), catalog_oids.len());
    assert!(catalog_locators.iter().all(|locator| {
        locator.pack_id == pack_id
            && locator.location.pack_offset == 12
            && locator.location.entry_len == 96
    }));

    let fallback_request = vec![[2; 20]; PACK_INDEX_LOOKUP_MIN_OBJECTS];
    let fallback_lookups = reader
        .lookup_batch_for_read(
            &session,
            &fallback_request,
            &budget,
            &CancellationToken::new(),
        )
        .await
        .expect("pack-index fallback lookup");
    assert!(
        fallback_lookups
            .iter()
            .all(|lookup| matches!(lookup, GitObjectLookup::Hit(_)))
    );
    session.close().await.expect("close catalog reader");
}

#[tokio::test]
async fn journal_overlay_miss_searches_the_bounded_pack_tail_first() {
    let store: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let base_pack_id = MerkleHash::from_hex(&"11".repeat(32)).expect("base pack hash");
    let tail_pack_id = MerkleHash::from_hex(&"33".repeat(32)).expect("tail pack hash");
    let pack_index_hash = MerkleHash::from_hex(&"22".repeat(32)).expect("index hash");
    let base_pack = GitPackLocatorRecord {
        pack_id: base_pack_id,
        committed_generation: 1,
        pack_index_hash,
        object_count: 1,
        pack_size: 220,
    };
    let mut writer = GitObjectLocatorWriter::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open catalog writer");
    writer.bind_packs(&[base_pack]).await.expect("bind pack");
    writer
        .set_coverage(GitLocatorCoverage {
            generation: 1,
            pack_index_hash,
        })
        .await
        .expect("publish catalog coverage");
    writer.close().await.expect("close catalog writer");
    let session = GitObjectLocatorSession::open(Arc::clone(&store), "org/repo")
        .await
        .expect("open catalog reader");

    let runtime = Arc::new(RemoteGitRuntime::default());
    let identity = RepositoryIdentity::new("provider", "repository", 1).expect("identity");
    runtime
        .insert_pack_index(
            crate::runtime::PackIndexCacheKey::new(&identity, tail_pack_id),
            Arc::new(PackIndex {
                _reservation: None,
                object_ids: vec![gix_hash::ObjectId::from([2; 20])],
                pack_offsets: vec![100],
                crc32: vec![11],
                offset_order: vec![0],
                pack_data_end: 200,
                pack_checksum: [0; 20],
                external_delta_bases: Vec::new(),
                kinds: Default::default(),
                source_bytes: 1,
            }),
        )
        .await;
    let base_inventory = GitPackInventoryEntry {
        pack_id: base_pack_id,
        object_count: 1,
        pack_size: 220,
    };
    let tail_inventory = GitPackInventoryEntry {
        pack_id: tail_pack_id,
        object_count: 1,
        pack_size: 220,
    };
    let mut inventory = PackInventory::of([base_inventory, tail_inventory], HashMap::new());
    Arc::make_mut(&mut inventory)
        .prefer([tail_pack_id])
        .unwrap();
    let reader = RemoteGitReader::new(
        Store::new(Arc::clone(&store)),
        "org/repo",
        inventory,
        SnapshotLookupSources::default(),
        ReaderLimits::default(),
        Arc::clone(&runtime),
        identity.clone(),
        1,
    )
    .expect("reader");
    let budget = OperationBudget::new(crate::OperationLimits::default(), Arc::clone(&runtime));
    let lookups = reader
        .lookup_batch_for_read(&session, &[[2; 20]], &budget, &CancellationToken::new())
        .await
        .expect("tail lookup");

    assert!(matches!(
        lookups.as_slice(),
        [GitObjectLookup::Hit(GitObjectLocator { pack_id, .. })] if *pack_id == tail_pack_id
    ));
    let misses = reader
        .lookup_batch_for_read(&session, &[[4; 20]], &budget, &CancellationToken::new())
        .await
        .expect("catalog and tail miss");
    assert!(matches!(misses.as_slice(), [GitObjectLookup::Miss]));

    let mut inventory = PackInventory::of([base_inventory], HashMap::new());
    Arc::make_mut(&mut inventory).prefer([]).unwrap();
    let exact_reader = RemoteGitReader::new(
        Store::new(Arc::clone(&store)),
        "org/repo",
        inventory,
        SnapshotLookupSources::default(),
        ReaderLimits::default(),
        Arc::clone(&runtime),
        identity,
        1,
    )
    .expect("exact catalog reader");
    let exact_misses = exact_reader
        .lookup_batch_for_read(
            &session,
            &vec![[4; 20]; PACK_INDEX_LOOKUP_MIN_OBJECTS],
            &budget,
            &CancellationToken::new(),
        )
        .await
        .expect("exact catalog miss");
    assert!(
        exact_misses
            .iter()
            .all(|lookup| matches!(lookup, GitObjectLookup::Miss))
    );
    session.close().await.expect("close catalog reader");
    runtime.shutdown().await;
}

#[test]
fn collects_each_missing_delta_base_once_across_requested_objects() {
    let oid = |value: u8| gix_hash::ObjectId::from([value; 20]);
    let entry = |value: u8, base: Option<u8>| {
        let base_oid = base.map(oid);
        RemoteGitPackedEntry {
            pack_id: MerkleHash::default(),
            base_locator: base.map(|base| GitObjectLocator {
                ordinal: 0,
                pack_id: MerkleHash::default(),
                location: GitObjectLocation {
                    pack_offset: u64::from(base),
                    entry_len: 1,
                    crc32: 0,
                },
                metadata: Default::default(),
            }),
            oid: oid(value),
            pack_offset: u64::from(value),
            header: base_oid.map_or(Header::Blob, |base_id| Header::RefDelta { base_id }),
            decompressed_size: 1,
            header_size: 1,
            base_oid,
            bytes: Bytes::new(),
            has_outside_base: false,
        }
    };
    let entries = HashMap::from([
        ((MerkleHash::default(), 1), entry(1, Some(2))),
        ((MerkleHash::default(), 2), entry(2, Some(3))),
        ((MerkleHash::default(), 4), entry(4, Some(3))),
    ]);
    let mut visited = HashMap::new();
    let mut missing = Vec::new();
    for requested in [(MerkleHash::default(), 1), (MerkleHash::default(), 4)] {
        collect_missing_delta_bases(
            requested,
            0,
            &entries,
            &HashMap::new(),
            &mut visited,
            &mut missing,
            128,
        )
        .expect("delta dependency walk");
    }

    let mut missing = missing.into_iter().map(|(oid, _)| oid).collect::<Vec<_>>();
    missing.sort_unstable();
    missing.dedup();
    assert_eq!(missing, [oid(3)]);
}
