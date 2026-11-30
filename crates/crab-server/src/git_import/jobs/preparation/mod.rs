use super::*;
use crate::{app, cells::directory::IdentityKey};
use serde_json::Value;

const MAX_FRAME_BYTES: u64 = 2 * 1024 * 1024;

pub(crate) mod inventory;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("Import preparation changed; inspect the frame again")]
    Conflict,
    #[error("Import preparation was interrupted; retry the same frame")]
    Cancelled,
    #[error("Import preparation storage failed")]
    Storage(#[from] StorageError),
    #[error("Import preparation encoding failed")]
    Json(#[from] serde_json::Error),
    #[error("Import preparation authority is unavailable")]
    Authority(#[source] Box<app::Error>),
    #[error("Import preparation clock is invalid")]
    Clock(#[from] std::time::SystemTimeError),
    #[error("Import preparation timestamp is invalid")]
    Timestamp(#[from] std::num::TryFromIntError),
}

impl Error {
    pub(crate) fn authority(error: app::Error) -> Self {
        Self::Authority(Box::new(error))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Origin {
    Account { identity: IdentityKey },
    Organization { organization: Uuid },
    Local,
}

impl Origin {
    fn legacy_scope(&self) -> String {
        match self {
            Self::Organization { organization } => format!("organizations/{organization}"),
            Self::Account { identity } => legacy_account(identity).to_hex().to_string(),
            Self::Local => legacy_account(&local_identity()).to_hex().to_string(),
        }
    }

    pub(crate) fn destination(&self, id: Uuid) -> Uuid {
        let mut hash = blake3::Hasher::new_derive_key("crab git import destination v1");
        match self {
            Self::Organization { organization } => hash.update(organization.as_bytes()),
            Self::Account { identity } => hash.update(legacy_account(identity).as_bytes()),
            Self::Local => hash.update(legacy_account(&local_identity()).as_bytes()),
        };
        hash.update(id.as_bytes());
        let mut bytes = [0; 16];
        bytes.copy_from_slice(&hash.finalize().as_bytes()[..16]);
        uuid::Builder::from_custom_bytes(bytes).into_uuid()
    }
}

fn local_identity() -> IdentityKey {
    let identity = Identity::local();
    IdentityKey {
        issuer: identity.issuer,
        subject: identity.subject,
    }
}

fn legacy_account(identity: &IdentityKey) -> blake3::Hash {
    let mut hash = blake3::Hasher::new_derive_key("crab git import jobs account v1");
    hash.update(identity.issuer.as_bytes());
    hash.update(&[0]);
    hash.update(identity.subject.as_bytes());
    hash.finalize()
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    pub origin: Origin,
    pub jobs: Vec<Uuid>,
}

impl Query {
    pub(crate) fn validate(&mut self) -> Result<(), Error> {
        self.jobs.sort_unstable();
        if self.jobs.is_empty()
            || self.jobs.len() > 8
            || self.jobs.iter().any(Uuid::is_nil)
            || self.jobs.windows(2).any(|pair| pair[0] == pair[1])
        {
            return Err(Error::Invalid(
                "Choose one to eight distinct import job IDs",
            ));
        }
        match &self.origin {
            Origin::Account { identity } => identity
                .validate()
                .map_err(app::Error::Cell)
                .map_err(Error::authority),
            Origin::Organization { organization } if organization.is_nil() => {
                Err(Error::Invalid("Organization UUID is invalid"))
            }
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub job: Uuid,
    pub destination: Uuid,
    pub source_digest: String,
    pub target_digest: Option<String>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Issue {
    MissingAccount,
    MissingBoundAccount { account: Uuid },
    ActiveJob { job: Uuid },
}

#[derive(Serialize)]
pub(crate) struct Frame {
    pub query: Query,
    pub digest: String,
    pub entries: Vec<Entry>,
    pub issues: Vec<Issue>,
    #[serde(skip)]
    pub bound_accounts: Vec<Uuid>,
    source: String,
    target: Option<Scope>,
    #[serde(skip)]
    original: Vec<Vec<u8>>,
    #[serde(skip)]
    targets: Vec<Value>,
}

fn frame_digest(
    query: &Query,
    source: &str,
    target: Option<Scope>,
    entries: &[Entry],
) -> Result<String, Error> {
    let mut originals = entries.to_vec();
    for entry in &mut originals {
        entry.target_digest = None;
    }
    let binding = serde_json::to_vec(&(query, source, target, originals))?;
    Ok(blake3::Hash::from_bytes(blake3::derive_key(
        "crab import identity frame v1",
        &binding,
    ))
    .to_hex()
    .to_string())
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn legacy_path(root: &StorageRoot, origin: &Origin, job: Uuid) -> object_store::path::Path {
    let scope = origin.legacy_scope();
    root.path(&format!(
        ".crab/http-server/v1/git-imports/{scope}/{job}.json"
    ))
}

fn receipt_path(root: &StorageRoot, digest: &str) -> Result<object_store::path::Path, Error> {
    if !valid_digest(digest) {
        return Err(Error::Invalid("Preparation digest is invalid"));
    }
    Ok(root.path(&format!(
        ".crab/http-server/v2/git-imports/preparation/{digest}.json"
    )))
}

pub(crate) async fn inspect(
    root: &StorageRoot,
    mut query: Query,
    source: &str,
    account: Option<Uuid>,
) -> Result<Frame, Error> {
    query.validate()?;
    if !valid_digest(source) || account.is_some_and(|id| id.is_nil()) {
        return Err(Error::Invalid("Preparation source or account is invalid"));
    }
    let target = match &query.origin {
        Origin::Account { .. } => account.map(|account| Scope::Account { account }),
        Origin::Organization { organization } => Some(Scope::Organization {
            organization: *organization,
        }),
        Origin::Local => Some(Scope::Local),
    };
    let mut frame = Frame {
        query,
        source: source.into(),
        digest: String::new(),
        target,
        entries: Vec::new(),
        issues: Vec::new(),
        bound_accounts: Vec::new(),
        original: Vec::new(),
        targets: Vec::new(),
    };
    if target.is_none() {
        frame.issues.push(Issue::MissingAccount);
    }
    if let Some(account) = account {
        frame.bound_accounts.push(account);
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    for job in &frame.query.jobs {
        let path = legacy_path(root, &frame.query.origin, *job);
        let (body, _) = root
            .store
            .get_with_etag_bounded(&path, MAX_JOB_BYTES)
            .await?;
        let value: Value = serde_json::from_slice(&body)?;
        let object = value
            .as_object()
            .ok_or(Error::Invalid("Retained import document is invalid"))?;
        if object.keys().any(|key| {
            !matches!(
                key.as_str(),
                "digest"
                    | "expires_at_ms"
                    | "status"
                    | "lease"
                    | "description"
                    | "snapshot"
                    | "creator"
            )
        }) {
            return Err(Error::Invalid(
                "Retained import format is unsupported or already mixed",
            ));
        }
        let status: Status = serde_json::from_value(
            value
                .get("status")
                .cloned()
                .ok_or(Error::Invalid("Import status is missing"))?,
        )?;
        if status.id != *job {
            return Err(Error::Invalid("Retained job does not match its object key"));
        }
        let expires: u128 = serde_json::from_value(
            value
                .get("expires_at_ms")
                .cloned()
                .ok_or(Error::Invalid("Import lease is missing"))?,
        )?;
        if matches!(status.state, State::Queued | State::Running) && now < expires {
            frame.issues.push(Issue::ActiveJob { job: *job });
        }
        if let Some(creator) = value.get("creator").filter(|value| !value.is_null()) {
            if let Some(identity) = creator
                .get("member_identity")
                .filter(|value| !value.is_null())
                && identity.as_object().is_none_or(|identity| {
                    identity
                        .keys()
                        .any(|key| !matches!(key.as_str(), "issuer" | "subject" | "name"))
                })
            {
                return Err(Error::Invalid(
                    "Retained creator identity has unsupported fields",
                ));
            }
            let creator: Creator = serde_json::from_value(creator.clone())?;
            if creator.actor.is_nil() {
                return Err(Error::Invalid("Retained creator UUID is invalid"));
            }
            frame.bound_accounts.push(creator.actor);
        }
        frame.entries.push(Entry {
            job: *job,
            destination: frame.query.origin.destination(*job),
            source_digest: blake3::hash(&body).to_hex().to_string(),
            target_digest: None,
        });
        frame.original.push(body.to_vec());
        frame.targets.push(value);
    }
    frame.bound_accounts.sort_unstable();
    frame.bound_accounts.dedup();
    frame.digest = frame_digest(&frame.query, &frame.source, frame.target, &frame.entries)?;
    if let Some(target) = frame.target {
        for (value, entry) in frame.targets.iter_mut().zip(&mut frame.entries) {
            value["schema_version"] = 2.into();
            value["scope"] = serde_json::to_value(target)?;
            value["destination"] = serde_json::to_value(entry.destination)?;
            value["preparation"] = frame.digest.clone().into();
            let bytes = target_body(value, target, entry.job, entry.destination, &frame.digest)?;
            entry.target_digest = Some(blake3::hash(&bytes).to_hex().to_string());
        }
    }
    Ok(frame)
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Receipt {
    pub schema_version: u32,
    pub digest: String,
    pub source: String,
    pub query: Query,
    pub actor: Uuid,
    pub reason: String,
    pub occurred_at_ms: u64,
    pub entries: Vec<Entry>,
    pub complete: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    receipt: Receipt,
    target: Scope,
    targets: Vec<Value>,
}

fn target_body(
    value: &Value,
    scope: Scope,
    job: Uuid,
    destination: Uuid,
    frame: &str,
) -> Result<Vec<u8>, Error> {
    let document: Document = serde_json::from_value(value.clone())?;
    if !document.valid(scope, job)
        || document.destination != destination
        || document.preparation.as_deref() != Some(frame)
    {
        return Err(Error::Invalid(
            "Prepared target no longer matches its receipt",
        ));
    }
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() as u64 > MAX_JOB_BYTES {
        return Err(Error::Invalid("Prepared import exceeds the metadata limit"));
    }
    Ok(bytes)
}

async fn load(root: &StorageRoot, digest: &str) -> Result<Option<(Intent, ETag)>, Error> {
    let path = receipt_path(root, digest)?;
    match root
        .store
        .get_with_etag_bounded(&path, MAX_FRAME_BYTES)
        .await
    {
        Ok((body, etag)) => {
            let intent: Intent = serde_json::from_slice(&body)?;
            if intent.receipt.schema_version != 1
                || intent.receipt.digest != digest
                || !valid_digest(&intent.receipt.source)
                || intent.receipt.actor.is_nil()
                || !crate::catalog::identity::valid_reason(&intent.receipt.reason)
                || intent.receipt.entries.is_empty()
                || intent.receipt.entries.len() > 8
                || (intent.receipt.complete && !intent.targets.is_empty())
                || (!intent.receipt.complete
                    && intent.targets.len() != intent.receipt.entries.len())
            {
                return Err(Error::Invalid("Import preparation receipt is invalid"));
            }
            if frame_digest(
                &intent.receipt.query,
                &intent.receipt.source,
                Some(intent.target),
                &intent.receipt.entries,
            )? != digest
            {
                return Err(Error::Invalid(
                    "Preparation receipt digest does not match its scope",
                ));
            }
            let mut query = intent.receipt.query.clone();
            query.validate()?;
            let owner_matches = match (&query.origin, intent.target) {
                (Origin::Local, Scope::Local) => true,
                (Origin::Account { .. }, Scope::Account { account }) => !account.is_nil(),
                (
                    Origin::Organization {
                        organization: source,
                    },
                    Scope::Organization { organization },
                ) => *source == organization,
                _ => false,
            };
            if !owner_matches
                || query != intent.receipt.query
                || !(1..=9_007_199_254_740_991).contains(&intent.receipt.occurred_at_ms)
                || query.jobs.len() != intent.receipt.entries.len()
                || query
                    .jobs
                    .iter()
                    .zip(&intent.receipt.entries)
                    .any(|(job, entry)| {
                        *job != entry.job
                            || entry.destination.is_nil()
                            || !valid_digest(&entry.source_digest)
                            || entry
                                .target_digest
                                .as_ref()
                                .is_none_or(|digest| !valid_digest(digest))
                    })
            {
                return Err(Error::Invalid(
                    "Import preparation receipt binding is invalid",
                ));
            }
            for (entry, value) in intent.receipt.entries.iter().zip(&intent.targets) {
                let body = target_body(value, intent.target, entry.job, entry.destination, digest)?;
                let actual = blake3::hash(&body).to_hex().to_string();
                if entry.target_digest.as_deref() != Some(actual.as_str()) {
                    return Err(Error::Invalid("Prepared target digest is invalid"));
                }
            }
            Ok(Some((intent, etag)))
        }
        Err(StorageError::NotFound { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(crate) async fn status(root: &StorageRoot, digest: &str) -> Result<Option<Receipt>, Error> {
    Ok(load(root, digest).await?.map(|(intent, _)| intent.receipt))
}

pub(super) async fn ready(
    root: &StorageRoot,
    scope: Scope,
    job: Uuid,
    destination: Uuid,
    digest: &str,
) -> Result<bool, Error> {
    Ok(load(root, digest).await?.is_some_and(|(intent, _)| {
        intent.receipt.complete
            && intent.target == scope
            && intent
                .receipt
                .entries
                .iter()
                .any(|entry| entry.job == job && entry.destination == destination)
    }))
}

impl Frame {
    pub(crate) async fn prepare(
        self,
        root: &StorageRoot,
        actor: Uuid,
        reason: String,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<Receipt, Error> {
        if actor.is_nil() || !crate::catalog::identity::valid_reason(&reason) {
            return Err(Error::Invalid(
                "Preparation needs a registered operator and reason",
            ));
        }
        if !self.issues.is_empty() {
            return Err(Error::Invalid(
                "Resolve import preparation issues before applying the frame",
            ));
        }
        let target = self
            .target
            .ok_or(Error::Invalid("Resolve the original import account first"))?;
        let path = receipt_path(root, &self.digest)?;
        let (mut intent, etag) = match load(root, &self.digest).await? {
            Some((intent, etag)) => {
                if intent.receipt.source != self.source
                    || intent.receipt.query != self.query
                    || intent.target != target
                    || intent.receipt.actor != actor
                    || intent.receipt.reason != reason
                    || intent.receipt.entries != self.entries
                {
                    return Err(Error::Conflict);
                }
                if intent.receipt.complete {
                    return Ok(intent.receipt);
                }
                (intent, etag)
            }
            None => {
                for (job, original) in self.query.jobs.iter().zip(&self.original) {
                    let (current, _) = root
                        .store
                        .get_with_etag_bounded(
                            &legacy_path(root, &self.query.origin, *job),
                            MAX_JOB_BYTES,
                        )
                        .await?;
                    if current.as_ref() != original.as_slice() {
                        return Err(Error::Conflict);
                    }
                }
                if cancel.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                let occurred_at_ms =
                    u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?;
                if !(1..=9_007_199_254_740_991).contains(&occurred_at_ms) {
                    return Err(Error::Invalid(
                        "Preparation clock is outside the supported range",
                    ));
                }
                let intent = Intent {
                    receipt: Receipt {
                        schema_version: 1,
                        digest: self.digest,
                        source: self.source,
                        query: self.query,
                        actor,
                        reason,
                        occurred_at_ms,
                        entries: self.entries,
                        complete: false,
                    },
                    target,
                    targets: self.targets,
                };
                let bytes = serde_json::to_vec(&intent)?;
                if bytes.len() as u64 > MAX_FRAME_BYTES {
                    return Err(Error::Invalid("Preparation frame is too large"));
                }
                let etag = root
                    .store
                    .create_strict_with_etag(&path, Bytes::from(bytes))
                    .await?;
                (intent, etag)
            }
        };
        for (entry, value) in intent.receipt.entries.iter().zip(&intent.targets) {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let body = target_body(
                value,
                target,
                entry.job,
                entry.destination,
                &intent.receipt.digest,
            )?;
            let target_digest = blake3::hash(&body).to_hex().to_string();
            if entry.target_digest.as_deref() != Some(target_digest.as_str()) {
                return Err(Error::Invalid("Prepared target digest is invalid"));
            }
            let jobs = Jobs {
                root: root.clone(),
                scope: target,
                viewer: None,
            };
            let destination = jobs.path(entry.job);
            match root
                .store
                .create_strict_with_etag(&destination, Bytes::from(body.clone()))
                .await
            {
                Ok(_) => {}
                Err(StorageError::StateConflict { .. }) => {
                    let (existing, _) = root
                        .store
                        .get_with_etag_bounded(&destination, MAX_JOB_BYTES)
                        .await?;
                    if existing.as_ref() != body.as_slice() {
                        // Another preparer may have completed the frame and a
                        // legitimate worker advanced this target. Recover that
                        // receipt instead of overwriting the live job.
                        let mut complete = intent.receipt.clone();
                        complete.complete = true;
                        if status(root, &complete.digest).await? == Some(complete.clone()) {
                            return Ok(complete);
                        }
                        return Err(Error::Conflict);
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        intent.receipt.complete = true;
        intent.targets.clear();
        match root
            .store
            .update(&path, Bytes::from(serde_json::to_vec(&intent)?), etag)
            .await
        {
            Ok(_) => Ok(intent.receipt),
            Err(StorageError::StateConflict { .. }) => {
                match load(root, &intent.receipt.digest).await? {
                    Some((current, _)) if current.receipt == intent.receipt => Ok(current.receipt),
                    _ => Err(Error::Conflict),
                }
            }
            Err(error) => Err(error.into()),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
