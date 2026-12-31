use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use crab_metadata::capsule_protocol::{
    CapsuleGitPack, CapsulePointer, LayeredCheckpoint, PackLayer, PointerCatalog, RootRecord,
    load_root,
};
use crab_storage::cdn::{
    CdnAccess, CdnCredential, CdnCredentials, CdnReadFamily, CdnRoute, CdnTransport,
};
use object_store::memory::InMemory;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};

use super::*;
use crate::cmd::doctor::CheckStatus;

struct Viewer(SystemTime);

#[async_trait::async_trait]
impl CdnCredentials for Viewer {
    async fn credential(
        &self,
        key: &ObjectPath,
        rejected: Option<u64>,
    ) -> crab_storage::Result<Option<CdnCredential>> {
        assert!(key.as_ref().starts_with("replica/org/repo/v2/capsules/"));
        assert_eq!(rejected, None);
        Ok(Some(
            CdnCredential::bearer(0, "fixture-token".into()).with_expiration(self.0),
        ))
    }
}

async fn populated_store(
    route: CdnRoute,
    actual_origin_bytes: Bytes,
) -> (ReadStoreSelection, String) {
    let store = Store::new(Arc::new(InMemory::new()))
        .with_target_identity([7; 32])
        .with_cdn_route(route)
        .unwrap();
    let prefix = "replica/org/repo";
    let layout = StoreLayout::new(store.clone(), prefix.into());
    let initial =
        RootRecord::encode(RepositoryRoot::initial(&"1".repeat(64), "refs/heads/main").unwrap())
            .unwrap();
    let digest = blake3::hash(b"good").to_hex().to_string();
    let transaction = "2".repeat(64);
    let pointer = CapsulePointer::new(
        &digest,
        4,
        2,
        2,
        "3".repeat(64),
        0,
        vec![transaction.clone()],
        initial.digest(),
    )
    .unwrap();
    let next = initial
        .root()
        .advance(
            initial.digest(),
            Default::default(),
            Default::default(),
            vec![pointer],
            &transaction,
        )
        .unwrap();
    let path = layout.capsule_path(&digest);
    store.put(&path, actual_origin_bytes).await.unwrap();
    store
        .put(
            &layout.capsule_root_path(),
            RootRecord::encode(next).unwrap().bytes().clone(),
        )
        .await
        .unwrap();
    let capsule_root = load_root(&layout).await.unwrap();
    let store = crate::storage::Store::from_storage(store);
    (
        ReadStoreSelection {
            view_retention: None,
            router: crate::storage::StoreLayout::new(store.clone(), prefix.into()),
            store,
            source: ReadSource::Replica {
                name: "west".into(),
            },
            capsule_root,
        },
        path.to_string(),
    )
}

