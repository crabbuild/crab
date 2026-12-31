use super::*;
use crab_storage::StoreLayout;
use object_store::memory::InMemory;
use std::io::Write as _;

#[tokio::test]
async fn layered_git_reads_verify_final_oid_before_accepting_edge_bytes() {
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    use crab_storage::cdn::{CdnAccess, CdnConsumer, CdnProfile, CdnRoute, CdnTransport};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tracing_subscriber::{Layer, layer::Context, prelude::*};

    struct VerifiedPayloads(Arc<AtomicUsize>);

    impl<S: tracing::Subscriber> Layer<S> for VerifiedPayloads {
        fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
            let metadata = event.metadata();
            if metadata.target() == "crab_storage::cdn::transfer"
                && metadata.fields().field("status").is_none()
            {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    let hash_blob = |data: &[u8]| {
        gix_object::compute_hash(gix_hash::Kind::Sha1, gix_object::Kind::Blob, data).unwrap()
    };
    let base = b"hello world";
    let expected = b"hello worldQJ\xa8\x8e\x06Y\x07H";
    let base_oid = hash_blob(base);
    let oid = hash_blob(expected);
    let mut base_entry = Vec::new();
    Header::Blob
        .write_to(base.len() as u64, &mut base_entry)
        .unwrap();
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(base).unwrap();
    base_entry.extend(encoder.finish().unwrap());

    // Both zlib streams have the same packed length and CRC, but yield different Git blobs.
    let encode_delta = |compressed: &[u8]| {
        let mut entry = Vec::new();
        Header::RefDelta { base_id: base_oid }
            .write_to(13, &mut entry)
            .unwrap();
        entry.extend(compressed);
        entry
    };
    let valid = encode_delta(
        b"\x78\x9c\xe3\x16\x9e\xc0\xcd\x11\xe8\xb5\xa2\x8f\x2d\x92\xdd\x03\x00\x15\x23\x03\x41",
    );
    let invalid = encode_delta(
        b"\x78\x9c\xe3\x16\x9e\xc0\xcd\x61\x74\x6c\xda\xc7\x59\xce\xf1\x9e\x00\x1b\xd1\x04\xc6",
    );
    let crc = gix_features::hash::crc32(&valid);
    assert_eq!(valid.len(), invalid.len());
    assert_eq!(crc, gix_features::hash::crc32(&invalid));
    let mut pack = b"PACK\0\0\0\x02\0\0\0\x02".to_vec();
    let base_offset = pack.len() as u64;
    pack.extend(&base_entry);
    let entry_offset = pack.len() as u64;
    pack.extend(&valid);
    pack.extend_from_slice(&Sha1::digest(&pack));
    let pack_id = MerkleHash::from_hex(&blake3::hash(&pack).to_hex()).unwrap();
    let pack_size = pack.len() as u64;
    let mut layer = b"layer".to_vec();
    let object_offset = layer.len() as u64;
    layer.extend(pack);
    let index_offset = layer.len() as u64;
    layer.extend(b"ir");
    let size = layer.len() as u64;
    let target = [1; 32];
    let origin = Store::new(Arc::new(InMemory::new())).with_target_identity(target);
    let layout = StoreLayout::new(origin, "repository".to_owned());
    let path = layout.capsule_pack_layer_path(&blake3::hash(&layer).to_hex());
    layout
        .store()
        .create_strict(&path, Bytes::from(layer))
        .await
        .unwrap();
    let sidecar = |offset, data: &[u8]| RemoteGitSidecarRange {
        offset,
        length: 1,
        blake3: blake3::hash(data).to_hex().to_string(),
    };
    let source = RemoteGitPackSource::embedded_lazy_index(
        path.clone(),
        object_offset,
        pack_size,
        size,
        sidecar(index_offset, b"i"),
        sidecar(index_offset + 1, b"r"),
    )
    .unwrap();
    let locate = |offset, bytes: &[u8]| GitObjectLocator {
        ordinal: 0,
        pack_id,
        location: GitObjectLocation {
            pack_offset: offset,
            entry_len: bytes.len() as u64,
            crc32: gix_features::hash::crc32(bytes),
        },
        metadata: Default::default(),
    };
    let end = object_offset + entry_offset + valid.len() as u64 - 1;
    enum Read {
        Point,
        Coalesced,
        Dependency,
    }
    for (read, edge_bytes, expected_requests, budget_exhausted) in [
        (Read::Point, Some(&valid), 2, false),
        (Read::Point, Some(&invalid), 3, false),
        (Read::Point, None, 1, false),
        (Read::Point, Some(&valid), 1, true),
        (Read::Coalesced, Some(&valid), 1, false),
        (Read::Coalesced, Some(&invalid), 2, false),
        (Read::Coalesced, None, 1, false),
        (Read::Coalesced, Some(&valid), 1, true),
        (Read::Dependency, Some(&valid), 2, false),
    ] {
        let coalesced = matches!(read, Read::Coalesced);
        let expected_observations = if budget_exhausted || edge_bytes != Some(&valid) {
            0
        } else if matches!(read, Read::Dependency) {
            2
        } else {
            1
        };
        let observations = Arc::new(AtomicUsize::new(0));
        let dispatch = tracing::Dispatch::new(
            tracing_subscriber::registry().with(VerifiedPayloads(observations.clone())),
        );
        let _trace = tracing::dispatcher::set_default(&dispatch);
        let start = object_offset + if coalesced { base_offset } else { entry_offset };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let transport = CdnTransport::loopback_fixture(listener.local_addr().unwrap()).unwrap();
        let request_key = path.clone();
        let denied = edge_bytes.is_none();
        let partial = |start, end, body: &[u8]| {
            let headers = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{size}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len(),
            );
            [headers.as_bytes(), body].concat()
        };
        let response = match edge_bytes {
            Some(bytes) if coalesced => {
                partial(start, end, &[base_entry.as_slice(), bytes].concat())
            }
            Some(bytes) => partial(start, end, bytes),
            None => {
                b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            }
        };
        let mut responses = vec![(start, end, response)];
        if matches!(read, Read::Dependency) {
            let start = object_offset + base_offset;
            let end = start + base_entry.len() as u64 - 1;
            responses.push((start, end, partial(start, end, &base_entry)));
        }
        let edge = tokio::spawn(async move {
            // Hold sockets until all ranges arrive so reuse cannot depend on
            // whether the client has already observed the previous TCP close.
            let mut sockets = Vec::new();
            for (start, end, response) in responses {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut request = String::new();
                while !request.ends_with("\r\n\r\n") {
                    assert_ne!(socket.read_line(&mut request).await.unwrap(), 0);
                }
                assert!(request.starts_with(&format!("GET /{request_key} HTTP/1.1\r\n")));
                assert!(
                    request
                        .to_ascii_lowercase()
                        .contains(&format!("range: bytes={start}-{end}\r\n"))
                );
                socket.write_all(&response).await.unwrap();
                sockets.push(socket);
            }
        });
        let store = layout
            .store()
            .clone()
            .with_cdn_route(
                CdnRoute::new(
                    target,
                    layout.repo_prefix().to_owned(),
                    None,
                    CdnAccess::Public,
                    transport,
                    Duration::from_secs(2),
                )
                .for_consumer(CdnConsumer::Cli, CdnProfile::Direct),
            )
            .unwrap();
        // Keep the verified base cache while making origin ranges exact.
        // A speculative pack window could otherwise satisfy the fallback
        // without a distinct on-wire request for the corrupt edge entry.
        let runtime = Arc::new(
            RemoteGitRuntime::new(
                crate::RuntimeOptions {
                    max_object_cache_bytes: crate::runtime::PACK_WINDOW_BYTES as usize - 1,
                    ..Default::default()
                },
                Arc::new(crate::NoopMetrics),
            )
            .unwrap(),
        );
        let reader = Arc::new(
            RemoteGitReader::new(
                store,
                layout.repo_prefix(),
                PackInventory::of(
                    [GitPackInventoryEntry {
                        pack_id,
                        pack_size,
                        object_count: 2,
                    }],
                    HashMap::from([(pack_id, source.clone())]),
                ),
                SnapshotLookupSources::default().with_inline_locators(HashMap::from([
                    (
                        base_oid.as_bytes().try_into().unwrap(),
                        locate(base_offset, &base_entry),
                    ),
                    (
                        oid.as_bytes().try_into().unwrap(),
                        locate(entry_offset, &valid),
                    ),
                ])),
                ReaderLimits::default(),
                runtime.clone(),
                RepositoryIdentity::new("provider", "repository", 1).unwrap(),
                1,
            )
            .unwrap(),
        );
        let mut limits = crate::OperationLimits::default();
        if budget_exhausted {
            limits.max_inflated_bytes = 1;
        }
        let budget = OperationBudget::new(limits, runtime.clone());
        let session = GitObjectLocatorSession::without_catalog();
        let cancel = CancellationToken::new();
        let result = match read {
            Read::Coalesced => {
                reader
                    .read_many_with_session(&session, &[oid, base_oid, oid], 2, &budget, &cancel)
                    .await
            }
            Read::Dependency => {
                reader
                    .read_many_with_session(&session, &[oid], 2, &budget, &cancel)
                    .await
            }
            Read::Point => reader
                .read_with_session(&session, oid, &budget, &cancel)
                .await
                .map(|result| vec![result]),
        };
        assert_eq!(observations.load(Ordering::Relaxed), expected_observations);
        if denied {
            assert!(crab_storage::store::cdn_read_rejection(&result.unwrap_err()).is_some());
        } else if budget_exhausted {
            assert!(matches!(
                result,
                Err(Error::LimitExceeded {
                    limit: "inflated bytes",
                    ..
                })
            ));
        } else {
            let contents = result.unwrap();
            let payloads = contents
                .iter()
                .map(|object| object.data.as_ref())
                .collect::<Vec<_>>();
            let wanted = if coalesced {
                vec![expected.as_slice(), base.as_slice(), expected.as_slice()]
            } else {
                vec![expected.as_slice()]
            };
            assert_eq!(payloads, wanted);
            if matches!(read, Read::Point) && edge_bytes == Some(&valid) {
                let cached = reader
                    .read_with_session(&session, oid, &budget, &cancel)
                    .await
                    .unwrap();
                assert_eq!(cached.data.as_ref(), expected);
                assert_eq!(
                    observations.load(Ordering::Relaxed),
                    expected_observations + 1
                );
            }
        }
        let usage = budget.usage().await;
        assert_eq!(
            usage.amount(BudgetDimension::StorageRequests),
            expected_requests
        );
        if coalesced && !denied && !budget_exhausted {
            let batch_inflated = base.len() as u64 + 13 + expected.len() as u64;
            assert_eq!(
                usage.amount(BudgetDimension::InflatedBytes),
                batch_inflated * expected_requests,
            );
        }
        tokio::time::timeout(Duration::from_secs(2), edge)
            .await
            .unwrap()
            .unwrap();
        runtime.shutdown().await;
    }
}
