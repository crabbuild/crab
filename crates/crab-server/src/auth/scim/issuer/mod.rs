use std::collections::{BTreeMap, BTreeSet};

use bytes::Bytes;
use crab_storage::{ETag, StorageError};
use object_store::path::Path;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Authentication, Error, Result};
mod resources;
use crate::{
    auth::accounts::ManagedProof,
    cells::organization::{
        membership::{OwnerConsent, OwnerRequest, ProjectionOrigin},
        teams::sync::{Binding, SyncAction},
    },
    server::Server,
};
pub(super) use resources::{Group, User};

mod admission;
mod capacity;
mod changes;
pub(super) mod preparation;
pub(in crate::auth::scim) mod status;
mod target;
mod worker;

const SECTION_BYTES: usize = 8 * 1024 * 1024;
const SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;
const MAX_RECORDS: usize = 4096;
const MAX_TARGETS: usize = 32;
const ATTEMPTS: usize = 8;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    format: u32,
    issuer: String,
    revision: u64,
    phase: Phase,
    users: BTreeMap<Uuid, UserState>,
    groups: BTreeMap<Uuid, GroupState>,
    scheduler: Scheduler,
    evidence: Option<PreparationEvidence>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum Phase {
    Ready,
    Preparing {
        users_after: Option<Uuid>,
        groups_after: Option<Uuid>,
    },
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PreparationEvidence {
    users: OriginalDocument,
    groups: Option<OriginalDocument>,
    review: Vec<LegacyReview>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct OriginalDocument {
    key: String,
    etag: Option<String>,
    version: Option<String>,
    length: u64,
    digest: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LegacyReview {
    group: Uuid,
    organization: Uuid,
    team: Uuid,
    generation: Uuid,
    digest: String,
    disposition: Option<preparation::Disposition>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct UserState {
    resource: User,
    actor: Option<Uuid>,
    fence: Option<ManagedProof>,
    work: Option<UserWork>,
    negative: Option<UserWork>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct UserWork {
    version: u64,
    active: bool,
    groups: BTreeMap<Uuid, u64>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct GroupState {
    resource: Group,
    revision: u64,
    applied: u64,
    links: Vec<LinkState>,
    work: Option<ProjectionWork>,
    demand: Option<Demand>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
struct Target {
    organization: Uuid,
    team: Uuid,
    generation: Uuid,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LinkState {
    organization: Uuid,
    team: Uuid,
    current: Option<Binding>,
    intent: Option<OwnerIntent>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct OwnerIntent {
    request: OwnerRequest,
    consent: OwnerConsent,
    binding: Binding,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Demand {
    from: u64,
    through: u64,
    targets: Vec<Target>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ProjectionWork {
    from: u64,
    through: u64,
    group_version: u64,
    name: String,
    people: Vec<CapturedUser>,
    targets: Vec<TargetWork>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CapturedUser {
    id: Uuid,
    version: u64,
    subject: String,
    active: bool,
    actor: Option<Uuid>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TargetWork {
    target: Target,
    binding: Binding,
    action: SyncAction,
    origin: ProjectionOrigin,
    after: Option<Uuid>,
    outcome: Option<TargetOutcome>,
    error: Option<Diagnostic>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum TargetOutcome {
    Applied,
    NoEffect { catalog_revision: u64 },
    Retired,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TeamProvisioningFailureCode"))]
pub(crate) enum Failure {
    AuthorityUnavailable,
    SourceChanged,
    PreparationRequired,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TeamProvisioningFailure"))]
pub(crate) struct Diagnostic {
    pub code: Failure,
    pub at: u64,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Scheduler {
    group_lane: bool,
    user_after: Option<Uuid>,
    group_after: Option<Uuid>,
    target_after: Option<Target>,
}

pub(super) struct Issuer<'a> {
    server: &'a std::sync::Arc<Server>,
    pub(super) auth: &'a Authentication,
}

impl<'a> Issuer<'a> {
    pub(super) fn new(server: &'a std::sync::Arc<Server>) -> Result<Self> {
        Ok(Self {
            server,
            auth: server.auth.as_ref().ok_or_else(Error::not_found)?,
        })
    }

    fn path(&self, name: &str) -> Path {
        let issuer = blake3::hash(self.auth.issuer().as_bytes());
        Path::from(format!("{}/scim/{issuer}/{name}", self.auth.state.prefix))
    }

    async fn load(&self) -> Result<(Snapshot, Option<ETag>)> {
        match self
            .auth
            .state
            .store
            .get_with_etag_bounded(&self.path("directory"), SNAPSHOT_BYTES as u64)
            .await
        {
            Ok((bytes, etag)) => {
                let snapshot: Snapshot =
                    serde_json::from_slice(&bytes).map_err(Error::unavailable)?;
                snapshot.validate(self.auth.issuer())?;
                Ok((snapshot, Some(etag)))
            }
            Err(StorageError::NotFound { .. }) => {
                // A missing primary cannot adopt the old separate Group authority.
                // Explicit preparation alone consumes those original bytes.
                match self.auth.state.store.head(&self.path("groups")).await {
                    Err(StorageError::NotFound { .. }) => {}
                    Ok(_) => return Err(Error::busy()),
                    Err(error) => return Err(Error::unavailable(error)),
                }
                Ok((
                    Snapshot {
                        format: 1,
                        issuer: self.auth.issuer().into(),
                        revision: 0,
                        phase: Phase::Ready,
                        users: BTreeMap::new(),
                        groups: BTreeMap::new(),
                        scheduler: Scheduler::default(),
                        evidence: None,
                    },
                    None,
                ))
            }
            Err(error) => Err(Error::unavailable(error)),
        }
    }

    async fn save(&self, snapshot: &mut Snapshot, etag: Option<ETag>) -> Result<bool> {
        snapshot.revision = snapshot
            .revision
            .checked_add(1)
            .ok_or_else(Error::capacity)?;
        snapshot.validate(self.auth.issuer())?;
        snapshot.reserve()?;
        let bytes = Bytes::from(serde_json::to_vec(snapshot).map_err(Error::unavailable)?);
        let write = match etag {
            Some(etag) => self
                .auth
                .state
                .store
                .update(&self.path("directory"), bytes, etag)
                .await
                .map(drop),
            None => {
                self.auth
                    .state
                    .store
                    .create_strict(&self.path("directory"), bytes)
                    .await
            }
        };
        match write {
            Ok(()) => Ok(true),
            Err(StorageError::StateConflict { .. }) => Ok(false),
            Err(error) => Err(Error::unavailable(error)),
        }
    }
}

impl ProjectionWork {
    fn input(
        &self,
        target: &TargetWork,
    ) -> Result<crate::cells::organization::teams::sync::SyncInput> {
        Ok(crate::cells::organization::teams::sync::SyncInput {
            team: target.target.team,
            binding: target.binding.clone(),
            members: if matches!(
                target.action,
                SyncAction::Unlink { .. } | SyncAction::Retire
            ) {
                Vec::new()
            } else {
                self.people
                    .iter()
                    .filter(|person| person.active)
                    .map(|person| person.actor.ok_or_else(Error::busy))
                    .collect::<Result<Vec<_>>>()?
            },
            action: target.action,
            origin: target.origin.clone(),
            after: target.after,
        })
    }
}

#[cfg(test)]
mod tests;
