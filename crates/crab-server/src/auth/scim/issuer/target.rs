use super::admission::owner_request;
use super::*;
use crate::{
    app,
    cells::{
        Address,
        directory::{IdentityKey, RegisterAccounts},
        organization::membership,
    },
};
use std::sync::Arc;

fn provisioning_error(error: Error) -> app::Error {
    app::Error::Provisioning(Box::new(error))
}

enum Step {
    Native(membership::Progress),
    Terminal(TargetOutcome),
}

impl Issuer<'_> {
    async fn fill_people(&self, group_id: Uuid, through: u64, target: Target) -> Result<bool> {
        let (state, _) = self.auth.scim_snapshot().await?;
        let work = state
            .groups
            .get(&group_id)
            .and_then(|group| group.work.as_ref())
            .filter(|work| {
                work.through == through
                    && work
                        .targets
                        .iter()
                        .any(|row| row.target == target && row.outcome.is_none())
            })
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
            let (mut state, etag) = self.auth.scim_snapshot().await?;
            let work = state
                .groups
                .get_mut(&group_id)
                .and_then(|group| group.work.as_mut())
                .filter(|work| {
                    work.through == through
                        && work
                            .targets
                            .iter()
                            .any(|row| row.target == target && row.outcome.is_none())
                })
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
            if self.auth.save_scim_snapshot(&mut state, etag).await? {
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
            let (mut state, etag) = self.auth.scim_snapshot().await?;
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
            if self.auth.save_scim_snapshot(&mut state, etag).await? {
                return Ok(());
            }
        }
        Err(Error::busy())
    }

    pub(super) async fn advance_target(
        &self,
        id: Uuid,
        through: u64,
        target: Target,
    ) -> Result<()> {
        let server = Arc::clone(self.server);
        let worker = Arc::clone(&server);
        let result = crate::server::organization_membership::with_policy(
            &server,
            target.organization,
            move |cancel| async move {
                Issuer::new(&worker)
                    .map_err(provisioning_error)?
                    .advance_target_locked(id, through, target, || async { Ok(()) }, &cancel)
                    .await
                    .map_err(provisioning_error)
            },
        )
        .await;
        if let Err(error) = &result
            && !matches!(error, app::Error::Provisioning(_))
            && let Ok((state, _)) = self.auth.scim_snapshot().await
            && let Some(row) = state
                .groups
                .get(&id)
                .and_then(|group| group.work.as_ref())
                .filter(|work| work.through == through)
                .and_then(|work| {
                    work.targets
                        .iter()
                        .find(|row| row.target == target && row.outcome.is_none())
                })
            && let Err(failed) = self
                .record_failure(id, through, target, row.after, Failure::from_error(error))
                .await
        {
            tracing::warn!(status = %failed.0, "Provisioning diagnostic remains unavailable");
        }
        result.map_err(Error::unavailable)
    }

    pub(super) async fn advance_target_locked<G, Fut>(
        &self,
        id: Uuid,
        through: u64,
        target: Target,
        guard: G,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<()>
    where
        G: Fn() -> Fut + Clone + Send + 'static,
        Fut: std::future::Future<Output = app::Result<()>> + Send,
    {
        guard().await.map_err(Error::unavailable)?;
        if cancel.is_cancelled() {
            return Err(Error::busy());
        }
        let (captured, _) = self.auth.scim_snapshot().await?;
        let after = captured
            .groups
            .get(&id)
            .and_then(|group| group.work.as_ref())
            .filter(|work| work.through == through)
            .and_then(|work| {
                work.targets
                    .iter()
                    .find(|row| row.target == target && row.outcome.is_none())
            })
            .ok_or_else(Error::busy)?
            .after;
        let result = async {
            if self.fill_people(id, through, target).await? {
                return Ok(());
            }
            let (state, _) = self.auth.scim_snapshot().await?;
            let work = state
                .groups
                .get(&id)
                .and_then(|group| group.work.as_ref())
                .filter(|work| work.through == through)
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
                let admission = guard.clone();
                let catalog_revision = crate::server::organization_membership::retire_unadmitted_locked(
                    self.server,
                    target.organization,
                    move || async move {
                        admission().await?;
                        Issuer::new(&server)
                            .map_err(|_| app::Error::CellUnavailable)?
                            .prove_retired(id, through, target, &captured)
                            .await?;
                        Ok(None)
                    },
                    cancel,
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
            let admission = guard.clone();
            let progress = crate::server::organization_membership::project_locked(
                self.server,
                target.organization,
                input.clone(),
                move || async move {
                    admission().await?;
                    Issuer::new(&server)
                        .map_err(|_| app::Error::CellUnavailable)?
                        .admit(id, through, target, &captured)
                        .await
                },
                cancel,
            )
            .await;
            match progress {
                Ok(progress)
                    if progress.outcome
                        == crate::cells::organization::teams::sync::SyncOutcome::Applied =>
                {
                    if progress.next.is_none() {
                        // Nobody may see this roster applied while a push still
                        // relies on the previous one.
                        crate::repository::settings::Authority::settled().await;
                    }
                    self.checkpoint(id, through, target, after, Step::Native(progress))
                        .await
                }
                failed => {
                    let failure = match failed { Err(error) => error, Ok(_) => app::Error::Conflict };
                    let server = Arc::clone(self.server);
                    let captured = input.clone();
                    let admission = guard.clone();
                    let terminal = crate::server::organization_membership::retire_unadmitted_locked(
                        self.server,
                        target.organization,
                        move || async move {
                            admission().await?;
                            Issuer::new(&server)
                                .map_err(|_| app::Error::CellUnavailable)?
                                .prove_superseded(id, through, target, &captured)
                                .await
                        },
                        cancel,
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
                        Err(terminal) => {
                            tracing::warn!(error = %terminal, "Provisioning terminal proof remains unavailable");
                            Err(Error::unavailable(failure))
                        }
                    }
                }
            }
        }.await;
        if let Err(error) = &result
            && let Err(failed) = self
                .record_failure(id, through, target, after, Failure::from_error(error))
                .await
        {
            tracing::warn!(status = %failed.0, "Provisioning diagnostic remains unavailable");
        }
        result
    }

    async fn record_failure(
        &self,
        id: Uuid,
        through: u64,
        target: Target,
        after: Option<Uuid>,
        code: Failure,
    ) -> Result<()> {
        for _ in 0..ATTEMPTS {
            let (mut state, etag) = self.auth.scim_snapshot().await?;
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
                code,
                at: crate::auth::now_epoch().map_err(Error::unavailable)?,
            });
            if self.auth.save_scim_snapshot(&mut state, etag).await? {
                return Ok(());
            }
        }
        Err(Error::busy())
    }
}
