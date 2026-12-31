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

impl Issuer<'_> {
    pub(super) async fn advance_user(&self, id: Uuid) -> Result<()> {
        let (snapshot, _) = self.auth.scim_snapshot().await?;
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
            let (mut state, etag) = self.auth.scim_snapshot().await?;
            let row = state.users.get_mut(&id).ok_or_else(Error::busy)?;
            if ![&row.work, &row.negative]
                .into_iter()
                .flatten()
                .any(|work| work.version == version)
            {
                return Err(Error::busy());
            }
            row.fence = Some(proof);
            if self.auth.save_scim_snapshot(&mut state, etag).await? {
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
            let (mut state, etag) = self.auth.scim_snapshot().await?;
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
            if self.auth.save_scim_snapshot(&mut state, etag).await? {
                return Ok(());
            }
        }
        Err(Error::busy())
    }

    pub(super) async fn capture_group(&self, id: Uuid) -> Result<()> {
        for _ in 0..ATTEMPTS {
            let (mut state, etag) = self.auth.scim_snapshot().await?;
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
            if self.auth.save_scim_snapshot(&mut state, etag).await? {
                return Ok(());
            }
        }
        Err(Error::busy())
    }

    pub(in crate::auth::scim) async fn sweep(&self) -> Result<DirectoryState> {
        for _ in 0..8 {
            let (mut state, etag) = self.auth.scim_snapshot().await?;
            state.ready()?;
            // Only a confirmed miss of both the directory and legacy groups
            // produces a snapshot without a provider token.
            if etag.is_none() {
                return Ok(DirectoryState::Absent);
            }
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
                    return Ok(DirectoryState::Present);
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
                    let selected = targets
                        .iter()
                        .copied()
                        .find(|target| {
                            state
                                .scheduler
                                .target_after
                                .is_none_or(|after| *target > after)
                        })
                        .or_else(|| targets.first().copied());
                    state.scheduler.target_after = selected;
                    target = selected.map(|target| (target, work.through));
                }
            } else if let Some(id) = user {
                state.scheduler.user_after = Some(id);
            } else {
                return Ok(DirectoryState::Present);
            }
            // Advance discovery before effects, including a failed target. A
            // restart cannot let the first unavailable organization starve peers.
            if !self.auth.save_scim_snapshot(&mut state, etag).await? {
                continue;
            }
            let result = if group_lane {
                let id = group.ok_or_else(Error::busy)?;
                match target {
                    Some((target, through)) => self.advance_target(id, through, target).await,
                    None => self.capture_group(id).await,
                }
            } else {
                self.advance_user(user.ok_or_else(Error::busy)?).await
            };
            if let Err(error) = result {
                tracing::warn!(status = %error.0, "SCIM continuation remains pending");
            }
        }
        Ok(DirectoryState::Present)
    }
}
