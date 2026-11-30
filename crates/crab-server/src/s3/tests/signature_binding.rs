use super::*;
use crate::{
    auth::{AuthError, PersonalCredential},
    s3::{SharedKeys, Tenants, WRITE_CAPACITY},
};
use s3s::{
    S3ErrorCode, S3Result,
    access::{S3Access, S3AccessContext},
    auth::{S3Auth, SecretKey},
    service::S3ServiceBuilder,
};
use std::{
    convert::Infallible,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Notify, Semaphore},
    task::JoinHandle,
};

struct Gate {
    first: AtomicBool,
    fetched: Notify,
    release: Notify,
}
impl Gate {
    fn new() -> Self {
        Self {
            first: AtomicBool::new(true),
            fetched: Notify::new(),
            release: Notify::new(),
        }
    }
    async fn fetched(&self) {
        tokio::time::timeout(Duration::from_secs(30), self.fetched.notified())
            .await
            .unwrap();
    }
}
struct GatedAuth {
    keys: SharedKeys,
    gate: Arc<Gate>,
}
#[async_trait::async_trait]
impl S3Auth for GatedAuth {
    async fn get_secret_key(&self, access_key: &str) -> S3Result<SecretKey> {
        let secret = self.keys.get_secret_key(access_key).await?;
        if self.gate.first.swap(false, Ordering::SeqCst) {
            // Pause after the real durable credential lookup. The SDK still
            // verifies this exact returned secret after another request finishes.
            self.gate.fetched.notify_one();
            self.gate.release.notified().await;
        }
        Ok(secret)
    }
}
#[derive(Default)]
struct Observation {
    checks: AtomicUsize,
    signed: AtomicUsize,
    denied: AtomicUsize,
    native_outage: AtomicBool,
}
struct ObservedAccess {
    keys: SharedKeys,
    observed: Arc<Observation>,
}
#[async_trait::async_trait]
impl S3Access for ObservedAccess {
    async fn check(&self, cx: &mut S3AccessContext<'_>) -> S3Result<()> {
        self.observed.checks.fetch_add(1, Ordering::SeqCst);
        if cx.credentials().is_some() {
            self.observed.signed.fetch_add(1, Ordering::SeqCst);
        }
        let result = self.keys.check(cx).await;
        if let Err(error) = &result {
            if error.code() == &S3ErrorCode::AccessDenied {
                self.observed.denied.fetch_add(1, Ordering::SeqCst);
            }
            // Observe only the safe fixed response and typed source kind. The
            // original error and its source pass unchanged into SDK serialization.
            if error.code() == &S3ErrorCode::ServiceUnavailable
                && error.message() == Some("Access keys are temporarily unavailable")
                && error.source().is_some_and(|source| {
                    matches!(
                        source.downcast_ref::<AuthError>(),
                        Some(AuthError::NativeAuthority(_))
                    )
                })
            {
                self.observed.native_outage.store(true, Ordering::SeqCst);
            }
        }
        result
    }
}
struct GatedListener {
    endpoint: String,
    gate: Arc<Gate>,
    observed: Arc<Observation>,
    stop: CancellationToken,
    task: JoinHandle<std::io::Result<()>>,
}
impl GatedListener {
    async fn start(h: &Harness) -> Self {
        let gate = Arc::new(Gate::new());
        let observed = Arc::new(Observation::default());
        let mut builder = S3ServiceBuilder::new(Tenants {
            server: Arc::clone(&h.server),
            writes: Arc::new(Semaphore::new(WRITE_CAPACITY)),
        });
        builder.set_auth(GatedAuth {
            keys: SharedKeys(Arc::clone(&h.server)),
            gate: Arc::clone(&gate),
        });
        builder.set_access(ObservedAccess {
            keys: SharedKeys(Arc::clone(&h.server)),
            observed: Arc::clone(&observed),
        });
        let service = builder.build();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let stop = CancellationToken::new();
        let shutdown = stop.clone();
        let app = axum::Router::new().fallback_service(tower::service_fn(
            move |request: axum::extract::Request| {
                let service = service.clone();
                async move {
                    let request = request.map(s3s::Body::http_body_unsync);
                    let response = service.call(request).await.unwrap();
                    Ok::<_, Infallible>(response.map(axum::body::Body::new))
                }
            },
        ));
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(shutdown.cancelled_owned())
                .await
        });
        Self {
            endpoint,
            gate,
            observed,
            stop,
            task,
        }
    }
    async fn close(mut self) {
        self.stop.cancel();
        self.gate.release.notify_one();
        tokio::time::timeout(Duration::from_secs(30), &mut self.task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}
impl Drop for GatedListener {
    fn drop(&mut self) {
        self.gate.release.notify_one();
        self.stop.cancel();
        self.task.abort();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sigv4_request_cannot_borrow_a_recreated_keys_new_secret_or_write_scope() {
    let h = Harness::with_ci_key("s3-signature-recreation").await;
    let cookie = h.login().await;
    let old = create_key(&h, &cookie, "read").await;
    let auth = h.server.auth.as_ref().unwrap();
    let (_, principal) = auth.s3_credential(&old.id).await.unwrap().unwrap();
    let PersonalCredential::S3Key { id } = principal.personal_credential().unwrap() else {
        panic!("issued credential must be an S3 key")
    };
    let s3 = GatedListener::start(&h).await;
    let first_object = format!("{}/team/private/data/old-signature.txt", s3.endpoint);
    let second_object = format!("{}/team/private/data/new-signature.txt", s3.endpoint);
    let pending = tokio::spawn(text(signed(
        &h,
        Method::PUT,
        &first_object,
        b"must never publish",
        &old,
    )));
    s3.gate.fetched().await;
    assert_eq!(s3.observed.checks.load(Ordering::SeqCst), 0);

    // Model an operator restore/recreation under the same ID with a new salt
    // and broader scope. Keep every account/context/revision/index field exact.
    let catalog = h.server.catalog().unwrap();
    let root = catalog.root();
    let path = root.path(&format!(
        ".crab/http-server/v2/auth/connection-s3-keys/{}.json",
        id.simple()
    ));
    let (bytes, etag) = root.store.get_with_etag(&path).await.unwrap();
    let original: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(original["format"], 4);
    assert_eq!(original["id"], json!(id));
    assert_eq!(original["scope"], "read");
    let mut recreated = original.clone();
    let salt: [u8; 32] = rand::random();
    recreated["salt"] = json!(
        salt.iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    );
    recreated["scope"] = json!("write");
    assert_ne!(recreated["salt"], original["salt"]);
    root.store
        .update(&path, serde_json::to_vec(&recreated).unwrap().into(), etag)
        .await
        .unwrap();
    let (saved, _) = root.store.get_with_etag(&path).await.unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&saved).unwrap(), recreated);
    let (secret, current) = auth.s3_credential(&old.id).await.unwrap().unwrap();
    assert_eq!(
        current.personal_credential(),
        principal.personal_credential()
    );
    assert_ne!(
        blake3::hash(secret.as_bytes()),
        blake3::hash(old.secret.as_bytes())
    );
    let new = Key {
        id: old.id.clone(),
        secret,
    };
    let (status, body) = text(signed(
        &h,
        Method::PUT,
        &second_object,
        b"new request content",
        &new,
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(s3.observed.checks.load(Ordering::SeqCst), 1);

    s3.gate.release.notify_one();
    let (status, body) = tokio::time::timeout(Duration::from_secs(30), pending)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("<Code>AccessDenied</Code>"), "{body}");
    // Both requests reached access after successful SDK SigV4 verification.
    assert_eq!(s3.observed.signed.load(Ordering::SeqCst), 2);
    assert_eq!(s3.observed.denied.load(Ordering::SeqCst), 1);
    let (status, body) = text(signed(&h, Method::GET, &second_object, b"", &new)).await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::OK, "new request content")
    );
    let (status, body) = text(signed(&h, Method::GET, &first_object, b"", &new)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(body.contains("<Code>NoSuchKey</Code>"), "{body}");
    s3.close().await;
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn native_outage_after_sigv4_secret_lookup_keeps_its_source_and_has_no_publication_effect() {
    use crab_metadata::capsule_protocol::{capture_ref_heads, load_root};

    let h = Harness::with_ci_key("s3-access-authority-outage").await;
    let cookie = h.login().await;
    let key = create_key(&h, &cookie, "write").await;
    let repository = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let before = load_root(&repository.layout).await.unwrap();
    let refs = capture_ref_heads(&repository.layout, before.record().root())
        .await
        .unwrap();
    let s3 = GatedListener::start(&h).await;
    let object = format!("{}/team/private/data/outage-write.txt", s3.endpoint);
    let pending = tokio::spawn(text(signed(
        &h,
        Method::PUT,
        &object,
        b"must never publish",
        &key,
    )));
    s3.gate.fetched().await;
    h.server.cells().unwrap().close_admission();
    s3.gate.release.notify_one();
    let (status, body) = tokio::time::timeout(Duration::from_secs(30), pending)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(body.contains("<Code>ServiceUnavailable</Code>"), "{body}");
    assert!(
        body.contains("<Message>Access keys are temporarily unavailable</Message>"),
        "{body}"
    );
    assert!(!body.contains("InvalidAccessKeyId"), "{body}");
    assert_eq!(s3.observed.checks.load(Ordering::SeqCst), 1);
    assert_eq!(s3.observed.signed.load(Ordering::SeqCst), 1);
    assert!(s3.observed.native_outage.load(Ordering::SeqCst));
    // Inspect actual publication authority directly: Native admission is now
    // closed, so an authenticated GET cannot be used to disguise an outage.
    let after = load_root(&repository.layout).await.unwrap();
    assert_eq!(after.record().bytes(), before.record().bytes());
    assert_eq!(after.etag(), before.etag());
    assert_eq!(
        capture_ref_heads(&repository.layout, after.record().root())
            .await
            .unwrap(),
        refs
    );
    s3.close().await;
    h.close().await;
}
