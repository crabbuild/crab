use super::*;
use crate::{
    app,
    auth::Principal,
    cells::{Address, organization::membership},
};
use std::{future::Future, sync::Arc};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TeamProvisioningTarget"))]
pub(crate) struct ProvisioningTarget {
    pub group: Uuid,
    pub generation: Uuid,
    pub projection_revision: u64,
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TeamProvisioningDiagnostics"))]
pub(crate) enum ProvisioningDiagnostics {
    Available {
        desired_group_revision: Option<u64>,
        desired_projection_revision: Option<u64>,
        target: Option<ProvisioningTarget>,
        pending: bool,
        failure: Option<Diagnostic>,
    },
    Unavailable,
    PreparationRequired,
    NotAuthorized,
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TeamProvisioningRetryOutcome"))]
pub(crate) enum ProvisioningRetryOutcome {
    Applied { target: ProvisioningTarget },
    Pending { target: ProvisioningTarget },
    Superseded { target: ProvisioningTarget },
}

impl Failure {
    pub(super) fn from_error(error: &(dyn std::error::Error + 'static)) -> Self {
        let mut cause = Some(error);
        while let Some(error) = cause {
            if matches!(
                error.downcast_ref::<crate::cells::Error>(),
                Some(crate::cells::Error::SchemaUnavailable | crate::cells::Error::NotInitialized)
            ) {
                return Self::PreparationRequired;
            }
            if matches!(
                error.downcast_ref::<app::Error>(),
                Some(app::Error::Conflict)
            ) {
                return Self::SourceChanged;
            }
            cause = error.source();
        }
        Self::AuthorityUnavailable
    }
}

impl Issuer<'_> {
    pub(in crate::auth::scim) async fn diagnostics(
        &self,
        organization: Uuid,
        team: Uuid,
        native_generation: Option<Uuid>,
    ) -> Result<ProvisioningDiagnostics> {
        let (state, _) = self.auth.scim_snapshot().await?;
        if !matches!(state.phase, Phase::Ready) {
            return Ok(ProvisioningDiagnostics::PreparationRequired);
        }
        let mut matches = state.groups.iter().filter(|(_, group)| {
            group
                .targets()
                .iter()
                .any(|target| target.organization == organization && target.team == team)
        });
        let Some((id, group)) = matches.next() else {
            return Ok(if native_generation.is_some() {
                ProvisioningDiagnostics::Unavailable
            } else {
                ProvisioningDiagnostics::Available {
                    desired_group_revision: None,
                    desired_projection_revision: None,
                    target: None,
                    pending: false,
                    failure: None,
                }
            });
        };
        if matches.next().is_some() {
            return Ok(ProvisioningDiagnostics::Unavailable);
        }
        let link = group
            .links
            .iter()
            .find(|link| link.organization == organization && link.team == team);
        let generation = link
            .and_then(|link| {
                link.intent
                    .as_ref()
                    .map(|intent| intent.binding.generation)
                    .or_else(|| link.current.as_ref().map(|binding| binding.generation))
            })
            .or(native_generation);
        let work = group.work.as_ref();
        let row = work.and_then(|work| {
            work.targets.iter().find(|row| {
                row.target.organization == organization
                    && row.target.team == team
                    && generation.is_none_or(|generation| generation == row.target.generation)
            })
        });
        let demand = group.demand.as_ref().is_some_and(|demand| {
            demand
                .targets
                .iter()
                .any(|target| target.organization == organization && target.team == team)
        });
        let pending = demand
            || row.is_some_and(|row| row.outcome.is_none())
            || row.is_none() && link.is_some_and(|link| link.intent.is_some());
        let target = work
            .zip(row)
            .filter(|(_, row)| row.outcome.is_none())
            .map(|(work, row)| ProvisioningTarget {
                group: *id,
                generation: row.target.generation,
                projection_revision: work.through,
            });
        Ok(ProvisioningDiagnostics::Available {
            desired_group_revision: Some(group.resource.revision),
            desired_projection_revision: Some(group.revision),
            target,
            pending,
            failure: row.and_then(|row| row.error.clone()),
        })
    }

