use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::SystemTime;

use bytes::Bytes;
use crab_auth::CloudCredentials;
use futures_util::stream;
use object_store::{GetResultPayload, PutResult};

#[derive(Default)]
struct MockProvider {
    needs_refresh: AtomicBool,
    resolve_count: AtomicUsize,
}

#[async_trait]
impl CredentialProvider for MockProvider {
    type Error = crate::AuthStoreError;

    async fn resolve(
        &self,
        _bucket: &str,
        _prefix: &str,
        _operation: &str,
    ) -> std::result::Result<CredentialResolution, Self::Error> {
        self.resolve_count.fetch_add(1, Ordering::SeqCst);
        self.needs_refresh.store(false, Ordering::SeqCst);
        Ok(CredentialResolution::new(CloudCredentials::Gcp {
            access_token: "test".into(),
            expires_at: SystemTime::now() + Duration::from_secs(3600),
        }))
    }

    fn needs_refresh(&self) -> bool {
        self.needs_refresh.load(Ordering::SeqCst)
    }

    async fn refresh(&self) -> std::result::Result<CredentialResolution, Self::Error> {
        self.resolve("", "", "").await
    }

    async fn refresh_for(
        &self,
        bucket: &str,
        prefix: &str,
        operation: &str,
    ) -> std::result::Result<CredentialResolution, Self::Error> {
        assert_eq!(bucket, "bucket");
        assert_eq!(prefix, "repo");
        assert_eq!(operation, "fetch");
        self.resolve(bucket, prefix, operation).await
    }

    fn identity(&self) -> Option<&str> {
        None
    }
}

#[derive(Debug)]
struct MockStore {
    generation: usize,
    unauth_once: bool,
    forbidden: bool,
}

struct MockMultipart {
    generation: usize,
    unauthenticated: bool,
}

#[async_trait]
impl MultipartStore for MockMultipart {
    async fn create_multipart(&self, path: &Path) -> object_store::Result<MultipartId> {
        if self.unauthenticated {
            return Err(object_store::Error::Unauthenticated {
                path: path.to_string(),
                source: "expired".into(),
            });
        }
        Ok(format!("gen-{}", self.generation))
    }

    async fn put_part(
        &self,
        _path: &Path,
        _id: &MultipartId,
        _part_idx: usize,
        _data: PutPayload,
    ) -> object_store::Result<PartId> {
        Ok(PartId {
            content_id: format!("gen-{}", self.generation),
        })
    }

    async fn complete_multipart(
        &self,
        _path: &Path,
        _id: &MultipartId,
        _parts: Vec<PartId>,
    ) -> object_store::Result<PutResult> {
        Ok(PutResult {
            e_tag: Some(format!("gen-{}", self.generation)),
            version: None,
            extensions: Default::default(),
        })
    }

    async fn abort_multipart(&self, _path: &Path, _id: &MultipartId) -> object_store::Result<()> {
        Ok(())
    }
}

impl fmt::Display for MockStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MockStore({})", self.generation)
    }
}

#[async_trait]
impl Signer for MockStore {
    async fn signed_url(
        &self,
        _method: reqwest::Method,
        path: &Path,
        _expires_in: Duration,
    ) -> object_store::Result<url::Url> {
        Err(object_store::Error::Unauthenticated {
            path: path.to_string(),
            source: "expired".into(),
        })
    }
}

#[async_trait]
impl ObjectStore for MockStore {
    async fn put_opts(
        &self,
        _location: &Path,
        _payload: PutPayload,
        _opts: PutOptions,
    ) -> object_store::Result<PutResult> {
        Ok(PutResult {
            e_tag: Some(format!("gen-{}", self.generation)),
            version: None,
            extensions: Default::default(),
        })
    }

    async fn put_multipart_opts(
        &self,
        _location: &Path,
        _opts: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        Err(object_store::Error::NotImplemented {
            operation: "put_multipart_opts".to_owned(),
            implementer: "MockStore".to_owned(),
        })
    }

    async fn get_opts(
        &self,
        location: &Path,
        _options: GetOptions,
    ) -> object_store::Result<GetResult> {
        if self.unauth_once {
            return Err(object_store::Error::Unauthenticated {
                path: location.to_string(),
                source: "expired".into(),
            });
        }
        if self.forbidden {
            return Err(object_store::Error::PermissionDenied {
                path: location.to_string(),
                source: "forbidden".into(),
            });
        }
        let bytes = Bytes::from(format!("gen-{}", self.generation));
        Ok(GetResult {
            payload: GetResultPayload::Stream(stream::once(async move { Ok(bytes) }).boxed()),
            meta: ObjectMeta {
                location: location.clone(),
                last_modified: SystemTime::now().into(),
                size: 5,
                e_tag: None,
                version: None,
            },
            range: 0..5,
            attributes: Default::default(),
            extensions: Default::default(),
        })
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<Path>>,
    ) -> BoxStream<'static, object_store::Result<Path>> {
        locations
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        let location = prefix.cloned().unwrap_or_else(|| Path::from("root"));
        stream::once(async move {
            Ok(ObjectMeta {
                location,
                last_modified: SystemTime::now().into(),
                size: 0,
                e_tag: None,
                version: None,
            })
        })
        .boxed()
    }

    async fn list_with_delimiter(
        &self,
        _prefix: Option<&Path>,
    ) -> object_store::Result<ListResult> {
        Ok(ListResult {
            common_prefixes: vec![],
            objects: vec![],
            extensions: Default::default(),
        })
    }

    async fn copy_opts(
        &self,
        _from: &Path,
        _to: &Path,
        _options: CopyOptions,
    ) -> object_store::Result<()> {
        Ok(())
    }
}

