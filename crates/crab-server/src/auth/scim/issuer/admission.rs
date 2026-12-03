use super::*;
use crate::{
    app,
    cells::{Address, organization::membership},
};

impl Issuer<'_> {
    pub(super) async fn prove_retired(
        &self,
        id: Uuid,
        through: u64,
        target: Target,
        input: &crate::cells::organization::teams::sync::SyncInput,
    ) -> app::Result<()> {
        let cells = self.server.cells().ok_or(app::Error::CellUnavailable)?;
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
        )?;
        let mut retired = inspection.known && !inspection.active;
        if let ProjectionOrigin::Owner { consent, .. } = &input.origin {
            let receipt = app::query_output(
                cells
                    .query::<membership::OwnerRequestStatus>(
                        Address::Organization(target.organization),
                        None,
                        owner_request(input, consent).map_err(|_| app::Error::Conflict)?,
                    )
                    .await,
            )?;
            match receipt {
                membership::OwnerRequestState::Saved(saved) => match saved.as_ref() {
                    membership::OwnerOutcome::NoEffect { .. }
                    | membership::OwnerOutcome::NoConsent { .. } => retired = true,
                    membership::OwnerOutcome::Admitted { complete: true, .. } if retired => {}
                    _ => return Err(app::Error::Conflict),
                },
                _ => return Err(app::Error::Conflict),
            }
        }
        let (state, _) = self
            .auth
            .scim_snapshot()
            .await
            .map_err(|_| app::Error::CellUnavailable)?;
        let selected = state
            .groups
            .get(&id)
            .and_then(|group| group.work.as_ref())
            .filter(|work| work.through == through)
            .is_some_and(|work| {
                work.targets.iter().any(|row| {
                    row.target == target && row.after == input.after && row.outcome.is_none()
                })
            });
        if retired && selected {
            Ok(())
        } else {
            Err(app::Error::Conflict)
        }
    }

    pub(super) async fn prove_superseded(
        &self,
        id: Uuid,
        through: u64,
        target: Target,
        input: &crate::cells::organization::teams::sync::SyncInput,
    ) -> app::Result<Option<membership::NoEffect>> {
        let cells = self.server.cells().ok_or(app::Error::CellUnavailable)?;
        if matches!(
            app::query_output(
                cells
                    .query::<membership::Check>(
                        Address::Organization(target.organization),
                        None,
                        input.clone()
                    )
                    .await
            )?,
            membership::CheckOutcome::Applied(_)
        ) {
            return Err(app::Error::Conflict);
        }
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
        )?;
        if inspected.pending_revision == Some(input.binding.revision)
            && inspected.pending_core
                == Some(
                    membership::core_digest(input)
                        .map_err(app::Error::Cell)?
                        .to_hex()
                        .to_string(),
                )
        {
            return Err(app::Error::Conflict);
        }
        let (state, _) = self
            .auth
            .scim_snapshot()
            .await
            .map_err(|_| app::Error::CellUnavailable)?;
        let group = state.groups.get(&id).ok_or(app::Error::Conflict)?;
        let work = group
            .work
            .as_ref()
            .filter(|work| work.through == through)
            .ok_or(app::Error::Conflict)?;
        let superseded = group.revision > through
            && (group.resource.deleted
                || work.people.iter().any(|person| {
                    person.active
                        && state.users.get(&person.id).is_some_and(|row| {
                            row.resource.version > person.version
                                && (!row.resource.profile.active || row.resource.deleted)
                        })
                }));
        if let ProjectionOrigin::Owner { consent, .. } = &input.origin {
            let request = owner_request(input, consent).map_err(|_| app::Error::Conflict)?;
            let original = app::query_output(
                cells
                    .query::<membership::OwnerRequestStatus>(
                        Address::Organization(target.organization),
                        None,
                        request.clone(),
                    )
                    .await,
            )?;
            if !matches!(original, membership::OwnerRequestState::Missing) {
                return Err(app::Error::Conflict);
            }
            let account = self
                .auth
                .consent_account_state(&consent.identity)
                .await
                .map_err(|_| app::Error::CellUnavailable)?;
            let current = app::query_output(
                cells
                    .query::<membership::CaptureOwnerConsent>(
                        Address::Organization(target.organization),
                        None,
                        request.clone(),
                    )
                    .await,
            )?;
            let reason = if account.revision > consent.account_revision {
                membership::NoEffectReason::AccountFenced {
                    revision: account.revision,
                }
            } else if current.as_ref().is_none_or(|owner| {
                owner.member_version > consent.member_version
                    || owner.membership_epoch > consent.membership_epoch
            }) {
                membership::NoEffectReason::NativeAuthorityChanged
            } else if superseded {
                membership::NoEffectReason::SourceSuperseded {
                    from: through,
                    through: group.revision,
                }
            } else {
                return Err(app::Error::Conflict);
            };
            return Ok(Some(membership::NoEffect::Captured {
                request,
                consent: consent.clone(),
                reason,
            }));
        }
        if superseded {
            Ok(None)
        } else {
            Err(app::Error::Conflict)
        }
    }

    pub(super) async fn admit(
        &self,
        id: Uuid,
        through: u64,
        target: Target,
        input: &crate::cells::organization::teams::sync::SyncInput,
    ) -> app::Result<()> {
        let cells = self.server.cells().ok_or(app::Error::CellUnavailable)?;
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
        )?;
        let core = membership::core_digest(input)
            .map_err(app::Error::Cell)?
            .to_hex()
            .to_string();
        let replay = app::query_output(
            cells
                .query::<membership::Check>(
                    Address::Organization(target.organization),
                    None,
                    input.clone(),
                )
                .await,
        )?;
        let admitted = matches!(replay, membership::CheckOutcome::Applied(_))
            || inspection.pending_revision == Some(input.binding.revision)
                && inspection.pending_core == Some(core);
        let (state, _) = self
            .auth
            .scim_snapshot()
            .await
            .map_err(|_| app::Error::CellUnavailable)?;
        let work = state
            .groups
            .get(&id)
            .and_then(|group| group.work.as_ref())
            .filter(|work| work.through == through)
            .ok_or(app::Error::Conflict)?;
        if !work
            .targets
            .iter()
            .any(|row| row.target == target && row.after == input.after && row.outcome.is_none())
        {
            return Err(app::Error::Conflict);
        }
        if admitted {
            return Ok(());
        }
        if state
            .groups
            .get(&id)
            .is_some_and(|group| group.resource.deleted)
            && !matches!(input.action, SyncAction::Unlink { .. } | SyncAction::Retire)
        {
            return Err(app::Error::Conflict);
        }
        if let ProjectionOrigin::Owner { consent, .. } = &input.origin {
            let account = self
                .auth
                .consent_account_state(&consent.identity)
                .await
                .map_err(|_| app::Error::CellUnavailable)?;
            if account.suspended || account.revision != consent.account_revision {
                return Err(app::Error::Conflict);
            }
        }
        for person in work.people.iter().filter(|person| person.active) {
            let current = state.users.get(&person.id).ok_or(app::Error::Conflict)?;
            if current.resource.deleted
                || !current.resource.profile.active
                || current.resource.external_id != person.subject
                || !matches!(current.fence, Some(ManagedProof::Exact { id, version, active: true, .. }) if id == person.id && version == current.resource.version)
            {
                return Err(app::Error::Conflict);
            }
        }
        Ok(())
    }
}

pub(super) fn owner_request(
    input: &crate::cells::organization::teams::sync::SyncInput,
    consent: &OwnerConsent,
) -> Result<OwnerRequest> {
    let (actor, version, change) = match input.action {
        SyncAction::Link { actor, version } => (
            actor,
            version,
            membership::OwnerChange::Link {
                group: input.binding.group,
                enrollment: input.binding.enrollment,
            },
        ),
        SyncAction::Unlink { actor, version } => (
            actor,
            version,
            membership::OwnerChange::Unlink {
                generation: input.binding.generation,
            },
        ),
        SyncAction::Refresh | SyncAction::Retire => return Err(Error::busy()),
    };
    Ok(OwnerRequest {
        actor,
        team: input.team,
        request_id: consent.request_id,
        version,
        change,
    })
}