#[tokio::test]
async fn selects_a_pack_layer_from_an_authenticated_native_checkpoint() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let store = Store::new(Arc::new(InMemory::new()))
        .with_target_identity([7; 32])
        .with_cdn_route(CdnRoute::new(
            [7; 32],
            "org/repo".into(),
            None,
            CdnAccess::Public,
            CdnTransport::loopback_fixture(listener.local_addr().unwrap()).unwrap(),
            Duration::from_secs(1),
        ))
        .unwrap();
    let layout = StoreLayout::new(store, "org/repo".into());
    let pack = CapsuleGitPack::new(
        Bytes::from_static(b"pack"),
        Bytes::from_static(b"index"),
        Bytes::from_static(b"reverse"),
        Bytes::from_static(b"locator"),
        "3".repeat(40),
        1,
    )
    .unwrap();
    let layer = PackLayer::build(&pack).unwrap();
    let checkpoint = LayeredCheckpoint::build(
        1,
        &"a".repeat(64),
        vec![layer.source_descriptor().unwrap()],
        PointerCatalog::new(),
        None,
    )
    .unwrap();
    let pointer = CheckpointPointer::new_layered(
        checkpoint.hash(),
        checkpoint.bytes().len() as u64,
        checkpoint.control_offset(),
        checkpoint.control_size(),
        checkpoint.footer_hash(),
        checkpoint.covered_generation(),
        checkpoint.covered_root_digest(),
        checkpoint.pack_count().unwrap(),
        checkpoint.object_count().unwrap(),
    )
    .unwrap();
    layout
        .store()
        .put(
            &layout.capsule_checkpoint_path(checkpoint.hash()),
            checkpoint.bytes().clone(),
        )
        .await
        .unwrap();

    assert_eq!(
        checkpoint_pack_sample(&layout, &pointer).await.unwrap(),
        Some((
            layout.capsule_pack_layer_path(layer.hash()),
            layer.hash().to_owned(),
            layer.bytes().len() as u64,
        ))
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(30), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn private_probe_verifies_bytes_reports_expiry_and_requires_mutable_denial() {
    for (body, status, verdict) in [
        ("good", Some("403 Forbidden"), CheckStatus::Ok),
        ("good", Some("206 Partial Content"), CheckStatus::Fail),
        ("evil", None, CheckStatus::Warn),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let route = CdnRoute::new(
            [7; 32],
            "replica/org/repo".into(),
            None,
            CdnAccess::Private(Arc::new(Viewer(
                SystemTime::now() + Duration::from_secs(60),
            ))),
            CdnTransport::loopback_fixture(listener.local_addr().unwrap()).unwrap(),
            Duration::from_secs(10),
        );
        let (resolved, object_path) = populated_store(route, Bytes::from_static(b"good")).await;
        let responder = tokio::spawn(async move {
            let responses = [
                format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 4\r\n\r\n{body}"),
                "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nContent-Range: bytes 0-0/4\r\nContent-Length: 1\r\n\r\ng".to_owned(),
            ].into_iter().chain(status.map(|status| {
                format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
            }));
            for (index, response) in responses.enumerate() {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut request = String::new();
                while !request.ends_with("\r\n\r\n") {
                    assert_ne!(stream.read_line(&mut request).await.unwrap(), 0);
                }
                let expected_path = if index < 2 {
                    object_path.as_str()
                } else {
                    "replica/org/repo/v2/root"
                };
                assert!(request.starts_with(&format!("GET /{expected_path} HTTP/1.1\r\n")));
                assert!(request.contains("authorization: Bearer fixture-token\r\n"));
                assert_eq!(request.contains("range: bytes=0-0\r\n"), index > 0);
                if index == 2 {
                    assert!(request.contains("cache-control: no-store\r\n"));
                }
                stream.write_all(response.as_bytes()).await.unwrap();
            }
            if status.is_none() {
                assert!(
                    tokio::time::timeout(Duration::from_millis(30), listener.accept())
                        .await
                        .is_err()
                );
            }
        });
        let checks = probe(resolved, Duration::from_secs(10), &CancellationToken::new()).await;
        responder.await.unwrap();
        assert_eq!(checks.len(), 8);
        assert!(checks[0].detail.contains("read replica \"west\""));
        assert!(
            checks
                .iter()
                .all(|check| !check.detail.contains("fixture-token"))
        );
        assert!(
            checks[..5]
                .iter()
                .all(|check| check.status == CheckStatus::Ok)
        );
        assert!(checks[4].detail.contains("valid for"));
        assert_eq!(checks[5].name, "CDN GET");
        assert_eq!(
            checks[5].status,
            if body == "good" {
                CheckStatus::Ok
            } else {
                CheckStatus::Fail
            }
        );
        assert_eq!(checks[6].status, CheckStatus::Ok);
        assert_eq!(checks[7].name, "CDN mutable route");
        assert_eq!(checks[7].status, verdict);
    }
}

#[tokio::test]
async fn failed_origin_proof_stops_before_edge_io() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let route = CdnRoute::new(
        [7; 32],
        "replica/org/repo".into(),
        None,
        CdnAccess::Public,
        CdnTransport::loopback_fixture(listener.local_addr().unwrap()).unwrap(),
        Duration::from_secs(10),
    );
    let (resolved, _) = populated_store(route, Bytes::from_static(b"evil")).await;
    let checks = probe(resolved, Duration::from_secs(10), &CancellationToken::new()).await;
    let failure = checks.last().unwrap();
    assert_eq!(failure.name, "CDN origin");
    assert_eq!(failure.status, CheckStatus::Fail);
    assert!(
        tokio::time::timeout(Duration::from_millis(30), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn probe_sends_only_admitted_immutable_reads() {
    for (limits, ranged) in [
        ("0 4 1 3000", Some(true)),
        ("4 0 0 3000", Some(false)),
        ("3 3 1 3000", None),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let route = CdnRoute::new(
            [7; 32],
            "replica/org/repo".into(),
            None,
            CdnAccess::Public,
            CdnTransport::loopback_fixture(listener.local_addr().unwrap()).unwrap(),
            Duration::from_secs(3),
        )
        .with_loopback_read_limits(CdnReadFamily::Capsule, limits)
        .unwrap();
        let (resolved, object_path) = populated_store(route, Bytes::from_static(b"good")).await;
        let responder = tokio::spawn(async move {
            if let Some(ranged) = ranged {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut request = String::new();
                while !request.ends_with("\r\n\r\n") {
                    assert_ne!(stream.read_line(&mut request).await.unwrap(), 0);
                }
                assert!(request.starts_with(&format!("GET /{object_path} HTTP/1.1\r\n")));
                assert_eq!(request.contains("range: bytes=0-0\r\n"), ranged);
                let response = if ranged {
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/4\r\nContent-Length: 1\r\nConnection: close\r\n\r\ng"
                } else {
                    "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ngood"
                };
                stream.write_all(response.as_bytes()).await.unwrap();
            }
            assert!(
                tokio::time::timeout(Duration::from_millis(50), listener.accept())
                    .await
                    .is_err()
            );
        });
        let checks = probe(resolved, Duration::from_secs(3), &CancellationToken::new()).await;
        tokio::time::timeout(Duration::from_secs(2), responder)
            .await
            .unwrap()
            .unwrap();
        if let Some(ranged) = ranged {
            let (pass, skipped) = if ranged { (6, 5) } else { (5, 6) };
            assert_eq!(checks[pass].status, CheckStatus::Ok);
            assert_eq!(checks[skipped].status, CheckStatus::Warn);
            assert!(checks[skipped].detail.contains("compiled CDN read limits"));
            assert_eq!(checks[7].name, "CDN mutable route");
            assert_eq!(checks[7].status, CheckStatus::Warn);
        } else {
            let eligibility = checks.last().unwrap();
            assert_eq!(eligibility.name, "CDN eligibility");
            assert_eq!(eligibility.status, CheckStatus::Warn);
            assert!(eligibility.detail.contains("compiled limits"));
        }
    }
}