fn wrapper(
    provider: Arc<MockProvider>,
    build_count: Arc<AtomicUsize>,
    initial: RefreshingStoreParts,
) -> RefreshingObjectStore<MockProvider> {
    let multipart_identity = initial.multipart_identity.clone();
    let builder = Arc::new(move |_creds| {
        let generation = build_count.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(RefreshingStoreParts {
            inner: Arc::new(MockStore {
                generation,
                unauth_once: false,
                forbidden: false,
            }),
            signer: None,
            multipart: Some(Arc::new(MockMultipart {
                generation,
                unauthenticated: false,
            })),
            multipart_identity: multipart_identity.clone(),
            target_identity: [0; 32],
        })
    });
    RefreshingObjectStore::new(
        provider,
        "bucket".into(),
        "repo".into(),
        "fetch".into(),
        initial,
        builder,
    )
}

#[tokio::test]
async fn refresh_rejects_target_change_and_preserves_original_store() {
    for proactive in [false, true] {
        let provider = Arc::new(MockProvider::default());
        provider.needs_refresh.store(proactive, Ordering::SeqCst);
        let initial = RefreshingStoreParts {
            inner: Arc::new(MockStore {
                generation: 0,
                unauth_once: !proactive,
                forbidden: false,
            }),
            signer: None,
            target_identity: [1; 32],
            multipart: None,
            multipart_identity: None,
        };
        let store = wrapper(provider, Arc::new(AtomicUsize::new(0)), initial);
        let error = store.get(&Path::from("object")).await.unwrap_err();
        let object_store::Error::Generic { source, .. } = error else {
            panic!("target mismatch must retain its typed source");
        };
        assert!(matches!(
            source.downcast_ref::<crate::AuthStoreError>(),
            Some(crate::AuthStoreError::AuthFailed { .. })
        ));
        assert_eq!(
            store.state.lock().await.active.parts.target_identity,
            [1; 32]
        );
    }
}