    pub(super) async fn retry_locked<G, Fut>(
        &self,
        organization: Uuid,
        team: Uuid,
        expected: ProvisioningTarget,
        guard: G,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> app::Result<ProvisioningRetryOutcome>
    where
        G: Fn() -> Fut + Clone + Send + 'static,
        Fut: Future<Output = app::Result<()>> + Send,
    {
        let target = Target {
            organization,
            team,
            generation: expected.generation,
        };
        let (state, _) = self
            .auth
            .scim_snapshot()
            .await
            .map_err(provisioning_error)?;
        state.ready().map_err(provisioning_error)?;
        let selected = state
            .groups
            .get(&expected.group)
            .and_then(|group| group.work.as_ref())
            .filter(|work| work.through == expected.projection_revision)
            .and_then(|work| work.targets.iter().find(|row| row.target == target));
        if selected.is_some_and(|row| row.outcome.is_none())
            && let Err(error) = self
                .advance_target_locked(
                    expected.group,
                    expected.projection_revision,
                    target,
                    guard.clone(),
                    cancel,
                )
                .await
        {
            tracing::warn!(status = %error.0, "Exact provisioning target remains pending");
        }
        guard().await?;
        let (state, _) = self
            .auth
            .scim_snapshot()
            .await
            .map_err(provisioning_error)?;
        let group = state.groups.get(&expected.group);
        let row = group
            .and_then(|group| group.work.as_ref())
            .filter(|work| work.through == expected.projection_revision)
            .and_then(|work| work.targets.iter().find(|row| row.target == target));
        if row.is_some_and(|row| row.outcome.is_none()) {
            return Ok(ProvisioningRetryOutcome::Pending { target: expected });
        }
        let checkpointed = row
            .is_some_and(|row| matches!(row.outcome, Some(TargetOutcome::Applied)))
            || group.is_some_and(|group| {
                group.links.iter().any(|link| {
                    link.organization == organization
                        && link.team == team
                        && link.current.as_ref().is_some_and(|binding| {
                            binding.generation == expected.generation
                                && binding.revision == expected.projection_revision
                        })
                })
            });
        if checkpointed {
            let native = app::query_output(
                self.server
                    .cells()
                    .ok_or(app::Error::CellUnavailable)?
                    .query::<membership::InspectProjection>(
                        Address::Organization(organization),
                        None,
                        membership::ProjectionKey {
                            team,
                            generation: expected.generation,
                        },
                    )
                    .await,
            )?;
            guard().await?;
            if native.active
                && native.applied_revision == Some(expected.projection_revision)
                && native
                    .current
                    .as_ref()
                    .is_some_and(|binding| binding.generation == expected.generation)
            {
                return Ok(ProvisioningRetryOutcome::Applied { target: expected });
            }
        }
        // This settles only the captured reconciliation attempt. A later target
        // cannot prove the original business request committed or had no effect.
        Ok(ProvisioningRetryOutcome::Superseded { target: expected })
    }
}

fn provisioning_error(error: Error) -> app::Error {
    app::Error::Provisioning(Box::new(error))
}

pub(in crate::auth::scim) async fn retry(
    server: &Arc<Server>,
    principal: Principal,
    organization: Uuid,
    team: Uuid,
    expected: ProvisioningTarget,
) -> app::Result<ProvisioningRetryOutcome> {
    if expected.group.is_nil()
        || expected.generation.is_nil()
        || !(1..=crate::cells::organization::MAX_VERSION).contains(&expected.projection_revision)
    {
        return Err(app::Error::Invalid(
            "Choose the exact saved provisioning target",
        ));
    }
    let worker = Arc::clone(server);
    let guard = move || {
        let worker = Arc::clone(&worker);
        let principal = principal.clone();
        async move {
            worker
                .auth
                .as_ref()
                .ok_or(app::Error::NotFound)?
                .verified_owner_account(&principal)
                .await
                .ok_or(app::Error::NotFound)?;
            let actor = crate::server::organization_membership::actor(&worker, &principal).await?;
            let cells = worker.cells().ok_or(app::Error::CellUnavailable)?;
            crate::server::organization_membership::require_owner(
                cells.as_ref(),
                Address::Organization(organization),
                actor,
            )
            .await
        }
    };
    guard().await?;
    let worker = Arc::clone(server);
    crate::server::organization_membership::with_policy(
        server,
        organization,
        move |cancel| async move {
            guard().await?;
            Issuer::new(&worker)
                .map_err(provisioning_error)?
                .retry_locked(organization, team, expected, guard, &cancel)
                .await
        },
    )
    .await
}
