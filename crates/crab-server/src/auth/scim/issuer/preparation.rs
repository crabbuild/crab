use super::*;
use crate::{
    app,
    cells::{
        Address,
        directory::{IdentityKey, LookupAccounts},
        organization::membership,
    },
};

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Disposition {
    SealWithoutExecution,
}

#[derive(Deserialize)]
#[serde(tag = "step", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Prepare {
    Begin,
    Continue,
    Seal {
        group: Uuid,
        organization: Uuid,
        team: Uuid,
        generation: Uuid,
        digest: String,
    },
}

#[derive(Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Status {
    pub ready: bool,
    pub prepared_users: usize,
    pub prepared_groups: usize,
    pub review: Vec<Review>,
}

#[derive(Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Review {
    group: Uuid,
    organization: Uuid,
    team: Uuid,
    generation: Uuid,
    digest: String,
    sealed: bool,
}

// Exact previous single-Snapshot format. Serving never decodes this shape.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapshotV1 {
    format: u32,
    issuer: String,
    revision: u64,
    phase: Phase,
    users: BTreeMap<Uuid, UserStateV1>,
    groups: BTreeMap<Uuid, GroupState>,
    scheduler: Scheduler,
    evidence: Option<PreparationEvidence>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UserStateV1 {
    resource: User,
    actor: Option<Uuid>,
    fence: Option<ManagedProof>,
    work: Option<UserWork>,
    negative: Option<UserWork>,
}