#[tokio::test]
async fn refreshes_before_operation_when_provider_needs_refresh() {
    let provider = Arc::new(MockProvider::default());
    provider.needs_refresh.store(true, Ordering::SeqCst);
    let build_count = Arc::new(AtomicUsize::new(0));
    let store = wrapper(
        Arc::clone(&provider),
        Arc::clone(&build_count),
        RefreshingStoreParts {
            inner: Arc::new(MockStore {
                generation: 0,
                unauth_once: false,
                forbidden: false,
            }),
            signer: None,
            multipart: None,
            multipart_identity: None,
            target_identity: [0; 32],
        },
    );

    let got = store
        .get(&Path::from("object"))
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(got, Bytes::from_static(b"gen-1"));
    assert_eq!(provider.resolve_count.load(Ordering::SeqCst), 1);
    assert_eq!(build_count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn retries_once_after_unauthenticated() {
    let provider = Arc::new(MockProvider::default());
    let build_count = Arc::new(AtomicUsize::new(0));
    let store = wrapper(
        Arc::clone(&provider),
        Arc::clone(&build_count),
        RefreshingStoreParts {
            inner: Arc::new(MockStore {
                generation: 0,
                unauth_once: true,
                forbidden: false,
            }),
            signer: None,
            multipart: None,
            multipart_identity: None,
            target_identity: [0; 32],
        },
    );

    let got = store
        .get(&Path::from("object"))
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(got, Bytes::from_static(b"gen-1"));
    assert_eq!(provider.resolve_count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn persistent_auth_failure_stops_after_one_refresh_on_each_surface() {
    for surface in ["object", "signer", "multipart"] {
        let provider = Arc::new(MockProvider::default());
        let backend = Arc::new(MockStore {
            generation: 0,
            unauth_once: true,
            forbidden: false,
        });
        let initial = RefreshingStoreParts {
            inner: backend.clone(),
            signer: Some(backend),
            multipart: Some(Arc::new(MockMultipart {
                generation: 0,
                unauthenticated: true,
            })),
            multipart_identity: Some(crab_storage::BucketIdentity::new(
                crab_storage::StorageProviderKind::S3,
                "endpoint",
                "bucket",
            )),
            target_identity: [0; 32],
        };
        let rebuilt = initial.clone();
        let store = RefreshingObjectStore::new(
            Arc::clone(&provider),
            "bucket".into(),
            "repo".into(),
            "fetch".into(),
            initial,
            Arc::new(move |_| Ok(rebuilt.clone())),
        );
        let path = Path::from("object");
        let error = match surface {
            "object" => store.get(&path).await.unwrap_err(),
            "signer" => store
                .signed_url(reqwest::Method::GET, &path, Duration::from_secs(60))
                .await
                .unwrap_err(),
            _ => store.create_multipart(&path).await.unwrap_err(),
        };
        assert!(matches!(error, object_store::Error::Unauthenticated { .. }));
        assert_eq!(
            provider.resolve_count.load(Ordering::SeqCst),
            1,
            "{surface}"
        );
    }
}

#[tokio::test]
async fn does_not_retry_fresh_permission_denied() {
    let provider = Arc::new(MockProvider::default());
    let build_count = Arc::new(AtomicUsize::new(0));
    let store = wrapper(
        Arc::clone(&provider),
        Arc::clone(&build_count),
        RefreshingStoreParts {
            inner: Arc::new(MockStore {
                generation: 0,
                unauth_once: false,
                forbidden: true,
            }),
            signer: None,
            multipart: None,
            multipart_identity: None,
            target_identity: [0; 32],
        },
    );

    let err = store
        .get(&Path::from("object"))
        .await
        .expect_err("fresh 403 should not refresh");
    assert!(matches!(err, object_store::Error::PermissionDenied { .. }));
    assert_eq!(provider.resolve_count.load(Ordering::SeqCst), 0);
    assert_eq!(build_count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn cloned_raw_inner_handle_refreshes_too() {
    let provider = Arc::new(MockProvider::default());
    provider.needs_refresh.store(true, Ordering::SeqCst);
    let build_count = Arc::new(AtomicUsize::new(0));
    let store = wrapper(
        Arc::clone(&provider),
        Arc::clone(&build_count),
        RefreshingStoreParts {
            inner: Arc::new(MockStore {
                generation: 0,
                unauth_once: false,
                forbidden: false,
            }),
            signer: None,
            multipart: None,
            multipart_identity: None,
            target_identity: [0; 32],
        },
    );
    let raw: Arc<dyn ObjectStore> = Arc::new(store);

    let got = raw
        .get(&Path::from("object"))
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(got, Bytes::from_static(b"gen-1"));
    assert_eq!(provider.resolve_count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn multipart_handle_refreshes_after_unauthenticated_response() {
    let provider = Arc::new(MockProvider::default());
    let build_count = Arc::new(AtomicUsize::new(0));
    let store = wrapper(
        Arc::clone(&provider),
        Arc::clone(&build_count),
        RefreshingStoreParts {
            inner: Arc::new(MockStore {
                generation: 0,
                unauth_once: false,
                forbidden: false,
            }),
            signer: None,
            multipart: Some(Arc::new(MockMultipart {
                generation: 0,
                unauthenticated: true,
            })),
            multipart_identity: Some(crab_storage::BucketIdentity::new(
                crab_storage::StorageProviderKind::S3,
                "endpoint-a",
                "bucket",
            )),
            target_identity: [0; 32],
        },
    );

    let upload_id = store.create_multipart(&Path::from("object")).await.unwrap();

    assert_eq!(upload_id, "gen-1");
    assert_eq!(provider.resolve_count.load(Ordering::SeqCst), 1);
    assert_eq!(build_count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn multipart_refresh_rejects_changed_destination() {
    let provider = Arc::new(MockProvider::default());
    provider.needs_refresh.store(true, Ordering::SeqCst);
    let initial_identity = crab_storage::BucketIdentity::new(
        crab_storage::StorageProviderKind::S3,
        "endpoint-a",
        "bucket",
    );
    let builder = Arc::new(move |_creds| {
        Ok(RefreshingStoreParts {
            inner: Arc::new(MockStore {
                generation: 1,
                unauth_once: false,
                forbidden: false,
            }),
            signer: None,
            multipart: Some(Arc::new(MockMultipart {
                generation: 1,
                unauthenticated: false,
            })),
            multipart_identity: Some(crab_storage::BucketIdentity::new(
                crab_storage::StorageProviderKind::S3,
                "endpoint-b",
                "bucket",
            )),
            target_identity: [0; 32],
        })
    });
    let store = RefreshingObjectStore::new(
        provider,
        "bucket".into(),
        "repo".into(),
        "fetch".into(),
        RefreshingStoreParts {
            inner: Arc::new(MockStore {
                generation: 0,
                unauth_once: false,
                forbidden: false,
            }),
            signer: None,
            multipart: Some(Arc::new(MockMultipart {
                generation: 0,
                unauthenticated: false,
            })),
            multipart_identity: Some(initial_identity),
            target_identity: [0; 32],
        },
        builder,
    );

    let error = store
        .create_multipart(&Path::from("object"))
        .await
        .expect_err("destination changes must fail closed");

    assert!(
        error
            .to_string()
            .contains("changed the multipart destination")
    );
}
