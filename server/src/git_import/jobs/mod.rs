mod identity;
mod recovery;
pub(crate) use recovery::{LegacyPublication, legacy_publication, recovery_job};
mod snapshot;
use identity::lower_hex;
pub use identity::{JobKey, JobScope};
use snapshot::StoredSnapshot;
pub(super) use snapshot::{Snapshot, snapshots_prefix};

use super::{ImportError, ValidatedImport, source};
use crate::{
    auth::Identity,
    catalog::{CatalogStore, visibility::Visibility},
    cells::organization::properties::PropertyValue,
    storage_root::StorageRoot,
};
use bytes::Bytes;
use crab_storage::{ETag, StorageError};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const MAX_ACTIVE_JOBS: usize = 4;
const MAX_JOB_BYTES: u64 = 144 * 1024;
const LEASE: Duration = Duration::from_secs(60);
const HEARTBEAT: Duration = Duration::from_secs(15);

#[derive(Clone, Default)]
pub(super) struct Admission {
    active: Arc<Mutex<HashSet<(String, String)>>>,
}

impl Admission {
    pub(super) fn admit(&self, request: &ValidatedImport) -> Result<Slot, ImportError> {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let target = (
            request.owner.to_ascii_lowercase(),
            request.name.to_ascii_lowercase(),
        );
        if active.contains(&target) {
            return Err(ImportError::Conflict);
        }
        if active.len() >= MAX_ACTIVE_JOBS {
            return Err(ImportError::Busy);
        }
        active.insert(target.clone());
        Ok(Slot {
            admission: self.clone(),
            target,
        })
    }
}

