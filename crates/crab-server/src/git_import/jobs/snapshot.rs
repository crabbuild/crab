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
        descriptor_path(&self.root, &self.key, descriptor)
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

pub(in crate::git_import) fn snapshots_prefix(
    root: &StorageRoot,
    key: &JobKey,
) -> object_store::path::Path {
    root.path(&format!(
        ".crab/http-server/v1/git-imports/{}/{}/snapshots",
        key.scope_path(),
        key.id
    ))
}

pub(in crate::git_import) fn descriptor_path(
    root: &StorageRoot,
    key: &JobKey,
    descriptor: &SnapshotDescriptor,
) -> object_store::path::Path {
    root.path(&format!(
        ".crab/http-server/v1/git-imports/{}/{}/snapshots/{}.json",
        key.scope_path(),
        key.id,
        descriptor.body_blake3
    ))
}

#[cfg(test)]
#[path = "snapshot_tests.rs"]
mod tests;
