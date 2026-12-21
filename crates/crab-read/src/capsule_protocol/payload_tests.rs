use super::*;
use crab_storage::cdn::{CdnAccess, CdnRoute, CdnTransport};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};

#[tokio::test]
async fn layered_payload_cdn_verifies_the_window_before_returning_staged_files() {
    for (response, origin, authorized) in [
        ("206 Partial Content", false, true),
        ("206 Partial Content", true, true),
        ("403 Forbidden", true, false),
    ] {
        let target = [1; 32];
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
            .with_target_identity(target);
        let layout = StoreLayout::new(store, "repository".to_owned());
        let path = layout.capsule_pack_layer_path(&"b".repeat(64));
        if origin {
            layout
                .store()
                .create_strict(&path, Bytes::from_static(b"pack-indextail"))
                .await
                .unwrap();
        }

        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let edge = CdnTransport::loopback_fixture(socket.local_addr().unwrap()).unwrap();
        let route_path = path.clone();
        let request = tokio::spawn(async move {
            let (stream, _) = socket.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut request = String::new();
            while !request.ends_with("\r\n\r\n") {
                assert_ne!(stream.read_line(&mut request).await.unwrap(), 0);
            }
            assert!(request.starts_with(&format!("GET /{route_path} HTTP/1.1\r\n")));
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("range: bytes=0-9\r\n")
            );
            let (headers, body) = if !authorized {
                ("Content-Length: 0", "")
            } else {
                (
                    "Content-Length: 10\r\nContent-Range: bytes 0-9/14",
                    if origin { "pack-wrong" } else { "pack-index" },
                )
            };
            let reply = format!("HTTP/1.1 {response}\r\n{headers}\r\n\r\n{body}");
            stream.write_all(reply.as_bytes()).await.unwrap();
        });
        let store = layout
            .store()
            .clone()
            .with_cdn_route(CdnRoute::new(
                target,
                layout.repo_prefix().to_owned(),
                None,
                CdnAccess::Public,
                edge,
                Duration::from_secs(2),
            ))
            .unwrap();
        let directory = Arc::new(tempfile::tempdir().unwrap());
        let window = Window {
            path,
            range: 0..10,
            source_size: 14,
            sections: vec![
                Section {
                    member: 0,
                    kind: SectionKind::Pack,
                    range: PackRange::new(0, b"pack").unwrap(),
                },
                Section {
                    member: 0,
                    kind: SectionKind::Index,
                    range: PackRange::new(5, b"index").unwrap(),
                },
            ],
        };
        let result =
            read_window(&store, window, directory.clone(), &CancellationToken::new()).await;
        if authorized {
            let output = result.unwrap();
            assert_eq!(
                output.sidecar(0, SectionKind::Index).unwrap(),
                Bytes::from_static(b"index")
            );
            let path = output
                .pack(0)
                .unwrap()
                .materialize(directory.path().join("pack.pack"))
                .unwrap();
            assert_eq!(std::fs::read(path).unwrap(), b"pack");
        } else {
            assert!(crab_storage::store::cdn_read_rejection(&result.err().unwrap()).is_some());
            assert!(!directory.path().join("0.pack").exists());
        }
        tokio::time::timeout(Duration::from_secs(2), request)
            .await
            .unwrap()
            .unwrap();
    }
}

#[tokio::test]
async fn retained_pack_window_rechecks_size_and_section_hash_without_a_second_get() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let reads = Arc::new(AtomicUsize::new(0));
    let counter = reads.clone();
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_target_identity([1; 32])
        .with_read_request_observer(Arc::new(move |_| {
            counter.fetch_add(1, Ordering::Relaxed);
        }))
        .with_capsule_read_ahead();
    let layout = StoreLayout::new(store, "repo".to_owned());
    let bytes = Bytes::from_static(b"prefix-pack-tail");
    let hash = blake3::hash(&bytes).to_hex().to_string();
    let path = layout.capsule_path(&hash);
    layout.store().create_strict(&path, bytes).await.unwrap();
    layout.retain_capsule(&hash, 16).await.unwrap();
    let directory = Arc::new(tempfile::tempdir().unwrap());
    let cancel = CancellationToken::new();
    for (size, expected, valid) in [
        (16, b"pack", true),
        (15, b"pack", false),
        (16, b"fake", false),
    ] {
        let window = Window {
            path: path.clone(),
            range: 7..11,
            source_size: size,
            sections: vec![Section {
                member: 0,
                kind: SectionKind::Pack,
                range: PackRange::new(7, expected).unwrap(),
            }],
        };
        let result = read_origin_window(layout.store(), &window, &directory, &cancel).await;
        if valid {
            let pack = result
                .unwrap()
                .pack(0)
                .unwrap()
                .materialize(directory.path().join("pack.pack"))
                .unwrap();
            assert_eq!(std::fs::read(pack).unwrap(), b"pack");
        } else {
            assert!(matches!(result, Err(ReadError::CorruptObject { .. })));
        }
    }
    assert_eq!(reads.load(Ordering::Relaxed), 1);
}
