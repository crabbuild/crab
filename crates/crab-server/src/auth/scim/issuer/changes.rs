use super::*;
use crate::cells::directory::IdentityKey;

impl Snapshot {
    pub(super) fn ready(&self) -> Result<()> {
        match self.phase {
            Phase::Ready => Ok(()),
            Phase::Preparing { .. } => Err(Error::busy()),
        }
    }

    pub(super) fn affected_groups(&self, id: Uuid, identity: &IdentityKey) -> Vec<Uuid> {
        self.groups
            .iter()
            .filter(|(_, group)| {
                group.resource.members.contains(&id) && !group.targets().is_empty()
                    || group
                        .work
                        .as_ref()
                        .is_some_and(|work| work.people.iter().any(|person| person.id == id))
                    || group.links.iter().any(|link| {
                        link.intent
                            .as_ref()
                            .is_some_and(|intent| intent.consent.identity == *identity)
                    })
            })
            .map(|(id, _)| *id)
            .collect()
    }

    pub(super) fn require_groups(&mut self, groups: Vec<Uuid>) -> Result<BTreeMap<Uuid, u64>> {
        let mut required = BTreeMap::new();
        for id in groups {
            let group = self.groups.get_mut(&id).ok_or_else(Error::busy)?;
            group.request()?;
            required.insert(id, group.revision);
        }
        Ok(required)
    }
}

impl GroupState {
    pub(super) fn targets(&self) -> Vec<Target> {
        let mut targets = BTreeSet::new();
        for link in &self.links {
            if let Some(binding) = &link.current {
                targets.insert(Target {
                    organization: link.organization,
                    team: link.team,
                    generation: binding.generation,
                });
            }
            if let Some(intent) = &link.intent {
                let generation = match intent.request.change {
                    crate::cells::organization::membership::OwnerChange::Link { .. } => {
                        intent.request.request_id
                    }
                    crate::cells::organization::membership::OwnerChange::Unlink { generation } => {
                        generation
                    }
                };
                targets.insert(Target {
                    organization: link.organization,
                    team: link.team,
                    generation,
                });
            }
        }
        if let Some(work) = &self.work {
            targets.extend(work.targets.iter().map(|target| target.target));
        }
        if let Some(demand) = &self.demand {
            targets.extend(demand.targets.iter().copied());
        }
        targets.into_iter().collect()
    }

    pub(super) fn request(&mut self) -> Result<()> {
        self.revision = self
            .revision
            .checked_add(1)
            .filter(|revision| *revision <= crate::cells::organization::MAX_VERSION)
            .ok_or_else(Error::capacity)?;
        let targets = self.targets();
        match &mut self.demand {
            Some(demand) => {
                demand.through = self.revision;
                let mut all: BTreeSet<_> = demand.targets.iter().copied().collect();
                all.extend(targets);
                demand.targets = all.into_iter().collect();
            }
            None => {
                self.demand = Some(Demand {
                    from: self.revision,
                    through: self.revision,
                    targets,
                })
            }
        }
        Ok(())
    }
}

