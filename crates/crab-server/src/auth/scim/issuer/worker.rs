use super::admission::owner_request;
use super::*;
use crate::{
    app,
    auth::accounts::Managed,
    cells::{
        Address,
        directory::{IdentityKey, RegisterAccounts},
        organization::membership,
    },
};
use std::sync::Arc;

enum Step {
    Native(membership::Progress),
    Terminal(TargetOutcome),
}

impl Issuer<'_> {
    pub(super) async fn advance_user(&self, id: Uuid) -> Result<()> {
        let (snapshot, _) = self.load().await?;
        snapshot.ready()?;
        let row = snapshot.users.get(&id).ok_or_else(Error::busy)?;
        let Some(work) = row.negative.as_ref().or(row.work.as_ref()) else {
            return Ok(());
        };
        let version = work.version;
        let proof = self
            .auth
            .apply_managed(
                &row.resource.external_id,
                Managed {
                    id,
                    version,
                    active: work.active,
                },
            )
            .await
            .map_err(Error::unavailable)?;
        let mut saved = false;
        for _ in 0..ATTEMPTS {
            let (mut state, etag) = self.load().await?;
            let row = state.users.get_mut(&id).ok_or_else(Error::busy)?;
            if ![&row.work, &row.negative]
                .into_iter()
                .flatten()
                .any(|work| work.version == version)
            {
                return Err(Error::busy());
            }
            row.fence = Some(proof);
            if self.save(&mut state, etag).await? {
                saved = true;
                break;
            }
        }
        if !saved {
            return Err(Error::busy());
        }
        let cells = self.server.cells().ok_or_else(Error::busy)?;
        let identity = IdentityKey {
            issuer: snapshot.issuer,
            subject: row.resource.external_id.clone(),
        };
        let registered = app::command_output(
            cells
                .command::<RegisterAccounts>(
                    Address::Directory,
                    app::mutation_identity().map_err(Error::unavailable)?,
                    vec![identity],
                )
                .await,
        )
        .map_err(Error::unavailable)?;
        let [actor] = registered.as_slice() else {
            return Err(Error::busy());
        };
        for _ in 0..ATTEMPTS {
            let (mut state, etag) = self.load().await?;
            let done = state
                .users
                .get(&id)
                .and_then(|row| row.work.as_ref())
                .is_some_and(|work| {
                    work.groups.iter().all(|(id, required)| {
                        state
                            .groups
                            .get(id)
                            .is_some_and(|group| group.applied >= *required)
                    })
                });
            let row = state.users.get_mut(&id).ok_or_else(Error::busy)?;
            if ![&row.work, &row.negative]
                .into_iter()
                .flatten()
                .any(|work| work.version == version)
            {
                return Err(Error::busy());
            }
            row.actor = Some(*actor);
            if done {
                row.work = row.negative.take();
            }
            if row
                .work
                .as_ref()
                .is_some_and(|work| work.groups.is_empty() && work.version == version)
            {
                row.work = None;
            }
            if self.save(&mut state, etag).await? {
                return Ok(());
            }
        }
        Err(Error::busy())
    }

    pub(super) async fn capture_group(&self, id: Uuid) -> Result<()> {
        for _ in 0..ATTEMPTS {
            let (mut state, etag) = self.load().await?;
            state.ready()?;
            let group = state.groups.get(&id).ok_or_else(Error::busy)?;
            if group.work.is_some() {
                return Ok(());
            }
            let Some(demand) = group.demand.as_ref() else {
                return Ok(());
            };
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
            let mut targets = Vec::new();
            for target in &demand.targets {
                let link = group
                    .links
                    .iter()
                    .find(|link| {
                        link.organization == target.organization && link.team == target.team
                    })
                    .ok_or_else(Error::busy)?;
                let pending = link
                    .intent
                    .as_ref()
                    .filter(|intent| intent.binding.generation == target.generation);
                let (mut binding, action, origin) = if let Some(intent) = pending {
                    let action = match intent.request.change {
                        membership::OwnerChange::Link { .. } => SyncAction::Link {
                            actor: intent.request.actor,
                            version: intent.request.version,
                        },
                        membership::OwnerChange::Unlink { .. } => SyncAction::Unlink {
                            actor: intent.request.actor,
                            version: intent.request.version,
                        },
                    };
                    (
                        intent.binding.clone(),
                        action,
                        ProjectionOrigin::Owner {
                            issuer: state.issuer.clone(),
                            consent: Box::new(intent.consent.clone()),
                        },
                    )
                } else if let Some(binding) = link
                    .current
                    .as_ref()
                    .filter(|binding| binding.generation == target.generation)
                {
                    (
                        binding.clone(),
                        if group.resource.deleted {
                            SyncAction::Retire
                        } else {
                            SyncAction::Refresh
                        },
                        ProjectionOrigin::Automatic {
                            issuer: state.issuer.clone(),
                        },
                    )
                } else {
                    let cells = self.server.cells().ok_or_else(Error::busy)?;
                    let inspected = app::query_output(
                        cells
                            .query::<membership::InspectProjection>(
                                Address::Organization(target.organization),
                                None,
                                membership::ProjectionKey {
                                    team: target.team,
                                    generation: target.generation,
                                },
                            )
                            .await,
                    )
                    .map_err(Error::unavailable)?;
                    if !inspected.known || inspected.active {
                        return Err(Error::busy());
                    }
                    (
                        inspected.requested_binding.ok_or_else(Error::busy)?,
                        SyncAction::Retire,
                        ProjectionOrigin::Automatic {
                            issuer: state.issuer.clone(),
                        },
                    )
                };
                binding.revision = demand.through;
                binding.name.clone_from(&group.resource.name);
                targets.push(TargetWork {
                    target: *target,
                    binding,
                    action,
                    origin,
                    after: None,
                    outcome: None,
                    error: None,
                });
            }
            let work = ProjectionWork {
                from: demand.from,
                through: demand.through,
                group_version: group.resource.revision,
                name: group.resource.name.clone(),
                people,
                targets,
            };
            let group = state.groups.get_mut(&id).ok_or_else(Error::busy)?;
            group.demand = None;
            if work.targets.is_empty() {
                group.applied = work.through;
            } else {
                group.work = Some(work);
            }
            if self.save(&mut state, etag).await? {
                return Ok(());
            }
        }
        Err(Error::busy())
    }

    async fn fill_people(&self, group_id: Uuid) -> Result<bool> {
        let (state, _) = self.load().await?;
        let work = state
            .groups
            .get(&group_id)
            .and_then(|group| group.work.as_ref())
            .ok_or_else(Error::busy)?;
        let missing: Vec<_> = work
            .people
            .iter()
            .filter(|person| person.actor.is_none())
            .take(100)
            .cloned()
            .collect();
        if missing.is_empty() {
            return Ok(false);
        }
        let keys = missing
            .iter()
            .map(|person| IdentityKey {
                issuer: state.issuer.clone(),
                subject: person.subject.clone(),
            })
            .collect();
        let cells = self.server.cells().ok_or_else(Error::busy)?;
        let registered = app::command_output(
            cells
                .command::<RegisterAccounts>(
                    Address::Directory,
                    app::mutation_identity().map_err(Error::unavailable)?,
                    keys,
                )
                .await,
        )
        .map_err(Error::unavailable)?;
        if registered.len() != missing.len() {
            return Err(Error::busy());
        }
        let through = work.through;
        for _ in 0..ATTEMPTS {
            let (mut state, etag) = self.load().await?;
            let work = state
                .groups
                .get_mut(&group_id)
                .and_then(|group| group.work.as_mut())
                .filter(|work| work.through == through)
                .ok_or_else(Error::busy)?;
            for (original, actor) in missing.iter().zip(&registered) {
                let person = work
                    .people
                    .iter_mut()
                    .find(|person| {
                        person.id == original.id
                            && person.version == original.version
                            && person.subject == original.subject
                    })
                    .ok_or_else(Error::busy)?;
                if person.actor.is_some_and(|old| old != *actor) {
                    return Err(Error::busy());
                }
                person.actor = Some(*actor);
            }
            if self.save(&mut state, etag).await? {
                return Ok(true);
            }
        }
        Err(Error::busy())
    }

    async fn checkpoint(
        &self,
        id: Uuid,
        through: u64,
        target: Target,
        after: Option<Uuid>,
        step: Step,
    ) -> Result<()> {
        for _ in 0..ATTEMPTS {
            let (mut state, etag) = self.load().await?;
            let group = state.groups.get_mut(&id).ok_or_else(Error::busy)?;
            let work = group
                .work
                .as_mut()
                .filter(|work| work.through == through)
                .ok_or_else(Error::busy)?;
            let selected = work
                .targets
                .iter_mut()
                .find(|row| row.target == target && row.after == after)
                .ok_or_else(Error::busy)?;
            match &step {
                Step::Native(progress) => {
                    selected.after = progress.next;
                    if progress.next.is_none() {
                        selected.outcome = Some(TargetOutcome::Applied);
                    }
                }
                Step::Terminal(outcome) => selected.outcome = Some(outcome.clone()),
            }
            selected.error = None;
            if work.targets.iter().all(|target| target.outcome.is_some()) {
                for link in &mut group.links {
                    let targets: Vec<_> = work
                        .targets
                        .iter()
                        .filter(|target| {
                            target.target.organization == link.organization
                                && target.target.team == link.team
                        })
                        .collect();
                    let owner_transition = targets.iter().find(|target| {
                        matches!(&target.origin, ProjectionOrigin::Owner { .. })
                            && (matches!(target.outcome, Some(TargetOutcome::Applied))
                                || matches!(target.action, SyncAction::Unlink { .. })
                                    && matches!(target.outcome, Some(TargetOutcome::Retired)))
                    });
                    if let Some(target) = owner_transition {
                        link.current = if matches!(target.action, SyncAction::Unlink { .. }) {
                            None
                        } else {
                            Some(target.binding.clone())
                        };
                    } else if let Some(current) = &link.current
                        && let Some(target) = targets
                            .iter()
                            .find(|target| target.target.generation == current.generation)
                    {
                        if matches!(target.action, SyncAction::Retire)
                            && matches!(
                                target.outcome,
                                Some(TargetOutcome::Applied | TargetOutcome::Retired)
                            )
                        {
                            link.current = None;
                        } else if matches!(target.outcome, Some(TargetOutcome::Applied)) {
                            link.current = Some(target.binding.clone());
                        }
                    }
                    if (group.demand.is_none() || owner_transition.is_some()) && targets.iter().any(|target| matches!(&target.origin, ProjectionOrigin::Owner { consent, .. } if link.intent.as_ref().is_some_and(|intent| intent.request.request_id == consent.request_id))) {
                        link.intent = None;
                    }
                }
                group.applied = work.through;
                group.work = None;
                group.links.retain(|link| {
                    link.current.is_some()
                        || link.intent.is_some()
                        || group.demand.as_ref().is_some_and(|demand| {
                            demand.targets.iter().any(|target| {
                                target.organization == link.organization && target.team == link.team
                            })
                        })
                });
            }
            if self.save(&mut state, etag).await? {
                return Ok(());
            }
        }
        Err(Error::busy())
    }

    async fn advance_target(&self, id: Uuid, target: Target) -> Result<()> {
        if self.fill_people(id).await? {
            return Ok(());
        }
        let (state, _) = self.load().await?;
        let work = state
            .groups
            .get(&id)
            .and_then(|group| group.work.as_ref())
            .ok_or_else(Error::busy)?;
        let row = work
            .targets
            .iter()
            .find(|row| row.target == target && row.outcome.is_none())
            .ok_or_else(Error::busy)?;
        let through = work.through;
        let input = work.input(row)?;
        let after = row.after;
        let cells = self.server.cells().ok_or_else(Error::busy)?;
        let inspection = app::query_output(
            cells
                .query::<membership::InspectProjection>(
                    Address::Organization(target.organization),
                    None,
                    membership::ProjectionKey {
                        team: target.team,
                        generation: target.generation,
                    },
                )
                .await,
        )
        .map_err(Error::unavailable)?;
        let mut retired = inspection.known && !inspection.active;
        if let ProjectionOrigin::Owner { consent, .. } = &input.origin {
            let request = owner_request(&input, consent)?;
            let receipt = app::query_output(
                cells
                    .query::<membership::OwnerRequestStatus>(
                        Address::Organization(target.organization),
                        None,
                        request,
                    )
                    .await,
            )
            .map_err(Error::unavailable)?;
            retired |= matches!(receipt, membership::OwnerRequestState::Saved(value) if matches!(value.as_ref(), membership::OwnerOutcome::NoEffect { .. } | membership::OwnerOutcome::NoConsent { .. }));
        }
        if retired {
            let server = Arc::clone(self.server);
            let captured = input.clone();
            let catalog_revision = crate::server::organization_membership::retire_unadmitted(
                self.server,
                target.organization,
                move || async move {
                    Issuer::new(&server)
                        .map_err(|_| app::Error::CellUnavailable)?
                        .prove_retired(id, through, target, &captured)
                        .await?;
                    Ok(None)
                },
            )
            .await
            .map_err(Error::unavailable)?;
            return self
                .checkpoint(
                    id,
                    through,
                    target,
                    after,
                    Step::Terminal(if inspection.known && !inspection.active {
                        TargetOutcome::Retired
                    } else {
                        TargetOutcome::NoEffect { catalog_revision }
                    }),
                )
                .await;
        }
        let server = Arc::clone(self.server);
        let captured = input.clone();
        let progress = crate::server::organization_membership::project(
            self.server,
            target.organization,
            input.clone(),
            move || async move {
                Issuer::new(&server)
                    .map_err(|_| app::Error::CellUnavailable)?
                    .admit(id, through, target, &captured)
                    .await
            },
        )
        .await;
        match progress {
            Ok(progress)
                if progress.outcome
                    == crate::cells::organization::teams::sync::SyncOutcome::Applied =>
            {
                self.checkpoint(id, through, target, after, Step::Native(progress))
                    .await
            }
            _ => {
                let server = Arc::clone(self.server);
                let captured = input.clone();
                let terminal = crate::server::organization_membership::retire_unadmitted(
                    self.server,
                    target.organization,
                    move || async move {
                        Issuer::new(&server)
                            .map_err(|_| app::Error::CellUnavailable)?
                            .prove_superseded(id, through, target, &captured)
                            .await
                    },
                )
                .await;
                match terminal {
                    Ok(catalog_revision) => {
                        self.checkpoint(
                            id,
                            through,
                            target,
                            after,
                            Step::Terminal(TargetOutcome::NoEffect { catalog_revision }),
                        )
                        .await
                    }
                    Err(_) => {
                        self.record_failure(id, through, target, after).await?;
                        Err(Error::busy())
                    }
                }
            }
        }
    }

    async fn record_failure(
        &self,
        id: Uuid,
        through: u64,
        target: Target,
        after: Option<Uuid>,
    ) -> Result<()> {
        for _ in 0..ATTEMPTS {
            let (mut state, etag) = self.load().await?;
            let selected = state
                .groups
                .get_mut(&id)
                .and_then(|group| group.work.as_mut())
                .filter(|work| work.through == through)
                .and_then(|work| {
                    work.targets.iter_mut().find(|row| {
                        row.target == target && row.after == after && row.outcome.is_none()
                    })
                })
                .ok_or_else(Error::busy)?;
            selected.error = Some(Diagnostic {
                code: Failure::AuthorityUnavailable,
                at: crate::auth::now_epoch().map_err(Error::unavailable)?,
            });
            if self.save(&mut state, etag).await? {
                return Ok(());
            }
        }
        Err(Error::busy())
    }

    pub(in crate::auth::scim) async fn sweep(&self) -> Result<()> {
        for _ in 0..8 {
            let (mut state, etag) = self.load().await?;
            state.ready()?;
            let users: Vec<_> = state
                .users
                .iter()
                .filter(|(_, row)| row.work.is_some() || row.negative.is_some())
                .map(|(id, _)| *id)
                .collect();
            let groups: Vec<_> = state
                .groups
                .iter()
                .filter(|(_, row)| row.work.is_some() || row.demand.is_some())
                .map(|(id, _)| *id)
                .collect();
            let next = |values: &[Uuid], after: Option<Uuid>| {
                values
                    .iter()
                    .copied()
                    .find(|id| after.is_none_or(|after| *id > after))
                    .or_else(|| values.first().copied())
            };
            let user = next(&users, state.scheduler.user_after);
            // The two cursors describe one immutable work suffix. Advancing the
            // group first lets another group's higher target reset this cursor
            // forever, starving healthy targets behind an unavailable peer.
            let group = state
                .scheduler
                .group_after
                .filter(|id| {
                    state
                        .groups
                        .get(id)
                        .and_then(|group| group.work.as_ref())
                        .is_some_and(|work| {
                            work.targets.iter().any(|row| {
                                row.outcome.is_none()
                                    && state
                                        .scheduler
                                        .target_after
                                        .is_none_or(|after| row.target > after)
                            })
                        })
                })
                .or_else(|| next(&groups, state.scheduler.group_after));
            let group_lane = group.is_some() && (state.scheduler.group_lane || user.is_none());
            state.scheduler.group_lane = !state.scheduler.group_lane;
            let mut target = None;
            if group_lane {
                let Some(id) = group else {
                    return Ok(());
                };
                if state.scheduler.group_after != Some(id) {
                    state.scheduler.target_after = None;
                }
                state.scheduler.group_after = Some(id);
                if let Some(work) = state.groups.get(&id).and_then(|group| group.work.as_ref()) {
                    let targets: Vec<_> = work
                        .targets
                        .iter()
                        .filter(|row| row.outcome.is_none())
                        .map(|row| row.target)
                        .collect();
                    target = targets
                        .iter()
                        .copied()
                        .find(|target| {
                            state
                                .scheduler
                                .target_after
                                .is_none_or(|after| *target > after)
                        })
                        .or_else(|| targets.first().copied());
                    state.scheduler.target_after = target;
                }
            } else if let Some(id) = user {
                state.scheduler.user_after = Some(id);
            } else {
                return Ok(());
            }
            // Advance discovery before effects, including a failed target. A
            // restart cannot let the first unavailable organization starve peers.
            if !self.save(&mut state, etag).await? {
                continue;
            }
            let result = if group_lane {
                let id = group.ok_or_else(Error::busy)?;
                match target {
                    Some(target) => self.advance_target(id, target).await,
                    None => self.capture_group(id).await,
                }
            } else {
                self.advance_user(user.ok_or_else(Error::busy)?).await
            };
            if let Err(error) = result {
                tracing::warn!(status = %error.0, "SCIM continuation remains pending");
            }
        }
        Ok(())
    }
}
