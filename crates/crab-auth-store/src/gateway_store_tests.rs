use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use futures_util::TryStreamExt as _;
use object_store::ObjectStoreExt as _;

use super::*;

const LIST_BODY: &str = r#"{"schema_version":1,"objects":[{"key":"packs/a.pack","size":7}]}"#;

#[derive(Default)]
struct CountingAdmission {
    requests: AtomicU64,
    bytes: AtomicU64,
    cancellation: tokio_util::sync::CancellationToken,
}

#[async_trait::async_trait]
impl crab_storage::ReadAdmission for CountingAdmission {
    fn cancellation(&self) -> &tokio_util::sync::CancellationToken {
        &self.cancellation
    }

    async fn request(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.requests.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    async fn bytes(&self, bytes: u64) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
        Ok(())
    }
}

#[tokio::test]
async fn gateway_maps_granted_physical_paths_to_relative_object_routes() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let expected = [
            ("HEAD /gateway/v1/objects/manifest ", "", Some(2)),
            ("GET /gateway/v1/objects/manifest ", "ok", None),
            ("GET /gateway/v1/list?prefix=packs ", LIST_BODY, None),
        ];
        for (request_line, body, content_length) in expected {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = vec![0; 4096];
            let read = stream.read(&mut request).unwrap();
            let request = String::from_utf8_lossy(&request[..read]);
            assert!(request.starts_with(request_line), "{request}");
            assert!(request.contains("authorization: Bearer gateway-token\r\n"));
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}",
                content_length.unwrap_or(body.len())
            )
            .unwrap();
        }
    });
    let store = GatewayObjectStore::new(
        reqwest::Client::new(),
        &format!("http://{address}/gateway/v1"),
        "gateway-token",
        "environments/prod/repositories/repo-1",
        None,
    )
    .unwrap();
    let admission = Arc::new(CountingAdmission::default());
    let store = crab_storage::Store::new(Arc::new(store)).with_read_admission(admission.clone());
    let object = Path::from("environments/prod/repositories/repo-1/manifest");

    let bytes = store
        .inner()
        .get(&object)
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(bytes.as_ref(), b"ok");
    let prefix = Path::from("environments/prod/repositories/repo-1/packs");
    let objects = store
        .inner()
        .list(Some(&prefix))
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    assert_eq!(
        objects[0].location,
        Path::from("environments/prod/repositories/repo-1/packs/a.pack")
    );
    assert_eq!(admission.requests.load(Ordering::Relaxed), 3);
    assert_eq!(
        admission.bytes.load(Ordering::Relaxed),
        2 + LIST_BODY.len() as u64
    );
    server.join().unwrap();
}

#[tokio::test]
async fn gateway_push_routes_staged_physical_writes_to_immutable_object_api() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = vec![0; 4096];
        let read = stream.read(&mut request).unwrap();
        let request = String::from_utf8_lossy(&request[..read]);
        assert!(request.starts_with("PUT /gateway/v1/objects/xorbs/a "));
        assert!(request.contains("authorization: Bearer push-token\r\n"));
        assert!(request.contains(&format!(
            "x-crab-content-blake3: {}\r\n",
            blake3::hash(b"xorb").to_hex()
        )));
        write!(
            stream,
            "HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
    });
    let repository_prefix = "environments/prod/repositories/repo-1";
    let staging_prefix = format!("{repository_prefix}/staging/push-1");
    let store = GatewayObjectStore::new(
        reqwest::Client::new(),
        &format!("http://{address}/gateway/v1"),
        "push-token",
        repository_prefix,
        Some(&staging_prefix),
    )
    .unwrap();
    let staged = Path::from(format!(
        "{staging_prefix}/objects/{repository_prefix}/xorbs/a"
    ));

    store
        .put_opts(
            &staged,
            PutPayload::from_static(b"xorb"),
            PutOptions::from(object_store::PutMode::Create),
        )
        .await
        .unwrap();

    server.join().unwrap();
}

#[test]
fn gateway_rejects_paths_outside_the_granted_repository_without_network_io() {
    let store = GatewayObjectStore::new(
        reqwest::Client::new(),
        "http://127.0.0.1:1/gateway/v1",
        "gateway-token",
        "repositories/repo-1",
        None,
    )
    .unwrap();

    let error = store
        .object_url(&Path::from("repositories/repo-10/manifest"))
        .unwrap_err();

    assert!(matches!(
        error,
        object_store::Error::PermissionDenied { .. }
    ));
}
