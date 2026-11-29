use super::{ImportError, ValidatedImport, source};
use crate::{
    auth::{AccountAuthority, Identity},
    catalog::visibility::Visibility,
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
use uuid::Uuid;

const MAX_ACTIVE_JOBS: usize = 4;
const MAX_JOB_BYTES: u64 = 144 * 1024;
const LEASE: Duration = Duration::from_secs(60);
pub(super) const HEARTBEAT: Duration = Duration::from_secs(15);

pub(crate) mod preparation;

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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    default_branch_only: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) mirror: bool,
    state: State,
    message: String,
    #[serde(default)]
    pub(super) resumable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    repository: Option<Repository>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Repository {
    owner: String,
    name: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Snapshot {
    pub(super) default_branch: String,
    refs_digest: String,
}

impl Snapshot {
    pub(super) fn new(default_branch: String, refs: &BTreeMap<String, String>) -> Self {
        Self {
            default_branch,
            refs_digest: Self::digest(refs),
        }
    }

    pub(super) fn matches(&self, head: &str, refs: &BTreeMap<String, String>) -> bool {
        head.strip_prefix("refs/heads/") == Some(&self.default_branch)
            && self.refs_digest == Self::digest(refs)
    }

    pub(super) fn publication_digest(&self) -> [u8; 32] {
        let mut hash =
            blake3::Hasher::new_derive_key("crab organization Git import publication v1");
        hash.update(self.default_branch.as_bytes());
        hash.update(&[0]);
        hash.update(self.refs_digest.as_bytes());
        *hash.finalize().as_bytes()
    }

    fn digest(refs: &BTreeMap<String, String>) -> String {
        let mut hash = blake3::Hasher::new_derive_key("crab git import refs v1");
        for (name, oid) in refs {
            // Ref names cannot contain a NUL, so each field has an exact boundary.
            hash.update(name.as_bytes());
            hash.update(&[0]);
            hash.update(oid.as_bytes());
            hash.update(&[0]);
        }
        hash.finalize().to_hex().to_string()
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema_version: u32,
    scope: Scope,
    destination: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preparation: Option<String>,
    digest: String,
    expires_at_ms: u128,
    status: Status,
    #[serde(default)]
    lease: Uuid,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    snapshot: Option<Snapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    creator: Option<Creator>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Creator {
    pub(super) actor: Uuid,
    pub(super) member_identity: Option<Identity>,
}

impl Document {
    fn valid(&self, scope: Scope, id: Uuid) -> bool {
        let valid_scope = match self.scope {
            Scope::Account { account } => !account.is_nil(),
            Scope::Organization { organization } => !organization.is_nil(),
            Scope::Local => true,
        };
        self.schema_version == 2
            && self.scope == scope
            && valid_scope
            && self.status.id == id
            && !id.is_nil()
            && !self.destination.is_nil()
            && self
                .creator
                .as_ref()
                .is_none_or(|creator| !creator.actor.is_nil())
    }

    fn visible(mut self) -> Result<Status, ImportError> {
        if matches!(self.status.state, State::Queued | State::Running)
            && now_ms()? >= self.expires_at_ms
        {
            self.status.state = State::Interrupted;
            self.status.message = "The import worker stopped reporting progress.".into();
        }
        self.status.resumable = self.description.is_some()
            && matches!(self.status.state, State::Failed | State::Interrupted);
        Ok(self.status)
    }

    fn active(&self) -> Result<bool, ImportError> {
        Ok(matches!(self.status.state, State::Queued | State::Running)
            && now_ms()? < self.expires_at_ms)
    }
}

pub(super) struct Jobs {
    root: StorageRoot,
    scope: Scope,
    viewer: Option<(Uuid, bool)>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Scope {
    Account { account: Uuid },
    Organization { organization: Uuid },
    Local,
}

impl Jobs {
    pub(super) fn new(root: &StorageRoot, authority: AccountAuthority) -> Self {
        let scope = match authority {
            AccountAuthority::Account { account } => Scope::Account { account },
            AccountAuthority::Local => Scope::Local,
        };
        Self {
            root: root.clone(),
            scope,
            viewer: None,
        }
    }

    pub(super) fn for_organization(root: &StorageRoot, organization: Uuid) -> Self {
        Self {
            root: root.clone(),
            scope: Scope::Organization { organization },
            viewer: None,
        }
    }

    pub(super) fn for_viewer(mut self, actor: Uuid, owner: bool) -> Self {
        self.viewer = Some((actor, owner));
        self
    }

    fn path(&self, id: Uuid) -> object_store::path::Path {
        let scope = match self.scope {
            Scope::Account { account } => format!("accounts/{account}"),
            Scope::Organization { organization } => format!("organizations/{organization}"),
            Scope::Local => "local".into(),
        };
        self.root.path(&format!(
            ".crab/http-server/v2/git-imports/{scope}/{id}.json"
        ))
    }

    fn repository_id(&self, id: Uuid) -> Uuid {
        let mut hash = blake3::Hasher::new_derive_key("crab git import destination v2");
        match self.scope {
            Scope::Account { account } => {
                hash.update(b"account\0");
                hash.update(account.as_bytes());
            }
            Scope::Organization { organization } => {
                hash.update(b"organization\0");
                hash.update(organization.as_bytes());
            }
            Scope::Local => {
                hash.update(b"local\0");
            }
        };
        hash.update(id.as_bytes());
        let mut bytes = [0; 16];
        bytes.copy_from_slice(&hash.finalize().as_bytes()[..16]);
        uuid::Builder::from_custom_bytes(bytes).into_uuid()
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
                if !document.valid(self.scope, id) {
                    return Err(ImportError::Unavailable);
                }
                if let Some(frame) = &document.preparation
                    && !preparation::ready(&self.root, self.scope, id, document.destination, frame)
                        .await?
                {
                    return Err(ImportError::Unavailable);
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
        self.document(id)
            .await?
            .ok_or(ImportError::NotFound)?
            .0
            .visible()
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
        Ok(Some(document.visible()?))
    }

    pub(super) async fn resume_request(
        &self,
        id: Uuid,
        token: Option<String>,
        allowed_hosts: &[String],
    ) -> Result<(Status, Option<ValidatedImport>), ImportError> {
        let (document, _) = self.document(id).await?.ok_or(ImportError::NotFound)?;
        let status = document.clone().visible()?;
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
                default_branch_only: status.default_branch_only,
                mirror: false,
                token: None,
            }
        } else {
            source::stored_request(
                status.source.clone(),
                status.owner.clone(),
                status.name.clone(),
                description,
                status.visibility,
                token,
                status.mirror,
                allowed_hosts,
            )?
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
        if !document.clone().visible()?.resumable {
            return Ok(None);
        }
        document.lease = Uuid::now_v7();
        document.expires_at_ms = now_ms()? + LEASE.as_millis();
        document.status.state = State::Queued;
        document.status.message = "Queued to resume import".into();
        let path = self.path(id);
        match self
            .root
            .store
            .update(&path, Bytes::from(serde_json::to_vec(&document)?), etag)
            .await
        {
            Ok(etag) => Ok(Some(Writer::new(self.root.clone(), path, document, etag))),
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
        let status = Status {
            id,
            source: request.source.clone(),
            owner: request.owner.clone(),
            name: request.name.clone(),
            visibility: request.visibility,
            properties: request.properties.clone(),
            fork_source: request.fork_source,
            default_branch_only: request.default_branch_only,
            mirror: request.mirror,
            state: State::Queued,
            message: "Queued for import".into(),
            resumable: false,
            repository: None,
        };
        let document = Document {
            schema_version: 2,
            scope: self.scope,
            destination: self.repository_id(id),
            preparation: None,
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
        if !document.valid(self.scope, id) {
            return Err(ImportError::Unavailable);
        }
        let path = self.path(id);
        let store = self.root.store.clone();
        let body = serde_json::to_vec(&document)?;
        // Leave space for the terminal message and projected repository address.
        if body.len() as u64 > MAX_JOB_BYTES - 1024 {
            return Err(ImportError::Invalid("The Git import request is too large"));
        }
        match store
            .create_strict_with_etag(&path, Bytes::from(body))
            .await
        {
            Ok(etag) => Ok(Some(Writer::new(self.root.clone(), path, document, etag))),
            Err(StorageError::StateConflict { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

pub(super) struct Writer {
    root: StorageRoot,
    path: object_store::path::Path,
    lease: Uuid,
    document: tokio::sync::Mutex<(Document, ETag)>,
}

impl Writer {
    fn new(
        root: StorageRoot,
        path: object_store::path::Path,
        document: Document,
        etag: ETag,
    ) -> Self {
        Self {
            root,
            path,
            lease: document.lease,
            document: tokio::sync::Mutex::new((document, etag)),
        }
    }

    pub(super) async fn queued(&self) -> Status {
        self.document.lock().await.0.status.clone()
    }

    pub(super) async fn snapshot(&self) -> Option<Snapshot> {
        self.document.lock().await.0.snapshot.clone()
    }

    pub(super) async fn creator(&self) -> Option<Creator> {
        self.document.lock().await.0.creator.clone()
    }

    pub(super) async fn repository_id(&self) -> Uuid {
        // A prepared retained job keeps its original destination even when its
        // account scope changes. Re-deriving here would retarget a resumed import.
        self.document.lock().await.0.destination
    }

    pub(super) async fn pin(&self, snapshot: &Snapshot) -> Result<(), ImportError> {
        let mut stored = self.document.lock().await;
        if let Some(current) = &stored.0.snapshot {
            return if current == snapshot {
                Ok(())
            } else {
                Err(ImportError::SourceChanged)
            };
        }
        let mut document = stored.0.clone();
        document.snapshot = Some(snapshot.clone());
        self.persist(&mut stored, document).await
    }

    pub(super) async fn verify(&self) -> Result<(), ImportError> {
        let (scope, id, destination) = {
            let stored = self.document.lock().await;
            (stored.0.scope, stored.0.status.id, stored.0.destination)
        };
        let (body, _) = self
            .root
            .store
            .get_with_etag_bounded(&self.path, MAX_JOB_BYTES)
            .await?;
        let document: Document = serde_json::from_slice(&body)?;
        if !document.valid(scope, id) {
            return Err(ImportError::Unavailable);
        }
        if let Some(frame) = &document.preparation
            && !preparation::ready(&self.root, scope, id, destination, frame).await?
        {
            return Err(ImportError::Unavailable);
        }
        if document.lease != self.lease
            || document.destination != destination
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
        if !stored.0.active()? {
            return Err(ImportError::LeaseLost);
        }
        document.expires_at_ms = now_ms()? + LEASE.as_millis();
        let body = serde_json::to_vec(&document)?;
        // The durable status reader must always be able to read the lease.
        if body.len() as u64 > MAX_JOB_BYTES {
            return Err(ImportError::Invalid(
                "The Git import metadata exceeds the storage limit",
            ));
        }
        // A replaced worker cannot overwrite a newer claim or its result.
        match self
            .root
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
    if request.default_branch_only {
        hash.update(b"\0default-branch-only");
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
mod tests;