impl Issuer<'_> {
    pub(in crate::auth::scim) async fn users(&self) -> Result<BTreeMap<Uuid, User>> {
        let (snapshot, _) = self.load().await?;
        snapshot.ready()?;
        Ok(snapshot
            .users
            .into_iter()
            .map(|(id, row)| (id, row.resource))
            .collect())
    }

    pub(in crate::auth::scim) async fn groups(&self) -> Result<BTreeMap<Uuid, Group>> {
        let (snapshot, _) = self.load().await?;
        snapshot.ready()?;
        Ok(snapshot
            .groups
            .into_iter()
            .map(|(id, row)| (id, row.resource))
            .collect())
    }

    pub(in crate::auth::scim) async fn change_user(
        &self,
        change: impl Fn(&mut BTreeMap<Uuid, User>) -> Result<Uuid>,
    ) -> Result<User> {
        for _ in 0..ATTEMPTS {
            let (mut snapshot, etag) = self.load().await?;
            snapshot.ready()?;
            let mut resources = snapshot
                .users
                .iter()
                .map(|(id, row)| (*id, row.resource.clone()))
                .collect();
            let id = change(&mut resources)?;
            let user = resources.remove(&id).ok_or_else(Error::busy)?;
            let active = user.profile.active && !user.deleted;
            let identity = IdentityKey {
                issuer: snapshot.issuer.clone(),
                subject: user.external_id.clone(),
            };
            if active && snapshot.groups.values().any(|group| group.work.as_ref().is_some_and(|work|
                work.people.iter().any(|person| person.id == id) || work.targets.iter().any(|target|
                    matches!(&target.origin, ProjectionOrigin::Owner { consent, .. } if consent.identity == identity)))) {
                return Err(Error::busy());
            }
            let previous = snapshot.users.get(&id);
            let affects_authority = previous
                .is_none_or(|row| (row.resource.profile.active && !row.resource.deleted) != active);
            if previous.is_some_and(|row| row.work.is_some() && (active || row.negative.is_some()))
            {
                return Err(Error::busy());
            }
            let affected = if affects_authority {
                snapshot.affected_groups(id, &identity)
            } else {
                Vec::new()
            };
            let groups = snapshot.require_groups(affected)?;
            let work = UserWork {
                version: user.version,
                active,
                groups,
            };
            match snapshot.users.get_mut(&id) {
                Some(row) => {
                    if row.resource.external_id != user.external_id
                        || user.version <= row.resource.version
                    {
                        return Err(Error::busy());
                    }
                    row.resource = user.clone();
                    if row.work.is_some() {
                        row.negative = Some(work);
                    } else {
                        row.work = Some(work);
                    }
                }
                None => {
                    snapshot.users.insert(
                        id,
                        UserState {
                            resource: user.clone(),
                            actor: None,
                            fence: None,
                            work: Some(work),
                            negative: None,
                        },
                    );
                }
            }
            if self.save(&mut snapshot, etag).await? {
                // Fence the reserved negative successor first. Registration and
                // slow targets cannot delay revoking a known subject's credentials.
                for _ in 0..3 {
                    self.advance_user(id).await?;
                }
                self.sweep().await?;
                self.advance_user(id).await?;
                let (snapshot, _) = self.load().await?;
                if snapshot
                    .users
                    .get(&id)
                    .is_some_and(|row| row.work.is_none() && row.negative.is_none())
                {
                    return Ok(user);
                }
                return Err(Error::busy());
            }
        }
        Err(Error::busy())
    }

    pub(in crate::auth::scim) async fn change_group(
        &self,
        change: impl Fn(&mut BTreeMap<Uuid, Group>) -> Result<Uuid>,
    ) -> Result<Group> {
        for _ in 0..ATTEMPTS {
            let (mut snapshot, etag) = self.load().await?;
            snapshot.ready()?;
            let mut resources = snapshot
                .groups
                .iter()
                .map(|(id, row)| (*id, row.resource.clone()))
                .collect();
            let id = change(&mut resources)?;
            let resource = resources.remove(&id).ok_or_else(Error::busy)?;
            if resource.members.len() > 1000
                || resource
                    .members
                    .iter()
                    .any(|id| !snapshot.users.contains_key(id))
            {
                return Err(Error::invalid(
                    "invalidValue",
                    "Group members must identify provisioned SCIM users",
                ));
            }
            match snapshot.groups.get_mut(&id) {
                Some(group) => {
                    if (group.work.is_some() || group.demand.is_some()) && !resource.deleted {
                        return Err(Error::busy());
                    }
                    group.resource = resource.clone();
                    group.request()?;
                }
                None => {
                    let mut group = GroupState {
                        resource: resource.clone(),
                        revision: 0,
                        applied: 0,
                        links: Vec::new(),
                        work: None,
                        demand: None,
                    };
                    group.request()?;
                    snapshot.groups.insert(id, group);
                }
            }
            if self.save(&mut snapshot, etag).await? {
                self.capture_group(id).await?;
                self.sweep().await?;
                let (snapshot, _) = self.load().await?;
                if snapshot
                    .groups
                    .get(&id)
                    .is_some_and(|row| row.work.is_none() && row.demand.is_none())
                {
                    return Ok(resource);
                }
                return Err(Error::busy());
            }
        }
        Err(Error::busy())
    }
}