pub(super) struct Slot {
    admission: Admission,
    target: (String, String),
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.admission
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.target);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum State {
    Queued,
    Running,
    Succeeded,
    Failed,
    Interrupted,
    Abandoned,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ImportRecoveryReason {
    LegacySnapshotUnavailable,
    UnpublishedProofUnsupported,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Status {
    pub(super) id: Uuid,
    pub(super) source: String,
    pub(super) owner: String,
    pub(super) name: String,
    #[serde(default)]
    pub(super) visibility: Visibility,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) properties: BTreeMap<Uuid, PropertyValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) fork_source: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fork_head: Option<super::ForkHead>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    default_branch_only: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) mirror: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) github: Option<GitHubProgress>,
    pub(super) state: State,
    message: String,
    #[serde(default)]
    pub(super) resumable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recovery: Option<ImportRecoveryReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    legacy_publication: Option<LegacyPublication>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repository: Option<Repository>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct GitHubProgress {
    pub(super) state: State,
    #[serde(flatten)]
    pub(super) counts: crate::cells::repository::github_import::Counts,
    pub(super) stage: GitHubStage,
    pub(super) reviewed_pulls: u64,
    pub(super) page: u32,
    pub(super) message: Option<String>,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum GitHubStage {
    Labels,
    Issues,
    Pulls,
    Comments,
    InlineComments,
    Reviews,
}

impl GitHubProgress {
    fn active(&self) -> bool {
        matches!(self.state, State::Queued | State::Running)
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct Repository {
    owner: String,
    name: String,
}

fn encode_bounded<T: Serialize>(value: &T, maximum: usize) -> Result<Vec<u8>, ImportError> {
    struct Bounded {
        bytes: Vec<u8>,
        maximum: usize,
        exceeded: bool,
    }
    impl std::io::Write for Bounded {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.bytes.len().saturating_add(bytes.len()) > self.maximum {
                self.exceeded = true;
                return Err(std::io::Error::other(
                    "import metadata exceeds its encoded bound",
                ));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut output = Bounded {
        bytes: Vec::new(),
        maximum,
        exceeded: false,
    };
    if let Err(error) = serde_json::to_writer(&mut output, value) {
        if output.exceeded {
            return Err(ImportError::Invalid(
                "The import metadata exceeds its encoded storage limit",
            ));
        }
        return Err(error.into());
    }
    Ok(output.bytes)
}

fn legacy_capture_format() -> u32 {
    1
}

fn is_legacy_capture(value: &u32) -> bool {
    *value == 1
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    #[serde(
        default = "legacy_capture_format",
        skip_serializing_if = "is_legacy_capture"
    )]
    capture_format: u32,
    digest: String,
    expires_at_ms: u128,
    status: Status,
    #[serde(default)]
    lease: Uuid,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    snapshot: Option<StoredSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    creator: Option<Creator>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Creator {
    pub(super) actor: Uuid,
    pub(super) member_identity: Option<Identity>,
}

impl Document {
    fn validate(&self) -> Result<(), ImportError> {
        if self.status.id.is_nil() || !lower_hex(&self.digest, 64) {
            return Err(ImportError::Invalid(
                "The import document identity is invalid",
            ));
        }
        let valid = snapshot::valid_capture(self.capture_format, self.snapshot.as_ref());
        if !valid {
            return Err(ImportError::Invalid(
                "The import capture format is unsupported",
            ));
        }
        Ok(())
    }

    fn visible(mut self) -> Result<Status, ImportError> {
        if matches!(self.status.state, State::Queued | State::Running)
            && now_ms()? >= self.expires_at_ms
        {
            self.status.state = State::Interrupted;
            self.status.message = "The import worker stopped reporting progress.".into();
        }
        let blocked_legacy = self.capture_format == 1
            && matches!(self.status.state, State::Failed | State::Interrupted);
        if blocked_legacy {
            self.status.recovery = Some(if self.snapshot.is_some() {
                ImportRecoveryReason::LegacySnapshotUnavailable
            } else {
                ImportRecoveryReason::UnpublishedProofUnsupported
            });
            self.status.message = "The original ref snapshot is unavailable. Ask an operator to inspect offline recovery; this job and its data are retained.".into();
        }
        self.status.resumable = !blocked_legacy
            && self.description.is_some()
            && matches!(self.status.state, State::Failed | State::Interrupted);
        if self.status.state == State::Succeeded
            && let Some(progress) = &mut self.status.github
        {
            if progress.active() && now_ms()? >= self.expires_at_ms {
                progress.state = State::Interrupted;
            }
            self.status.resumable = matches!(progress.state, State::Failed | State::Interrupted);
        }
        Ok(self.status)
    }

    fn active(&self) -> Result<bool, ImportError> {
        let github = self.status.state == State::Succeeded
            && self
                .status
                .github
                .as_ref()
                .is_some_and(GitHubProgress::active);
        Ok(
            (matches!(self.status.state, State::Queued | State::Running) || github)
                && now_ms()? < self.expires_at_ms,
        )
    }
}

pub(super) struct Jobs {
    catalog: CatalogStore,
    root: StorageRoot,
    scope: JobScope,
    viewer: Option<(Uuid, bool)>,
}

impl Jobs {
    pub(super) fn new(catalog: &CatalogStore, actor: &crate::auth::Identity) -> Self {
        let mut hash = blake3::Hasher::new_derive_key("crab git import jobs account v1");
        hash.update(actor.issuer.as_bytes());
        hash.update(&[0]);
        hash.update(actor.subject.as_bytes());
        Self {
            root: catalog.root().clone(),
            catalog: catalog.clone(),
            scope: JobScope::Account {
                digest: hash.finalize().to_hex().to_string(),
            },
            viewer: None,
        }
    }

    pub(super) fn for_organization(catalog: &CatalogStore, organization: Uuid) -> Self {
        Self {
            root: catalog.root().clone(),
            catalog: catalog.clone(),
            scope: JobScope::Organization { id: organization },
            viewer: None,
        }
    }

    pub(super) fn for_viewer(mut self, actor: Uuid, owner: bool) -> Self {
        self.viewer = Some((actor, owner));
        self
    }

    pub(super) fn key(&self, id: Uuid) -> JobKey {
        JobKey {
            scope: self.scope.clone(),
            id,
        }
    }

    fn path(&self, id: Uuid) -> object_store::path::Path {
        self.key(id).path(&self.root)
    }

    pub(super) fn repository_id(&self, id: Uuid) -> Result<Uuid, ImportError> {
        self.key(id).repository_id()
    }

    async fn document(&self, id: Uuid) -> Result<Option<(Document, ETag)>, ImportError> {
        match self
            .root
            .store
            .get_with_etag_bounded(&self.path(id), MAX_JOB_BYTES)
            .await
        {
            Ok((body, etag)) => {
                let document: Document = serde_json::from_slice(&body)?;
                document.validate()?;
                if document.status.id != id {
                    return Err(ImportError::Invalid(
                        "The import document belongs to another job",
                    ));
                }
                if let Some((actor, false)) = self.viewer
                    && !document
                        .creator
                        .as_ref()
                        .is_some_and(|creator| creator.actor == actor)
                {
                    return Err(ImportError::NotFound);
                }
                Ok(Some((document, etag)))
            }
            Err(StorageError::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    #[cfg(test)]
    pub(super) async fn expire(&self, id: Uuid) {
        let (mut job, etag) = self.document(id).await.unwrap().unwrap();
        job.expires_at_ms = 0;
        self.root
            .store
            .update(
                &self.path(id),
                Bytes::from(serde_json::to_vec(&job).unwrap()),
                etag,
            )
            .await
            .unwrap();
    }

    pub(super) async fn status(&self, id: Uuid) -> Result<Status, ImportError> {
        let (document, _) = self.document(id).await?.ok_or(ImportError::NotFound)?;
        self.projected(document).await
    }

    pub(super) async fn replay(
        &self,
        id: Uuid,
        request: &ValidatedImport,
    ) -> Result<Option<Status>, ImportError> {
        let Some((document, _)) = self.document(id).await? else {
            return Ok(None);
        };
        if document.digest != digest(request)? {
            return Err(ImportError::SubmissionConflict);
        }
        Ok(Some(self.projected(document).await?))
    }

    pub(super) async fn resume_request(
        &self,
        id: Uuid,
        token: Option<String>,
        allowed_hosts: &[String],
    ) -> Result<(Status, Option<ValidatedImport>), ImportError> {
        let (document, _) = self.document(id).await?.ok_or(ImportError::NotFound)?;
        let status = self.projected(document.clone()).await?;
        if !status.resumable {
            return Ok((status, None));
        }
        let description = document.description.ok_or(ImportError::Unavailable)?;
        let mut request = if let Some(fork_source) = status.fork_source {
            if token.is_some() {
                return Err(ImportError::Invalid(
                    "A Crab fork uses your signed-in account",
                ));
            }
            ValidatedImport {
                source: status.source.clone(),
                owner: status.owner.clone(),
                name: status.name.clone(),
                description,
                visibility: status.visibility,
                properties: BTreeMap::new(),
                fork_source: Some(fork_source),
                fork_head: status.fork_head.clone(),
                default_branch_only: status.default_branch_only,
                mirror: false,
                include_issues_and_pulls: false,
                token: None,
            }
        } else {
            source::stored_request(&status, description, token, allowed_hosts)?
        };
        request.properties.clone_from(&status.properties);
        if document.digest != digest(&request)? {
            return Err(ImportError::SubmissionConflict);
        }
        Ok((status, Some(request)))
    }

    pub(super) async fn claim(
        &self,
        id: Uuid,
        request: &ValidatedImport,
    ) -> Result<Option<Writer>, ImportError> {
        let (mut document, etag) = self.document(id).await?.ok_or(ImportError::NotFound)?;
        if document.digest != digest(request)? {
            return Err(ImportError::SubmissionConflict);
        }
        let status = self.projected(document.clone()).await?;
        if !status.resumable {
            return Ok(None);
        }
        document.lease = Uuid::now_v7();
        document.expires_at_ms = now_ms()? + LEASE.as_millis();
        document.status = status;
        document.status.resumable = false;
        if document.status.state == State::Succeeded {
            let github = document
                .status
                .github
                .as_mut()
                .ok_or(ImportError::DestinationChanged)?;
            github.state = State::Queued;
            github.message = None;
        } else {
            document.status.state = State::Queued;
            document.status.message = "Queued to resume import".into();
        }
        let path = self.path(id);
        match self
            .root
            .store
            .update(
                &path,
                Bytes::from(encode_bounded(&document, MAX_JOB_BYTES as usize)?),
                etag,
            )
            .await
        {
            Ok(etag) => Ok(Some(Writer::new(
                self.catalog.clone(),
                self.key(id),
                path,
                document,
                etag,
            ))),
            Err(StorageError::StateConflict { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) async fn create(
        &self,
        id: Uuid,
        request: &ValidatedImport,
        member_identity: Option<Identity>,
    ) -> Result<Option<Writer>, ImportError> {
        self.catalog
            .require_unretired(
                self.repository_id(id)?,
                &format!("git-imports/{}", self.repository_id(id)?),
            )
            .await
            .map_err(ImportError::Catalog)?;
        let status = Status {
            id,
            source: request.source.clone(),
            owner: request.owner.clone(),
            name: request.name.clone(),
            visibility: request.visibility,
            properties: request.properties.clone(),
            fork_source: request.fork_source,
            fork_head: request.fork_head.clone(),
            default_branch_only: request.default_branch_only,
            mirror: request.mirror,
            github: request.include_issues_and_pulls.then_some(GitHubProgress {
                state: State::Queued,
                counts: Default::default(),
                stage: GitHubStage::Labels,
                reviewed_pulls: 0,
                page: 1,
                message: None,
            }),
            state: State::Queued,
            message: "Queued for import".into(),
            resumable: false,
            recovery: None,
            legacy_publication: None,
            repository: None,
        };
        let document = Document {
            capture_format: 2,
            digest: digest(request)?,
            expires_at_ms: now_ms()? + LEASE.as_millis(),
            status,
            lease: Uuid::now_v7(),
            description: Some(request.description.clone()),
            snapshot: None,
            creator: self.viewer.map(|(actor, _)| Creator {
                actor,
                member_identity,
            }),
        };
        let path = self.path(id);
        let store = self.root.store.clone();
        // Leave space for the terminal message and projected repository address.
        let body = encode_bounded(&document, (MAX_JOB_BYTES - 1024) as usize)?;
        match store
            .create_strict_with_etag(&path, Bytes::from(body))
            .await
        {
            Ok(etag) => Ok(Some(Writer::new(
                self.catalog.clone(),
                self.key(id),
                path,
                document,
                etag,
            ))),
            Err(StorageError::StateConflict { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) async fn abandon(&self, id: Uuid) -> Result<AbandonedJob, ImportError> {
        const MAX_CAS_ATTEMPTS: usize = 8;
        for _ in 0..MAX_CAS_ATTEMPTS {
            let (mut document, etag) = self.document(id).await?.ok_or(ImportError::NotFound)?;
            let key = self.key(id);
            let repository_id = key.repository_id()?;
            let (catalog, _) = self.catalog.load().await.map_err(ImportError::Catalog)?;
            if catalog.retired_import(&key).is_some() {
                return Ok(AbandonedJob {
                    status: self.projected(document).await?,
                    cleanup: None,
                });
            }
            if catalog.repositories.iter().any(|record| {
                record.id == repository_id
                    && record.application == crate::catalog::RepositoryApplicationState::CellReady
            }) {
                return Err(ImportError::AlreadySucceeded);
            }
            let projected = self.projected(document.clone()).await?;
            if projected.state == State::Succeeded {
                return Err(ImportError::AlreadySucceeded);
            }
            if document.capture_format == 1 && projected.recovery.is_some() {
                return Err(ImportError::LegacySnapshotUnavailable);
            }
            let snapshot_path = match &document.snapshot {
                Some(StoredSnapshot::Full(descriptor)) => {
                    Some(snapshot::descriptor_path(&self.root, &key, descriptor))
                }
                _ => None,
            };
            if document.status.state == State::Abandoned {
                return Ok(AbandonedJob {
                    status: projected,
                    cleanup: Some(CleanupTarget {
                        key,
                        repository_id,
                        mirror: document.status.mirror,
                        snapshot_path,
                    }),
                });
            }
            let mirror = document.status.mirror;
            document.lease = Uuid::now_v7();
            document.expires_at_ms = 0;
            document.status.state = State::Abandoned;
            document.status.resumable = false;
            document.status.recovery = None;
            document.status.legacy_publication = None;
            document.status.repository = None;
            document.status.message = "Import cancelled; temporary artifacts cleaned up.".into();
            document.snapshot = None;
            let body = encode_bounded(&document, MAX_JOB_BYTES as usize)?;
            match self
                .root
                .store
                .update(&self.path(id), Bytes::from(body), etag)
                .await
            {
                Ok(_) => {
                    return Ok(AbandonedJob {
                        status: document.visible()?,
                        cleanup: Some(CleanupTarget {
                            key,
                            repository_id,
                            mirror,
                            snapshot_path,
                        }),
                    });
                }
                Err(StorageError::StateConflict { .. }) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(ImportError::LeaseLost)
    }
}

#[derive(Clone, Debug)]
pub(super) struct CleanupTarget {
    pub(super) key: JobKey,
    pub(super) repository_id: Uuid,
    pub(super) mirror: bool,
    pub(super) snapshot_path: Option<object_store::path::Path>,
}

pub(super) struct AbandonedJob {
    pub(super) status: Status,
    pub(super) cleanup: Option<CleanupTarget>,
}

pub(super) struct Writer {
    catalog: CatalogStore,
    root: StorageRoot,
    key: JobKey,
    store: crab_storage::Store,
    path: object_store::path::Path,
    lease: Uuid,
    document: tokio::sync::Mutex<(Document, ETag)>,
}

impl Writer {
    fn new(
        catalog: CatalogStore,
        key: JobKey,
        path: object_store::path::Path,
        document: Document,
        etag: ETag,
    ) -> Self {
        let root = catalog.root().clone();
        Self {
            store: root.store.clone(),
            root,
            catalog,
            key,
            path,
            lease: document.lease,
            document: tokio::sync::Mutex::new((document, etag)),
        }
    }

    pub(super) fn key(&self) -> &JobKey {
        &self.key
    }

    pub(super) async fn status(&self) -> Status {
        self.document.lock().await.0.status.clone()
    }

    pub(super) async fn require_full_capture(&self) -> Result<(), ImportError> {
        if self.document.lock().await.0.capture_format != 2 {
            return Err(ImportError::LegacySnapshotUnavailable);
        }
        Ok(())
    }

    pub(super) async fn creator(&self) -> Option<Creator> {
        self.document.lock().await.0.creator.clone()
    }

    async fn verify_retirement(&self) -> Result<(), ImportError> {
        let destination = self.key.repository_id()?;
        self.catalog
            .require_unretired(destination, &format!("git-imports/{destination}"))
            .await
            .map_err(ImportError::Catalog)
    }

    pub(super) async fn verify(&self) -> Result<(), ImportError> {
        self.verify_phase(false).await
    }

    pub(super) async fn verify_github(&self) -> Result<(), ImportError> {
        self.verify_phase(true).await
    }

    async fn verify_phase(&self, github: bool) -> Result<(), ImportError> {
        self.verify_retirement().await?;
        let (body, _) = self
            .store
            .get_with_etag_bounded(&self.path, MAX_JOB_BYTES)
            .await?;
        let document: Document = serde_json::from_slice(&body)?;
        document.validate()?;
        if document.status.id != self.key.id
            || document.lease != self.lease
            || (document.status.state == State::Succeeded) != github
            || !document.active()?
        {
            return Err(ImportError::LeaseLost);
        }
        Ok(())
    }

    pub(super) async fn update(&self, state: State, message: &str) -> Result<(), ImportError> {
        let mut stored = self.document.lock().await;
        let mut document = stored.0.clone();
        document.status.state = state;
        document.status.message = message.into();
        if state == State::Succeeded {
            document.status.repository = Some(Repository {
                owner: document.status.owner.clone(),
                name: document.status.name.clone(),
            });
        }
        self.persist(&mut stored, document).await
    }

    pub(super) async fn github_progress(
        &self,
        progress: &GitHubProgress,
    ) -> Result<(), ImportError> {
        let mut stored = self.document.lock().await;
        let mut document = stored.0.clone();
        document.status.github = Some(progress.clone());
        self.persist(&mut stored, document).await
    }

    // Keep polling the worker while a heartbeat waits for the document lock.
    // Finish any in-flight CAS before the worker writes its terminal status.
    pub(super) async fn with_heartbeat(
        &self,
        cancellation: &CancellationToken,
        work: impl Future<Output = Result<(), ImportError>>,
    ) -> Result<(), ImportError> {
        let finished = CancellationToken::new();
        let run = async {
            let result = work.await;
            finished.cancel();
            result
        };
        let heartbeat = async {
            let mut interval =
                tokio::time::interval_at(tokio::time::Instant::now() + HEARTBEAT, HEARTBEAT);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    () = finished.cancelled() => break,
                    _ = interval.tick() => {
                        if let Err(error) = self.heartbeat().await {
                            tracing::warn!(error = ?error, "Git import status heartbeat failed");
                            cancellation.cancel();
                            break;
                        }
                    }
                }
            }
        };
        let (result, ()) = tokio::join!(run, heartbeat);
        result
    }

    pub(super) async fn heartbeat(&self) -> Result<(), ImportError> {
        let mut stored = self.document.lock().await;
        let document = stored.0.clone();
        self.persist(&mut stored, document).await
    }

    async fn persist(
        &self,
        stored: &mut (Document, ETag),
        mut document: Document,
    ) -> Result<(), ImportError> {
        self.verify_retirement().await?;
        if !stored.0.active()? {
            return Err(ImportError::LeaseLost);
        }
        document.expires_at_ms = now_ms()? + LEASE.as_millis();
        // Heartbeat writes obey the same hard limit before allocation grows.
        let body = encode_bounded(&document, MAX_JOB_BYTES as usize)?;
        // A replaced worker cannot overwrite a newer claim or its result.
        match self
            .store
            .update(&self.path, Bytes::from(body), stored.1.clone())
            .await
        {
            Ok(etag) => {
                *stored = (document, etag);
                Ok(())
            }
            Err(StorageError::StateConflict { .. }) => Err(ImportError::LeaseLost),
            Err(error) => Err(error.into()),
        }
    }
}

fn now_ms() -> Result<u128, ImportError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|time| time.as_millis())
        .map_err(|error| ImportError::Io(std::io::Error::other(error)))
}

fn digest(request: &ValidatedImport) -> Result<String, ImportError> {
    // A credential can change without changing the identity of the operation.
    let intent = (
        &request.source,
        &request.owner,
        &request.name,
        &request.description,
    );
    let encoded = match request.fork_source {
        Some(source) => serde_json::to_vec(&(source, intent))?,
        None => serde_json::to_vec(&intent)?,
    };
    let mut hash = blake3::Hasher::new();
    hash.update(&encoded);
    // Existing private jobs keep their identity. Publication intent is bound
    // separately from replaceable source credentials.
    if request.visibility.is_public() {
        hash.update(b"\0public");
    }
    if let Some(head) = &request.fork_head {
        hash.update(b"\0fork-head");
        hash.update(&serde_json::to_vec(head)?);
    }
    if request.default_branch_only {
        hash.update(b"\0default-branch-only");
    }
    if request.include_issues_and_pulls {
        hash.update(b"\0github-issues-and-pulls");
    }
    if request.mirror {
        hash.update(b"\0pull-mirror");
    }
    if !request.properties.is_empty() {
        hash.update(b"\0properties");
        hash.update(&serde_json::to_vec(&request.properties)?);
    }
    Ok(hash.finalize().to_hex().to_string())
}

#[cfg(test)]
pub(crate) mod tests;
