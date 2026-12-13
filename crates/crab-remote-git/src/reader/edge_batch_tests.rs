use super::*;
use std::time::Duration;

use crab_storage::StoreLayout;
use crab_storage::cdn::{CdnAccess, CdnRoute, CdnTransport};
use object_store::memory::InMemory;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::test]
async fn packed_batch_denial_wins_over_a_recoverable_sibling() {
    let target = [1; 32];
    let origin = Store::new(Arc::new(InMemory::new())).with_target_identity(target);
    let layout = StoreLayout::new(origin, "repository".to_owned());
    let mut inventory = Vec::new();
    let mut requested = Vec::new();
    let mut locators = HashMap::new();
    let mut sources = HashMap::new();
    let sidecar = |offset| RemoteGitSidecarRange {
        offset,
        length: 1,
        blake3: "a".repeat(64),
    };
    for (digit, oid_byte) in [('1', 1), ('2', 2)] {
        let hash = digit.to_string().repeat(64);
        let pack_id = MerkleHash::from_hex(&hash).unwrap();
        let path = layout.capsule_pack_layer_path(&hash);
        let oid = [oid_byte; 20];
        requested.push(gix_hash::ObjectId::from(oid));
        inventory.push(GitPackInventoryEntry {
            pack_id,
            pack_size: 45,
            object_count: 1,
        });
        locators.insert(
            oid,
            GitObjectLocator {
                ordinal: 0,
                pack_id,
                location: GitObjectLocation {
                    pack_offset: 12,
                    entry_len: 10,
                    crc32: 0,
                },
                metadata: Default::default(),
            },
        );
        sources.insert(
            pack_id,
            RemoteGitPackSource::embedded_lazy_index(path, 1, 45, 50, sidecar(46), sidecar(47))
                .unwrap(),
        );
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let transport = CdnTransport::loopback_fixture(listener.local_addr().unwrap()).unwrap();
    let edge = tokio::spawn(async move {
        let mut requests = Vec::new();
        for _ in 0..2 {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let mut request = String::new();
            while !request.ends_with("\r\n\r\n") {
                assert_ne!(socket.read_line(&mut request).await.unwrap(), 0);
            }
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("range: bytes=13-22\r\n")
            );
            requests.push(socket);
        }
        requests[0].write_all(
            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        ).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        requests[1]
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
    });
    let store = layout
        .store()
        .clone()
        .with_cdn_route(CdnRoute::new(
            target,
            layout.repo_prefix().to_owned(),
            None,
            CdnAccess::Public,
            transport,
            Duration::from_secs(2),
        ))
        .unwrap();
    let runtime = Arc::new(RemoteGitRuntime::default());
    let reader = Arc::new(
        RemoteGitReader::from_pinned_with_preferred_pack_indexes(
            store,
            layout.repo_prefix(),
            inventory,
            SnapshotLookupSources::default()
                .with_inline_locators(locators)
                .with_pack_sources(sources),
            ReaderLimits::default(),
            runtime.clone(),
            RepositoryIdentity::new("provider", "repository", 1).unwrap(),
            1,
        )
        .unwrap(),
    );
    let budget = OperationBudget::new(crate::OperationLimits::default(), runtime.clone());
    let error = reader
        .read_many_with_session(
            &GitObjectLocatorSession::without_catalog(),
            &requested,
            2,
            &budget,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        crab_storage::store::cdn_read_rejection(&error),
        Some(crab_storage::StorageError::Forbidden { .. })
    ));
    assert_eq!(
        budget
            .usage()
            .await
            .amount(BudgetDimension::StorageRequests),
        2
    );
    tokio::time::timeout(Duration::from_secs(2), edge)
        .await
        .unwrap()
        .unwrap();
    runtime.shutdown().await;
}