impl Issuer<'_> {
    pub(in crate::auth::scim) async fn configure(
        &self,
        organization: Uuid,
        request: OwnerRequest,
        consent: OwnerConsent,
    ) -> Result<()> {
        self.capture_configuration(organization, request, consent)
            .await?;
        self.sweep().await
    }

    pub(super) async fn capture_configuration(
        &self,
        organization: Uuid,
        request: OwnerRequest,
        consent: OwnerConsent,
    ) -> Result<()> {
        use crate::cells::organization::membership::OwnerChange;
        for _ in 0..ATTEMPTS {
            let (mut state, etag) = self.load().await?;
            state.ready()?;
            let pending = state
                .groups
                .values()
                .flat_map(|group| &group.links)
                .filter(|link| link.organization == organization)
                .find_map(|link| {
                    link.intent
                        .as_ref()
                        .filter(|intent| intent.request.request_id == request.request_id)
                });
            if let Some(original) = pending {
                if original.request != request {
                    return Err(Error::conflict("The request UUID is already in use"));
                }
                return Ok(());
            }
            let existing = state.groups.iter().find_map(|(id, group)| {
                group
                    .links
                    .iter()
                    .find(|link| link.organization == organization && link.team == request.team)
                    .map(|link| (*id, link.clone()))
            });
            let (group_id, generation) = match request.change {
                OwnerChange::Link { group, enrollment } => {
                    if let Some((old_group, link)) = &existing
                        && (*old_group != group || link.intent.is_some()
                            || link.current.as_ref().is_none_or(|binding| binding.enrollment != crate::cells::organization::membership::Enrollment::ExistingMembers || enrollment != crate::cells::organization::membership::Enrollment::EnrollMembers))
                    {
                        return Err(Error::conflict("Unlink the current identity provider group first"));
                    }
                    (group, request.request_id)
                }
                OwnerChange::Unlink { generation } => {
                    let (group, link) = existing.as_ref().ok_or_else(Error::not_found)?;
                    if link
                        .current
                        .as_ref()
                        .is_none_or(|binding| binding.generation != generation)
                        || link.intent.is_some()
                    {
                        return Err(Error::busy());
                    }
                    (*group, generation)
                }
            };
            let group = state
                .groups
                .get_mut(&group_id)
                .filter(|group| {
                    !group.resource.deleted || matches!(request.change, OwnerChange::Unlink { .. })
                })
                .ok_or_else(Error::not_found)?;
            if group.work.is_some() || group.demand.is_some() {
                return Err(Error::busy());
            }
            let enrollment = match request.change {
                OwnerChange::Link { enrollment, .. } => enrollment,
                OwnerChange::Unlink { .. } => {
                    existing
                        .as_ref()
                        .and_then(|(_, link)| link.current.as_ref())
                        .ok_or_else(Error::busy)?
                        .enrollment
                }
            };
            let original_binding = Binding {
                group: group_id,
                generation,
                revision: group
                    .revision
                    .checked_add(1)
                    .filter(|revision| *revision <= crate::cells::organization::MAX_VERSION)
                    .ok_or_else(Error::capacity)?,
                name: group.resource.name.clone(),
                enrollment,
            };
            let selected = group
                .links
                .iter_mut()
                .find(|link| link.organization == organization && link.team == request.team);
            let intent = OwnerIntent {
                request: request.clone(),
                consent: consent.clone(),
                binding: original_binding.clone(),
            };
            match selected {
                Some(link) => link.intent = Some(intent),
                None => {
                    if group.links.len() == MAX_TARGETS {
                        return Err(Error::capacity());
                    }
                    group.links.push(LinkState {
                        organization,
                        team: request.team,
                        current: None,
                        intent: Some(intent),
                    });
                    group
                        .links
                        .sort_by_key(|link| (link.organization, link.team));
                }
            }
            group.request()?;
            let revision = group.revision;
            let action = match request.change {
                OwnerChange::Link { .. } => SyncAction::Link {
                    actor: request.actor,
                    version: request.version,
                },
                OwnerChange::Unlink { .. } => SyncAction::Unlink {
                    actor: request.actor,
                    version: request.version,
                },
            };
            // The source CAS pins original consent and roster together. It does
            // not admit authority; first organization admission rechecks both.
            let people = group
                .resource
                .members
                .iter()
                .map(|id| {
                    let user = &state.users[id];
                    CapturedUser {
                        id: *id,
                        version: user.resource.version,
                        subject: user.resource.external_id.clone(),
                        active: user.resource.profile.active && !user.resource.deleted,
                        actor: user.actor,
                    }
                })
                .collect();
            group.work = Some(ProjectionWork {
                from: revision,
                through: revision,
                group_version: group.resource.revision,
                name: group.resource.name.clone(),
                people,
                targets: vec![TargetWork {
                    target: Target {
                        organization,
                        team: request.team,
                        generation,
                    },
                    binding: original_binding,
                    action,
                    origin: ProjectionOrigin::Owner {
                        issuer: state.issuer.clone(),
                        consent: Box::new(consent.clone()),
                    },
                    after: None,
                    outcome: None,
                    error: None,
                }],
            });
            group.demand = None;
            if self.save(&mut state, etag).await? {
                return Ok(());
            }
        }
        Err(Error::busy())
    }
}

impl Issuer<'_> {
    pub(in crate::auth::scim) async fn original_consent(
        &self,
        organization: Uuid,
        request: &OwnerRequest,
    ) -> Result<Option<OwnerConsent>> {
        let (state, _) = self.load().await?;
        state.ready()?;
        for link in state.groups.values().flat_map(|group| &group.links) {
            if link.organization == organization
                && let Some(intent) = &link.intent
                && intent.request.request_id == request.request_id
            {
                if intent.request != *request {
                    return Err(Error::conflict("The request UUID is already in use"));
                }
                return Ok(Some(intent.consent.clone()));
            }
        }
        Ok(None)
    }
}

impl Issuer<'_> {
    pub(in crate::auth::scim) async fn pending_team(
        &self,
        organization: Uuid,
        team: Uuid,
    ) -> Result<bool> {
        let (state, _) = self.load().await?;
        state.ready()?;
        Ok(state.groups.values().any(|group| {
            group.links.iter().any(|link| {
                link.organization == organization && link.team == team && link.intent.is_some()
            }) || group.work.as_ref().is_some_and(|work| {
                work.targets.iter().any(|row| {
                    row.target.organization == organization
                        && row.target.team == team
                        && row.outcome.is_none()
                })
            }) || group.demand.as_ref().is_some_and(|demand| {
                demand
                    .targets
                    .iter()
                    .any(|target| target.organization == organization && target.team == team)
            })
        }))
    }
}
