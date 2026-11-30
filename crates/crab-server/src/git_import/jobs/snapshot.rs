use super::*;

const MAX_SNAPSHOT_BYTES: u64 = 32 * 1024 * 1024;
const MAX_SNAPSHOT_REFS: usize = 100_000;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LegacySnapshot {
    default_branch: String,
    refs_digest: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SnapshotDescriptor {
    format: u32,
    default_branch: String,
    refs_digest: String,
    body_blake3: String,
    body_bytes: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub(super) enum StoredSnapshot {
    Legacy(LegacySnapshot),
    Full(SnapshotDescriptor),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct FullSnapshot {
    format: u32,
    job: JobKey,
    request_digest: String,
    default_branch: String,
    refs: BTreeMap<String, String>,
    peeled: BTreeMap<String, String>,
}

#[derive(Clone, Debug)]
pub(crate) struct Snapshot {
    legacy: LegacySnapshot,
    full: Option<(FullSnapshot, String)>,
}

impl Snapshot {
    pub(super) fn is_legacy(&self) -> bool {
        self.full.is_none()
    }

    pub(super) fn legacy(legacy: LegacySnapshot) -> Self {
        Self { legacy, full: None }
    }

    pub(in crate::git_import) fn default_branch(&self) -> &str {
        &self.legacy.default_branch
    }

    pub(crate) fn matches(&self, head: &str, refs: &BTreeMap<String, String>) -> bool {
        head.strip_prefix("refs/heads/") == Some(self.default_branch())
            && self.legacy.refs_digest == refs_digest(refs)
    }

    pub(in crate::git_import) fn publication_digest(&self) -> [u8; 32] {
        if let Some((_, body_identity)) = &self.full {
            let mut hash =
                blake3::Hasher::new_derive_key("crab Git import full snapshot publication v2");
            // Canonical body encoding was validated before this work value is
            // created; its exact immutable identity includes peeled targets.
            hash.update(body_identity.as_bytes());
            return *hash.finalize().as_bytes();
        }
        let mut hash =
            blake3::Hasher::new_derive_key("crab organization Git import publication v1");
        hash.update(self.default_branch().as_bytes());
        hash.update(&[0]);
        hash.update(self.legacy.refs_digest.as_bytes());
        *hash.finalize().as_bytes()
    }

    pub(in crate::git_import) fn discovered(
        &self,
    ) -> Result<crate::git_import::native::Discovered, ImportError> {
        let (full, _) = self
            .full
            .as_ref()
            .ok_or(ImportError::LegacySnapshotUnavailable)?;
        Ok(crate::git_import::native::Discovered {
            head: full.default_branch.clone(),
            refs: full.refs.clone(),
            peeled: full
                .peeled
                .iter()
                .map(|(name, oid)| {
                    gix_hash::ObjectId::from_hex(oid.as_bytes())
                        .map(|oid| (name.clone(), oid))
                        .map_err(|_| ImportError::Invalid("The pinned tag target is invalid"))
                })
                .collect::<Result<_, _>>()?,
        })
    }
}

fn refs_digest(refs: &BTreeMap<String, String>) -> String {
    let mut hash = blake3::Hasher::new_derive_key("crab git import refs v1");
    for (name, oid) in refs {
        hash.update(name.as_bytes());
        hash.update(&[0]);
        hash.update(oid.as_bytes());
        hash.update(&[0]);
    }
    hash.finalize().to_hex().to_string()
}

impl FullSnapshot {
    fn validate(&self) -> Result<(), ImportError> {
        if self.format != 2
            || !self.job.valid()
            || !lower_hex(&self.request_digest, 64)
            || self.refs.len() > MAX_SNAPSHOT_REFS
            || !self
                .refs
                .contains_key(&format!("refs/heads/{}", self.default_branch))
            || self.refs.iter().any(|(name, oid)| {
                !name.starts_with("refs/")
                    || crab_git::validate_push_refname(name).is_err()
                    || !lower_hex(oid, 40)
                    || oid.bytes().all(|byte| byte == b'0')
            })
            || self.peeled.iter().any(|(name, oid)| {
                !name.starts_with("refs/tags/")
                    || !self.refs.contains_key(name)
                    || !lower_hex(oid, 40)
                    || oid.bytes().all(|byte| byte == b'0')
            })
        {
            return Err(ImportError::Invalid(
                "The pinned import snapshot is invalid",
            ));
        }
        crab_git::refname::validate_ref_namespace(self.refs.keys().map(String::as_str))
            .map_err(|_| ImportError::Invalid("The pinned ref namespace is invalid"))?;
        Ok(())
    }

    fn encode(&self) -> Result<(Bytes, SnapshotDescriptor), ImportError> {
        self.validate()?;
        let body = Bytes::from(encode_bounded(self, MAX_SNAPSHOT_BYTES as usize)?);
        let descriptor = SnapshotDescriptor {
            format: 2,
            default_branch: self.default_branch.clone(),
            refs_digest: refs_digest(&self.refs),
            body_blake3: blake3::hash(&body).to_hex().to_string(),
            body_bytes: body.len() as u64,
        };
        Ok((body, descriptor))
    }
}

pub(super) fn valid_capture(format: u32, snapshot: Option<&StoredSnapshot>) -> bool {
    match (format, snapshot) {
        (1, None) => true,
        (1, Some(StoredSnapshot::Legacy(value))) => {
            lower_hex(&value.refs_digest, 64)
                && crab_git::validate_push_refname(&format!("refs/heads/{}", value.default_branch))
                    .is_ok()
        }
        (2, None) => true,
        (2, Some(StoredSnapshot::Full(value))) => {
            value.format == 2
                && value.body_bytes > 0
                && value.body_bytes <= MAX_SNAPSHOT_BYTES
                && lower_hex(&value.body_blake3, 64)
                && lower_hex(&value.refs_digest, 64)
                && crab_git::validate_push_refname(&format!("refs/heads/{}", value.default_branch))
                    .is_ok()
        }
        _ => false,
    }
}

impl Writer {
    pub(in crate::git_import) async fn snapshot(&self) -> Result<Option<Snapshot>, ImportError> {
        let (saved, request_digest) = {
            let stored = self.document.lock().await;
            (stored.0.snapshot.clone(), stored.0.digest.clone())
        };
        match saved {
            None => Ok(None),
            Some(StoredSnapshot::Legacy(legacy)) => Ok(Some(Snapshot { legacy, full: None })),
            Some(StoredSnapshot::Full(descriptor)) => {
                let path = self.snapshot_path(&descriptor);
                let (body, _) = self
                    .store
                    .get_with_etag_bounded(&path, descriptor.body_bytes)
                    .await?;
                if body.len() as u64 != descriptor.body_bytes
                    || blake3::hash(&body).to_hex().as_str() != descriptor.body_blake3
                {
                    return Err(ImportError::Invalid(
                        "The pinned import snapshot body changed",
                    ));
                }
                let full: FullSnapshot = serde_json::from_slice(&body)?;
                let (canonical, actual) = full.encode()?;
                if body != canonical
                    || actual != descriptor
                    || full.job != self.key
                    || full.request_digest != request_digest
                {
                    return Err(ImportError::Invalid(
                        "The pinned import snapshot identity changed",
                    ));
                }
                Ok(Some(Snapshot {
                    legacy: LegacySnapshot {
                        default_branch: descriptor.default_branch,
                        refs_digest: descriptor.refs_digest,
                    },
                    full: Some((full, descriptor.body_blake3)),
                }))
            }
        }
    }

    pub(in crate::git_import) async fn capture(
        &self,
        discovered: &crate::git_import::native::Discovered,
    ) -> Result<Snapshot, ImportError> {
        let document = self.document.lock().await;
        if document.0.capture_format != 2 {
            return Err(ImportError::LegacySnapshotUnavailable);
        }
        let full = FullSnapshot {
            format: 2,
            job: self.key.clone(),
            request_digest: document.0.digest.clone(),
            default_branch: discovered.head.clone(),
            refs: discovered.refs.clone(),
            peeled: discovered
                .peeled
                .iter()
                .map(|(name, oid)| (name.clone(), oid.to_string()))
                .collect(),
        };
        let (_, descriptor) = full.encode()?;
        Ok(Snapshot {
            legacy: LegacySnapshot {
                default_branch: full.default_branch.clone(),
                refs_digest: descriptor.refs_digest,
            },
            full: Some((full, descriptor.body_blake3)),
        })
    }

    fn snapshot_path(&self, descriptor: &SnapshotDescriptor) -> object_store::path::Path {
        self.root.path(&format!(
            ".crab/http-server/v1/git-imports/{}/{}/snapshots/{}.json",
            self.key.scope_path(),
            self.key.id,
            descriptor.body_blake3
        ))
    }

    pub(in crate::git_import) async fn pin(&self, snapshot: &Snapshot) -> Result<(), ImportError> {
        let (full, _) = snapshot
            .full
            .as_ref()
            .ok_or(ImportError::LegacySnapshotUnavailable)?;
        let (body, descriptor) = full.encode()?;
        let mut stored = self.document.lock().await;
        if stored.0.capture_format != 2
            || full.job != self.key
            || full.request_digest != stored.0.digest
        {
            return Err(ImportError::LegacySnapshotUnavailable);
        }
        let pin = StoredSnapshot::Full(descriptor.clone());
        if let Some(current) = &stored.0.snapshot {
            return if current == &pin {
                Ok(())
            } else {
                Err(ImportError::SourceChanged)
            };
        }
        let path = self.snapshot_path(&descriptor);
        let created = self.store.put_if_absent_verified(&path, body.clone()).await;
        // An occupied immutable key or a lost create reply is reconciled by
        // exact bounded bytes. Neither an orphan object nor a hash grants pin authority.
        let readback = self
            .store
            .get_with_etag_bounded(&path, descriptor.body_bytes)
            .await;
        match readback {
            Ok((actual, _)) if actual == body => {}
            Ok(_) => {
                return Err(ImportError::Invalid(
                    "The immutable import snapshot differs",
                ));
            }
            Err(error) => {
                created?;
                return Err(error.into());
            }
        }
        let mut document = stored.0.clone();
        document.snapshot = Some(pin.clone());
        let outcome = self.persist(&mut stored, document).await;
        if outcome.is_err() {
            let (body, etag) = self
                .store
                .get_with_etag_bounded(&self.path, MAX_JOB_BYTES)
                .await?;
            let current: Document = serde_json::from_slice(&body)?;
            current.validate()?;
            if current.lease != self.lease
                || !current.active()?
                || current.digest != full.request_digest
                || current.snapshot.as_ref() != Some(&pin)
            {
                return Err(ImportError::LeaseLost);
            }
            *stored = (current, etag);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use crab_storage::Store;
    use futures_util::stream::BoxStream;
    use object_store::{
        GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
        PutMultipartOptions, PutOptions, PutPayload, PutResult, path::Path,
    };
    use serde_json::json;
    use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

    #[derive(Debug, Default)]
    struct LostReplies {
        inner: object_store::memory::InMemory,
        mode: AtomicU8,
        hits: AtomicUsize,
        entered: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }
    impl std::fmt::Display for LostReplies {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("snapshot reply test provider")
        }
    }
    #[async_trait]
    impl ObjectStore for LostReplies {
        async fn put_opts(
            &self,
            path: &Path,
            body: PutPayload,
            options: PutOptions,
        ) -> object_store::Result<PutResult> {
            let result = self.inner.put_opts(path, body, options).await?;
            let mode = self.mode.load(Ordering::SeqCst);
            let immutable = path.as_ref().contains("/snapshots/");
            if ((mode == 1 || mode == 3) && immutable
                || mode == 2 && !immutable && path.as_ref().ends_with(".json"))
                && self
                    .mode
                    .compare_exchange(mode, 0, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
            {
                self.hits.fetch_add(1, Ordering::SeqCst);
                if mode == 3 {
                    self.entered.notify_one();
                    self.release.notified().await;
                } else {
                    return Err(object_store::Error::Generic {
                        store: "snapshot reply test",
                        source: Box::new(std::io::Error::other("lost committed snapshot reply")),
                    });
                }
            }
            Ok(result)
        }
        async fn put_multipart_opts(
            &self,
            path: &Path,
            options: PutMultipartOptions,
        ) -> object_store::Result<Box<dyn MultipartUpload>> {
            self.inner.put_multipart_opts(path, options).await
        }
        async fn get_opts(
            &self,
            path: &Path,
            options: GetOptions,
        ) -> object_store::Result<GetResult> {
            self.inner.get_opts(path, options).await
        }
        fn delete_stream(
            &self,
            paths: BoxStream<'static, object_store::Result<Path>>,
        ) -> BoxStream<'static, object_store::Result<Path>> {
            self.inner.delete_stream(paths)
        }
        fn list(
            &self,
            prefix: Option<&Path>,
        ) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
            self.inner.list(prefix)
        }
        async fn list_with_delimiter(
            &self,
            prefix: Option<&Path>,
        ) -> object_store::Result<ListResult> {
            self.inner.list_with_delimiter(prefix).await
        }
        async fn copy_opts(
            &self,
            from: &Path,
            to: &Path,
            options: object_store::CopyOptions,
        ) -> object_store::Result<()> {
            self.inner.copy_opts(from, to, options).await
        }
    }

    async fn snapshot_fixture() -> (Jobs, Writer) {
        snapshot_fixture_store(Store::new(Arc::new(object_store::memory::InMemory::new()))).await
    }
    async fn snapshot_fixture_store(store: Store) -> (Jobs, Writer) {
        let root = StorageRoot::memory(store, "snapshot-contract");
        let catalog = CatalogStore::new(root);
        let jobs = Jobs::new(
            &catalog,
            &Identity {
                issuer: "https://issuer.example".into(),
                subject: "alice".into(),
                name: "Alice".into(),
            },
        );
        let request = ValidatedImport {
            source: "https://example.com/repo.git".into(),
            owner: "alice".into(),
            name: "repo".into(),
            description: "original".into(),
            visibility: Visibility::Private,
            properties: Default::default(),
            fork_source: None,
            default_branch_only: false,
            mirror: false,
            token: Some("replaceable-secret".into()),
        };
        let writer = jobs
            .create(Uuid::now_v7(), &request, None)
            .await
            .unwrap()
            .unwrap();
        (jobs, writer)
    }

    fn discovered() -> crate::git_import::native::Discovered {
        crate::git_import::native::Discovered {
            head: "main".into(),
            refs: [
                ("refs/heads/main".into(), "01".repeat(20)),
                ("refs/tags/v1".into(), "02".repeat(20)),
            ]
            .into(),
            peeled: [(
                "refs/tags/v1".into(),
                gix_hash::ObjectId::from_hex("03".repeat(20).as_bytes()).unwrap(),
            )]
            .into(),
        }
    }

    #[tokio::test]
    async fn snapshot_pin_binds_full_job_intent_and_heartbeat_never_loads_the_body() {
        let (jobs, writer) = snapshot_fixture().await;
        let snapshot = writer.capture(&discovered()).await.unwrap();
        writer.pin(&snapshot).await.unwrap();
        let loaded = writer.snapshot().await.unwrap().unwrap();
        assert_eq!(loaded.discovered().unwrap().refs, discovered().refs);
        assert_eq!(loaded.discovered().unwrap().peeled, discovered().peeled);
        assert_eq!(loaded.publication_digest(), snapshot.publication_digest());
        let (body, _) = jobs
            .root
            .store
            .get_with_etag_bounded(&writer.path, MAX_JOB_BYTES)
            .await
            .unwrap();
        let doc: Document = serde_json::from_slice(&body).unwrap();
        assert!(!String::from_utf8_lossy(&body).contains("replaceable-secret"));
        assert!(!String::from_utf8_lossy(&body).contains("refs/heads/main"));
        let Some(StoredSnapshot::Full(descriptor)) = doc.snapshot else {
            panic!("full descriptor required")
        };
        jobs.root
            .store
            .delete(&writer.snapshot_path(&descriptor))
            .await
            .unwrap();
        writer.heartbeat().await.unwrap();
        assert!(
            writer.snapshot().await.is_err(),
            "missing pinned body must never become a new capture"
        );
    }

    #[tokio::test]
    async fn pinned_snapshot_rejects_cross_job_noncanonical_and_conflicting_captures() {
        let (_, writer) = snapshot_fixture().await;
        let snapshot = writer.capture(&discovered()).await.unwrap();
        writer.pin(&snapshot).await.unwrap();
        let mut changed = discovered();
        changed.peeled.insert(
            "refs/tags/v1".into(),
            gix_hash::ObjectId::from_hex("04".repeat(20).as_bytes()).unwrap(),
        );
        assert!(matches!(
            writer.pin(&writer.capture(&changed).await.unwrap()).await,
            Err(ImportError::SourceChanged)
        ));
        let (_, other) = snapshot_fixture().await;
        assert!(
            other.pin(&snapshot).await.is_err(),
            "an OID/body from another job cannot authorize pinning"
        );
        let full = snapshot.full.as_ref().unwrap().0.clone();
        let (body, descriptor) = full.encode().unwrap();
        let path = writer.snapshot_path(&descriptor);
        writer
            .store
            .put_overwrite(&path, Bytes::from([body.as_ref(), b"\n"].concat()))
            .await
            .unwrap();
        assert!(writer.snapshot().await.is_err());
    }

    #[tokio::test]
    async fn legacy_capture_is_read_only_and_unknown_or_mixed_capture_shapes_are_rejected() {
        let (jobs, writer) = snapshot_fixture().await;
        let (body, _) = writer
            .store
            .get_with_etag_bounded(&writer.path, MAX_JOB_BYTES)
            .await
            .unwrap();
        let mut legacy: serde_json::Value = serde_json::from_slice(&body).unwrap();
        legacy.as_object_mut().unwrap().remove("capture_format");
        legacy["status"]["state"] = json!("failed");
        legacy["snapshot"] =
            json!({"default_branch":"main","refs_digest":refs_digest(&discovered().refs)});
        let bytes =
            serde_json::to_vec(&serde_json::from_value::<Document>(legacy.clone()).unwrap())
                .unwrap();
        let document: Document = serde_json::from_slice(&bytes).unwrap();
        document.validate().unwrap();
        assert_eq!(
            serde_json::to_vec(&document).unwrap(),
            bytes,
            "explicit legacy reader must preserve its canonical bytes"
        );
        writer
            .store
            .put_overwrite(&writer.path, Bytes::from(bytes))
            .await
            .unwrap();
        let status = serde_json::to_value(jobs.status(writer.key.id).await.unwrap()).unwrap();
        assert_eq!(status["recovery"], "legacy_snapshot_unavailable");
        assert_eq!(status["resumable"], false);
        for capture in [json!(null), json!(0), json!(3), json!(2)] {
            let mut value = legacy.clone();
            value["capture_format"] = capture;
            writer
                .store
                .put_overwrite(
                    &writer.path,
                    Bytes::from(serde_json::to_vec(&value).unwrap()),
                )
                .await
                .unwrap();
            assert!(jobs.status(writer.key.id).await.is_err());
        }
    }
    #[tokio::test]
    async fn lost_immutable_and_pin_replies_reconcile_exact_bytes_and_refresh_the_job_etag() {
        for mode in [1, 2] {
            let provider = Arc::new(LostReplies::default());
            let (_, writer) = snapshot_fixture_store(Store::new(provider.clone())).await;
            let snapshot = writer.capture(&discovered()).await.unwrap();
            provider.mode.store(mode, Ordering::SeqCst);
            writer.pin(&snapshot).await.unwrap();
            assert_eq!(provider.hits.load(Ordering::SeqCst), 1);
            assert_eq!(
                writer
                    .snapshot()
                    .await
                    .unwrap()
                    .unwrap()
                    .publication_digest(),
                snapshot.publication_digest()
            );
            writer.heartbeat().await.unwrap();
        }
    }

    #[tokio::test]
    async fn immutable_orphan_cannot_pin_after_a_new_worker_claims_the_job() {
        let provider = Arc::new(LostReplies::default());
        let (jobs, writer) = snapshot_fixture_store(Store::new(provider.clone())).await;
        let snapshot = writer.capture(&discovered()).await.unwrap();
        provider.mode.store(3, Ordering::SeqCst);
        let attempt = writer.pin(&snapshot);
        tokio::pin!(attempt);
        tokio::select! {
            _ = provider.entered.notified() => {},
            result = &mut attempt => panic!("pin escaped its immutable-create gate: {result:?}"),
        }
        jobs.expire(writer.key.id).await;
        let (_, request) = jobs
            .resume_request(writer.key.id, None, &["example.com".into()])
            .await
            .unwrap();
        let replacement = jobs
            .claim(writer.key.id, &request.unwrap())
            .await
            .unwrap()
            .unwrap();
        provider.release.notify_one();
        assert!(matches!(attempt.await, Err(ImportError::LeaseLost)));
        assert!(
            replacement.snapshot().await.unwrap().is_none(),
            "orphan immutable bytes confer no descriptor authority"
        );
    }

    #[tokio::test]
    async fn snapshot_and_job_serialization_reject_overflow_during_encoding() {
        assert_eq!(encode_bounded(&"é", 4).unwrap(), "\"é\"".as_bytes());
        assert!(encode_bounded(&"é", 3).is_err());
        let (_, writer) = snapshot_fixture().await;
        let mut full = writer.capture(&discovered()).await.unwrap().full.unwrap().0;
        let prefix = "x".repeat(320);
        for index in 0..99_998 {
            full.refs
                .insert(format!("refs/heads/{prefix}-{index}"), "01".repeat(20));
        }
        assert_eq!(full.refs.len(), MAX_SNAPSHOT_REFS);
        assert!(
            full.encode().is_err(),
            "encoded snapshot byte ceiling applies independently of the ref-count limit"
        );
    }
}