impl SnapshotV1 {
    fn convert(self, issuer: &str) -> Result<Snapshot> {
        if self.format != 1 {
            return Err(Error::busy());
        }
        let snapshot = Snapshot {
            format: 2,
            issuer: self.issuer,
            revision: self.revision,
            phase: self.phase,
            users: self
                .users
                .into_iter()
                .map(|(id, row)| {
                    (
                        id,
                        UserState {
                            resource: row.resource,
                            actor: row.actor,
                            fence: row.fence,
                            work: row.work,
                            negative: row.negative,
                            deletion: None,
                        },
                    )
                })
                .collect(),
            groups: self.groups,
            scheduler: self.scheduler,
            evidence: self.evidence,
        };
        snapshot.validate(issuer)?;
        snapshot.reserve()?;
        Ok(snapshot)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyUsers {
    users: BTreeMap<Uuid, User>,
    pending: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyGroups {
    groups: BTreeMap<Uuid, LegacyGroup>,
    pending: Option<LegacyPending>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyGroup {
    id: Uuid,
    external_id: Option<String>,
    name: String,
    members: BTreeSet<Uuid>,
    revision: u64,
    created: String,
    updated: String,
    deleted: bool,
    links: Vec<LegacyLink>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LegacyLink {
    target: LegacyTarget,
    generation: Uuid,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LegacyTarget {
    organization: Uuid,
    team: Uuid,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LegacyPending {
    group: Uuid,
    edit: Option<(LegacyLink, SyncAction)>,
}

impl Snapshot {
    fn status(&self) -> Status {
        Status {
            ready: matches!(self.phase, Phase::Ready),
            prepared_users: self.users.len(),
            prepared_groups: self.groups.len(),
            review: self
                .evidence
                .as_ref()
                .into_iter()
                .flat_map(|evidence| &evidence.review)
                .map(|row| Review {
                    group: row.group,
                    organization: row.organization,
                    team: row.team,
                    generation: row.generation,
                    digest: row.digest.clone(),
                    sealed: row.disposition.is_some(),
                })
                .collect(),
        }
    }
}

impl Issuer<'_> {
    pub(in crate::auth::scim) async fn preparation_status(&self) -> Result<Status> {
        let bytes = match self
            .auth
            .state
            .store
            .get_with_etag_bounded(&self.auth.scim_path("directory"), SNAPSHOT_BYTES as u64)
            .await
        {
            Ok((bytes, _)) => bytes,
            // Only the canonical reader may recognize a fresh issuer; it also
            // refuses an orphaned legacy Group authority without writing state.
            Err(StorageError::NotFound { .. }) => {
                return Ok(self.auth.scim_snapshot().await?.0.status());
            }
            Err(error) => return Err(Error::unavailable(error)),
        };
        let value: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(Error::unavailable)?;
        if value.get("format").and_then(serde_json::Value::as_u64) == Some(1) {
            let old: SnapshotV1 = serde_json::from_slice(&bytes).map_err(Error::unavailable)?;
            let mut status = old.convert(self.auth.issuer())?.status();
            status.ready = false;
            return Ok(status);
        }
        let state: Snapshot = serde_json::from_slice(&bytes).map_err(Error::unavailable)?;
        state.validate(self.auth.issuer())?;
        Ok(state.status())
    }

    async fn backup(&self, kind: &str, bytes: Bytes, etag: ETag) -> Result<OriginalDocument> {
        let digest = blake3::hash(&bytes).to_hex().to_string();
        let path = self.auth.scim_path(&format!("preparation/{digest}/{kind}"));
        match self
            .auth
            .state
            .store
            .create_strict(&path, bytes.clone())
            .await
        {
            Ok(()) => {}
            Err(StorageError::StateConflict { .. }) => {
                let (saved, _) = self
                    .auth
                    .state
                    .store
                    .get_with_etag_bounded(&path, SECTION_BYTES as u64)
                    .await
                    .map_err(Error::unavailable)?;
                if saved != bytes {
                    return Err(Error::busy());
                }
            }
            Err(error) => return Err(Error::unavailable(error)),
        }
        Ok(OriginalDocument {
            key: path.to_string(),
            etag: etag.e_tag,
            version: etag.version,
            length: bytes.len() as u64,
            digest,
        })
    }

    async fn original<T: serde::de::DeserializeOwned>(
        &self,
        kind: &str,
        reference: &OriginalDocument,
    ) -> Result<T> {
        if reference.length > SECTION_BYTES as u64
            || reference.key
                != self
                    .auth
                    .scim_path(&format!("preparation/{}/{kind}", reference.digest))
                    .to_string()
            || blake3::Hash::from_hex(&reference.digest).is_err()
            || reference.etag.is_none() && reference.version.is_none()
        {
            return Err(Error::busy());
        }
        let (bytes, _) = self
            .auth
            .state
            .store
            .get_with_etag_bounded(&Path::from(reference.key.clone()), SECTION_BYTES as u64)
            .await
            .map_err(Error::unavailable)?;
        if bytes.len() as u64 != reference.length
            || blake3::hash(&bytes).to_hex().as_str() != reference.digest
        {
            return Err(Error::busy());
        }
        serde_json::from_slice(&bytes).map_err(Error::unavailable)
    }

    async fn begin(&self) -> Result<Status> {
        let (bytes, etag) = self
            .auth
            .state
            .store
            .get_with_etag_bounded(&self.auth.scim_path("directory"), SNAPSHOT_BYTES as u64)
            .await
            .map_err(Error::unavailable)?;
        let value: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(Error::unavailable)?;
        match value.get("format").and_then(serde_json::Value::as_u64) {
            Some(2) => {
                let snapshot: Snapshot =
                    serde_json::from_slice(&bytes).map_err(Error::unavailable)?;
                snapshot.validate(self.auth.issuer())?;
                snapshot.reserve()?;
                return Ok(snapshot.status());
            }
            Some(1) => {
                let old: SnapshotV1 = serde_json::from_slice(&bytes).map_err(Error::unavailable)?;
                let snapshot = old.convert(self.auth.issuer())?;
                // Only this drained preparation CAS changes the format. Preserve
                // every captured consent/work/evidence field and all revisions.
                if !self.auth.write_scim_snapshot(&snapshot, Some(etag)).await? {
                    return Err(Error::busy());
                }
                return Ok(snapshot.status());
            }
            Some(_) => return Err(Error::busy()),
            None => (),
        }
        if bytes.len() > SECTION_BYTES {
            return Err(Error::capacity());
        }
        let users: LegacyUsers = serde_json::from_slice(&bytes).map_err(Error::unavailable)?;
        if users.users.len() > MAX_RECORDS
            || users
                .pending
                .is_some_and(|id| !users.users.contains_key(&id))
        {
            return Err(Error::busy());
        }
        let groups = match self
            .auth
            .state
            .store
            .get_with_etag_bounded(&self.auth.scim_path("groups"), SECTION_BYTES as u64)
            .await
        {
            Ok((bytes, etag)) => {
                let groups: LegacyGroups =
                    serde_json::from_slice(&bytes).map_err(Error::unavailable)?;
                if groups.groups.len() > MAX_RECORDS
                    || groups
                        .pending
                        .as_ref()
                        .is_some_and(|pending| !groups.groups.contains_key(&pending.group))
                {
                    return Err(Error::busy());
                }
                Some(self.backup("groups", bytes, etag).await?)
            }
            Err(StorageError::NotFound { .. }) => None,
            Err(error) => return Err(Error::unavailable(error)),
        };
        let original = self.backup("users", bytes, etag.clone()).await?;
        let mut snapshot = Snapshot {
            format: 2,
            issuer: self.auth.issuer().into(),
            revision: 0,
            phase: Phase::Preparing {
                users_after: None,
                groups_after: None,
            },
            users: BTreeMap::new(),
            groups: BTreeMap::new(),
            scheduler: Scheduler::default(),
            evidence: Some(PreparationEvidence {
                users: original,
                groups,
                review: Vec::new(),
            }),
        };
        if !self
            .auth
            .save_scim_snapshot(&mut snapshot, Some(etag))
            .await?
        {
            return Err(Error::busy());
        }
        Ok(snapshot.status())
    }

    pub(in crate::auth::scim) async fn prepare(&self, step: Prepare) -> Result<Status> {
        if matches!(step, Prepare::Begin) {
            return self.begin().await;
        }
        let (mut state, etag) = self.auth.scim_snapshot().await?;
        if matches!(state.phase, Phase::Ready) {
            return Ok(state.status());
        }
        let evidence = state.evidence.clone().ok_or_else(Error::busy)?;
        let users: LegacyUsers = self.original("users", &evidence.users).await?;
        let groups: LegacyGroups = match &evidence.groups {
            Some(reference) => self.original("groups", reference).await?,
            None => LegacyGroups {
                groups: BTreeMap::new(),
                pending: None,
            },
        };
        if let Prepare::Seal {
            group,
            organization,
            team,
            generation,
            digest,
        } = step
        {
            let row = state
                .evidence
                .as_mut()
                .ok_or_else(Error::busy)?
                .review
                .iter_mut()
                .find(|row| {
                    row.group == group
                        && row.organization == organization
                        && row.team == team
                        && row.generation == generation
                        && row.digest == digest
                })
                .ok_or_else(Error::not_found)?;
            row.disposition = Some(Disposition::SealWithoutExecution);
        } else {
            let cells = self.server.cells().ok_or_else(Error::busy)?;
            let pending_users: Vec<_> = users
                .users
                .iter()
                .filter(|(id, _)| !state.users.contains_key(id))
                .take(8)
                .collect();
            let processed = pending_users.len();
            for (id, resource) in pending_users {
                let proof = self
                    .auth
                    .managed_proof(&resource.external_id)
                    .await
                    .map_err(Error::unavailable)?;
                let expected = matches!(proof, Some(ManagedProof::Exact { id: saved, version, active, .. }) if saved == *id && version == resource.version && active == (resource.profile.active && !resource.deleted));
                if !expected && users.pending != Some(*id) {
                    return Err(Error::busy());
                }
                let identity = IdentityKey {
                    issuer: state.issuer.clone(),
                    subject: resource.external_id.clone(),
                };
                let accounts = app::query_output(
                    cells
                        .query::<LookupAccounts>(Address::Directory, None, vec![identity])
                        .await,
                )
                .map_err(Error::unavailable)?;
                let [actor] = accounts.as_slice() else {
                    return Err(Error::busy());
                };
                if actor.is_none() && users.pending != Some(*id) {
                    return Err(Error::busy());
                }
                state.users.insert(
                    *id,
                    UserState {
                        resource: resource.clone(),
                        actor: *actor,
                        fence: proof,
                        work: (users.pending == Some(*id)).then_some(UserWork {
                            version: resource.version,
                            active: resource.profile.active && !resource.deleted,
                            groups: BTreeMap::new(),
                        }),
                        negative: None,
                        deletion: None,
                    },
                );
                if let Phase::Preparing { users_after, .. } = &mut state.phase {
                    *users_after = Some(*id);
                }
            }
            if state.users.len() == users.users.len() {
                let pending_groups: Vec<_> = groups
                    .groups
                    .iter()
                    .filter(|(id, _)| !state.groups.contains_key(id))
                    .take(8 - processed)
                    .collect();
                for (id, original) in pending_groups {
                    let resource = Group {
                        id: original.id,
                        external_id: original.external_id.clone(),
                        name: original.name.clone(),
                        members: original.members.clone(),
                        revision: original.revision,
                        created: original.created.clone(),
                        updated: original.updated.clone(),
                        deleted: original.deleted,
                    };
                    let mut row = GroupState {
                        resource,
                        revision: original.revision,
                        applied: original.revision,
                        links: Vec::new(),
                        work: None,
                        demand: None,
                    };
                    for link in &original.links {
                        let (binding, retired) = self.inspect_legacy(*id, link).await?;
                        if binding.is_none() && !retired {
                            return Err(Error::busy());
                        }
                        if let Some(binding) = binding {
                            row.links.push(LinkState {
                                organization: link.target.organization,
                                team: link.target.team,
                                current: Some(binding),
                                intent: None,
                            });
                        }
                    }
                    if let Some(pending) = groups
                        .pending
                        .as_ref()
                        .filter(|pending| pending.group == *id)
                    {
                        if let Some((link, action)) = &pending.edit {
                            let (binding, retired) = self.inspect_legacy(*id, link).await?;
                            let completed = match (action, &binding) {
                                (SyncAction::Link { .. }, Some(binding))
                                    if binding.revision == original.revision =>
                                {
                                    if !row.links.iter().any(|existing| {
                                        existing.organization == link.target.organization
                                            && existing.team == link.target.team
                                    }) {
                                        row.links.push(LinkState {
                                            organization: link.target.organization,
                                            team: link.target.team,
                                            current: Some(binding.clone()),
                                            intent: None,
                                        });
                                    }
                                    true
                                }
                                (SyncAction::Unlink { .. }, None) if retired => {
                                    row.links.retain(|existing| {
                                        existing.organization != link.target.organization
                                            || existing.team != link.target.team
                                            || existing.current.as_ref().is_none_or(|binding| {
                                                binding.generation != link.generation
                                            })
                                    });
                                    true
                                }
                                _ => false,
                            };
                            if !completed {
                                let digest = blake3::hash(
                                    &serde_json::to_vec(pending).map_err(Error::unavailable)?,
                                )
                                .to_hex()
                                .to_string();
                                state
                                    .evidence
                                    .as_mut()
                                    .ok_or_else(Error::busy)?
                                    .review
                                    .push(LegacyReview {
                                        group: *id,
                                        organization: link.target.organization,
                                        team: link.target.team,
                                        generation: link.generation,
                                        digest,
                                        disposition: None,
                                    });
                            }
                        } else {
                            row.request()?;
                        }
                    }
                    row.links.sort_by_key(|link| (link.organization, link.team));
                    state.groups.insert(*id, row);
                    if let Phase::Preparing { groups_after, .. } = &mut state.phase {
                        *groups_after = Some(*id);
                    }
                }
            }
        }
        if state.users.len() == users.users.len()
            && state.groups.len() == groups.groups.len()
            && state
                .evidence
                .as_ref()
                .is_some_and(|evidence| evidence.review.iter().all(|row| row.disposition.is_some()))
        {
            let unchanged = match &evidence.groups {
                Some(original) => self
                    .auth
                    .state
                    .store
                    .head(&self.auth.scim_path("groups"))
                    .await
                    .map_err(Error::unavailable)
                    .map(|meta| meta.e_tag == original.etag && meta.version == original.version)?,
                None => matches!(
                    self.auth
                        .state
                        .store
                        .head(&self.auth.scim_path("groups"))
                        .await,
                    Err(StorageError::NotFound { .. })
                ),
            };
            if !unchanged {
                return Err(Error::busy());
            }
            if let Some(id) = users.pending {
                let identity = IdentityKey {
                    issuer: state.issuer.clone(),
                    subject: state.users[&id].resource.external_id.clone(),
                };
                let affected = state.affected_groups(id, &identity);
                let required = state.require_groups(affected)?;
                state
                    .users
                    .get_mut(&id)
                    .and_then(|row| row.work.as_mut())
                    .ok_or_else(Error::busy)?
                    .groups = required;
            }
            state.phase = Phase::Ready;
        }
        if !self.auth.save_scim_snapshot(&mut state, etag).await? {
            return Err(Error::busy());
        }
        Ok(state.status())
    }

    async fn inspect_legacy(
        &self,
        group: Uuid,
        link: &LegacyLink,
    ) -> Result<(Option<Binding>, bool)> {
        let cells = self.server.cells().ok_or_else(Error::busy)?;
        let inspected = app::query_output(
            cells
                .query::<membership::InspectProjection>(
                    Address::Organization(link.target.organization),
                    None,
                    membership::ProjectionKey {
                        team: link.target.team,
                        generation: link.generation,
                    },
                )
                .await,
        )
        .map_err(Error::unavailable)?;
        if inspected.pending_revision.is_some() {
            return Err(Error::busy());
        }
        if inspected.known && !inspected.active {
            return Ok((None, true));
        }
        let Some(binding) = inspected.current else {
            return Ok((None, false));
        };
        if binding.generation != link.generation {
            return Ok((None, false));
        }
        if binding.group != group
            || binding.enrollment != membership::Enrollment::ExistingMembers
            || inspected.applied_revision != Some(binding.revision)
        {
            return Err(Error::busy());
        }
        Ok((Some(binding), false))
    }
}
