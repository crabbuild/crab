//! Policy-serialized native organization membership and durable recovery.

use crate::{
    app::{self, Error, Result},
    auth::Principal,
    catalog::{
        MembershipActor,
        membership_changes::{Begin, DepartureGrants, Pending, Rejoin},
    },
    cells::{
        Address, CellClient,
        directory::{
            LookupIdentities, LookupProfiles,
            organizations::{Candidate, RecordCandidate},
        },
        organization::{
            Caller, ChangeOutcome, CheckDeparture, DecideInvitation, Decision, Departure,
            DepartureMember, DepartureMode, FinalizeDeparture, GetInvitation, GetOrganization,
            Invitation, InvitationState, Member, MemberKey, Role, membership,
            teams::repository_access::InspectMemberRepositoryRoles,
        },
    },
    repository::settings::{Authority, RulesetScope, with_ruleset_lease},
    server::{Server, management::action_sources},
};
use futures_util::{StreamExt, TryStreamExt, stream};
use serde::{Deserialize, Serialize};
use std::{future::Future, sync::Arc};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

mod native_authority;
mod projection;
pub(crate) use native_authority::{NativeOutcome, edit_authority};
#[cfg(test)]
pub(crate) use projection::project;
pub(crate) use projection::{project_locked, retire_unadmitted, retire_unadmitted_locked};

pub(crate) async fn actor(server: &Server, principal: &Principal) -> Result<Uuid> {
    let identity = app::account(principal)?;
    let actor = crate::repository::access::actor_id(server, identity).await?;
    app::account(principal)?;
    actor.ok_or(Error::NotFound)
}

pub(crate) async fn record_candidate(
    cells: &CellClient,
    organization: Uuid,
    actor: Uuid,
) -> Result<()> {
    app::command_output(
        cells
            .command::<RecordCandidate>(
                Address::Directory,
                app::mutation_identity()?,
                Candidate {
                    actor,
                    organization,
                },
            )
            .await,
    )
}

pub(crate) fn read_error(error: crate::cells::Error) -> Error {
    match error {
        crate::cells::Error::NotInitialized | crate::cells::Error::AccessDenied => Error::NotFound,
        other => Error::Cell(other),
    }
}

pub(crate) fn applied<T>(outcome: ChangeOutcome<T>) -> Result<T> {
    match outcome {
        ChangeOutcome::Applied(value) => Ok(value),
        ChangeOutcome::Conflict => Err(Error::Conflict),
        ChangeOutcome::NotFound => Err(Error::NotFound),
        ChangeOutcome::LastOwner => Err(Error::Invalid(
            "An organization must retain at least one owner. Invite or promote another owner first",
        )),
    }
}

pub(crate) async fn with_policy<T, F, Fut>(server: &Arc<Server>, id: Uuid, work: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce(CancellationToken) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T>> + Send,
{
    // Settle pending membership changes before reusing this organization's
    // authority for another membership change, team command, or reservation.
    let worker = Arc::clone(server);
    server
        .receives
        .spawn(async move {
            with_ruleset_lease(
                &worker,
                RulesetScope::Organization(id),
                &worker.cancellation,
                |cancel| async {
                    if cancel.is_cancelled() {
                        return Err(Error::MergeBusy);
                    }
                    require_ready(&worker, id).await?;
                    recover_locked(&worker, id).await?;
                    if cancel.is_cancelled() {
                        return Err(Error::MergeBusy);
                    }
                    work(cancel).await
                },
            )
            .await
        })
        .await
        .map_err(|_| Error::MergeBusy)?
}

pub(crate) fn target(id: Uuid) -> Result<Address> {
    if id.is_nil() {
        return Err(Error::Invalid("Organization ID is invalid"));
    }
    Ok(Address::Organization(id))
}

pub(crate) async fn require_owner(cells: &CellClient, address: Address, owner: Uuid) -> Result<()> {
    let role = cells
        .query::<GetOrganization>(address, None, Caller { actor: owner })
        .await
        .map_err(read_error)?
        .output
        .map(|result| result.role);
    if role != Some(Role::Owner) {
        return Err(Error::NotFound);
    }
    Ok(())
}

pub(crate) async fn depart(
    server: &Arc<Server>,
    principal: Principal,
    organization: Uuid,
    members: Vec<DepartureMember>,
    mode: DepartureMode,
) -> Result<Vec<Member>> {
    let owner = actor(server, &principal).await?;
    let decision = Departure {
        owner,
        members,
        mode,
    };
    if !decision.valid() {
        return Err(Error::Invalid(
            "Choose 1 to 50 distinct members with current versions",
        ));
    }
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let address = target(organization)?;
    // The Cell check admits a leaving member; anyone else must own the organization.
    if !decision.is_self_removal() {
        require_owner(&cells, address, owner).await?;
    }
    let worker = Arc::clone(server);
    let members = with_policy(server, organization, move |cancel| async move {
        applied(
            cells
                .query::<CheckDeparture>(address, None, decision.clone())
                .await
                .map_err(read_error)?
                .output,
        )?;
        let catalog = worker.catalog().ok_or(Error::NotFound)?;
        let (document, _) = catalog.load().await.map_err(app::repository_access_error)?;
        let caller = app::account(&principal)?;
        let issuer = worker
            .auth
            .as_ref()
            .map_or(caller.issuer.as_str(), |auth| auth.issuer());
        let members = departure_grants(&cells, address, &decision, issuer).await?;
        app::account(&principal)?;
        catalog
            .prepare_departure(
                Begin {
                    organization,
                    revision: document.version,
                    decision: decision.clone(),
                    members,
                    actor: MembershipActor {
                        issuer: caller.issuer,
                        subject: caller.subject,
                    },
                },
                &cancel,
            )
            .await
            .map_err(app::repository_access_error)?;
        if cancel.is_cancelled() {
            return Err(Error::MergeBusy);
        }
        finish_departure(&worker, organization, &decision).await
    })
    .await?;
    Authority::settled().await;
    Ok(members)
}

async fn departure_grants(
    cells: &CellClient,
    address: Address,
    decision: &Departure,
    issuer: &str,
) -> Result<Vec<DepartureGrants>> {
    let ids: Vec<_> = decision.members.iter().map(|member| member.actor).collect();
    let identities = app::query_output(
        cells
            .query::<LookupIdentities>(Address::Directory, None, ids.clone())
            .await,
    )?;
    if identities.len() != ids.len() {
        return Err(Error::CellContract(
            "Departure identity lookup returned an invalid result count",
        ));
    }
    // Repository ACLs are scoped to the configured issuer. A departed
    // account from another issuer must not revoke another subject's grants.
    let identities = identities
        .into_iter()
        .map(|identity| {
            let identity = identity.ok_or(Error::CellContract(
                "Organization member has no Directory identity",
            ))?;
            Ok((identity.issuer == issuer).then_some(MembershipActor {
                issuer: identity.issuer,
                subject: identity.subject,
            }))
        })
        .collect::<Result<Vec<_>>>()?;
    if decision.mode == DepartureMode::Remove {
        return Ok(identities
            .into_iter()
            .map(|identity| DepartureGrants {
                identity,
                name: String::new(),
                teams: Default::default(),
            })
            .collect());
    }

    let profiles = app::query_output(
        cells
            .query::<LookupProfiles>(Address::Directory, None, ids.clone())
            .await,
    )?;
    if profiles.len() != ids.len() {
        return Err(Error::CellContract(
            "Departure profile lookup returned an invalid result count",
        ));
    }
    // The policy lease holds the selected members and team edges stable.
    stream::iter(ids.into_iter().zip(identities).zip(profiles))
        .map(|((member, identity), profile)| async move {
            let identity = identity.ok_or(Error::Invalid(
                "A member’s identity provider is unavailable",
            ))?;
            let name = match profile {
                Some(profile) if profile.id == member => profile.name,
                None => member.to_string(),
                Some(_) => {
                    return Err(Error::CellContract(
                        "Organization profile lookup returned another actor",
                    ));
                }
            };
            let roles = cells
                .query::<InspectMemberRepositoryRoles>(
                    address,
                    None,
                    MemberKey {
                        actor: decision.owner,
                        member,
                    },
                )
                .await
                .map_err(read_error)?
                .output
                .ok_or(Error::NotFound)?;
            Ok(DepartureGrants {
                identity: Some(identity),
                name,
                teams: roles.teams.into_keys().collect(),
            })
        })
        .buffered(8)
        .try_collect()
        .await
}

async fn finish_departure(
    server: &Server,
    organization: Uuid,
    decision: &Departure,
) -> Result<Vec<Member>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let catalog = server.catalog().ok_or(Error::NotFound)?;
    let outcome = app::command_output(
        cells
            .command::<FinalizeDeparture>(
                target(organization)?,
                app::mutation_identity()?,
                decision.clone(),
            )
            .await,
    )?;
    let members = applied(outcome)?;
    catalog
        .finish_membership_change(organization, &Pending::Departure(decision.clone()), false)
        .await
        .map_err(app::repository_access_error)?;
    Ok(members)
}

async fn invitation_view(
    cells: &CellClient,
    address: Address,
    actor: Uuid,
) -> Result<Option<crate::cells::organization::InvitationView>> {
    Ok(cells
        .query::<GetInvitation>(
            address,
            None,
            MemberKey {
                actor,
                member: actor,
            },
        )
        .await
        .map_err(read_error)?
        .output)
}

async fn native_decision(
    cells: &CellClient,
    address: Address,
    decision: Decision,
) -> Result<ChangeOutcome<Invitation>> {
    app::command_output(
        cells
            .command::<DecideInvitation>(address, app::mutation_identity()?, decision)
            .await,
    )
}

pub(crate) async fn decide_locked(
    server: &Server,
    organization: Uuid,
    principal: &Principal,
    decision: Decision,
    cancel: &CancellationToken,
) -> Result<Invitation> {
    let account = app::account(principal)?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let address = target(organization)?;
    if decision.accept {
        let catalog = server.catalog().ok_or(Error::NotFound)?;
        let (document, _) = catalog.load().await.map_err(app::repository_access_error)?;
        let view = invitation_view(&cells, address, decision.actor)
            .await?
            .ok_or(Error::NotFound)?;
        let offer = view.invitation.ok_or(Error::NotFound)?;
        if offer.state == InvitationState::Accepted
            && offer.version == decision.version.checked_add(1).ok_or(Error::Conflict)?
        {
            // An accepted offer lacks organization metadata once the recipient
            // loses membership. The recipient can still read its history.
            return view.organization.map(|_| offer).ok_or(Error::Conflict);
        }
        if offer.state != InvitationState::Pending || offer.version != decision.version {
            return Err(Error::Conflict);
        }
        let reinstates = offer.reinstates == Some(true);
        if document
            .former_grants(organization, decision.actor)
            .is_some_and(|former| former.matches(offer.member_version))
        {
            let rejoin = Rejoin {
                recipient: decision.actor,
                invitation_version: decision.version,
                member_version: offer.member_version,
                reinstates,
                identity: MembershipActor {
                    issuer: account.issuer,
                    subject: account.subject,
                },
            };
            app::account(principal)?;
            catalog
                .prepare_rejoin(organization, document.version, rejoin.clone(), cancel)
                .await
                .map_err(app::repository_access_error)?;
            if cancel.is_cancelled() {
                return Err(Error::MergeBusy);
            }
            return finish_rejoin(server, organization, &rejoin)
                .await?
                .ok_or(Error::Conflict);
        }
        let edit = crate::catalog::membership_changes::NativeAuthorityEdit {
            organization,
            command: crate::catalog::membership_changes::NativeAuthorityCommand::Invitation {
                decision,
                member_version: offer.member_version,
                reinstates,
            },
        };
        app::account(principal)?;
        let NativeOutcome::Invitation(accepted) =
            native_authority::admit_locked(server, document.version, edit, cancel).await?
        else {
            return Err(Error::CellContract(
                "Invitation edit returned another command result",
            ));
        };
        return accepted.ok_or(Error::Conflict);
    }
    app::account(principal)?;
    applied(native_decision(&cells, address, decision).await?)
}

async fn resolve_invitation(
    server: &Server,
    organization: Uuid,
    decision: &Decision,
    member_version: u64,
    reinstates: bool,
) -> Result<Option<Invitation>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let address = target(organization)?;
    for attempt in 0..2 {
        let offer = invitation_view(&cells, address, decision.actor)
            .await?
            .and_then(|view| view.invitation)
            .ok_or(Error::CellContract("Captured invitation is missing"))?;
        if offer.version < decision.version {
            return Err(Error::Conflict);
        }
        if offer.member_version != member_version || (offer.reinstates == Some(true)) != reinstates
        {
            return Ok(None);
        }
        if offer.state == InvitationState::Accepted
            && offer.version == decision.version.checked_add(1).ok_or(Error::Conflict)?
        {
            return Ok(Some(offer));
        }
        if !matches!(
            offer.state,
            InvitationState::Pending | InvitationState::Expired
        ) || offer.version != decision.version
        {
            return Ok(None);
        }
        if attempt == 1 {
            let current = app::query_output(
                cells
                    .query::<crate::cells::organization::GetMember>(
                        address,
                        None,
                        MemberKey {
                            actor: decision.actor,
                            member: decision.actor,
                        },
                    )
                    .await,
            )?;
            return if current.is_some_and(|member| member.version > member_version) {
                Ok(None)
            } else {
                Err(Error::Conflict)
            };
        }
        match native_decision(&cells, address, decision.clone()).await? {
            ChangeOutcome::Applied(offer) => return Ok(Some(offer)),
            // Another identical RPC may have committed after the Pending read.
            // Re-read its exact versioned offer before classifying the outcome.
            ChangeOutcome::Conflict => {}
            ChangeOutcome::NotFound => return Err(Error::Conflict),
            ChangeOutcome::LastOwner => {
                return Err(Error::CellContract(
                    "Invitation acceptance returned a last-owner error",
                ));
            }
        }
    }
    Err(Error::Conflict)
}

async fn finish_rejoin(
    server: &Server,
    organization: Uuid,
    rejoin: &Rejoin,
) -> Result<Option<Invitation>> {
    let accepted = resolve_invitation(
        server,
        organization,
        &Decision {
            actor: rejoin.recipient,
            version: rejoin.invitation_version,
            accept: true,
        },
        rejoin.member_version,
        rejoin.reinstates,
    )
    .await?;
    let catalog = server.catalog().ok_or(Error::NotFound)?;
    let forks_restored = catalog
        .finish_membership_change(
            organization,
            &Pending::Rejoin(rejoin.clone()),
            accepted.is_some(),
        )
        .await
        .map_err(app::repository_access_error)?;
    if forks_restored {
        let (document, _) = catalog.load().await.map_err(app::repository_access_error)?;
        let owned = document
            .repositories
            .iter()
            .filter(|record| {
                record.organization_id() == Some(organization)
                    && record.fork_owner.as_ref() == Some(&rejoin.identity)
            })
            .map(|record| (record.id, record.ownership_epoch))
            .collect();
        let installed = server.install_catalog(document).await;
        // The catalog holds the restore even if this host cannot load it yet.
        action_sources::claim(server, owned);
        installed.map_err(|error| Error::RepositorySetup(Box::new(error)))?;
    }
    Ok(accepted)
}

pub(crate) async fn recover_locked(server: &Server, organization: Uuid) -> Result<()> {
    let catalog = server.catalog().ok_or(Error::NotFound)?;
    let (document, _) = catalog.load().await.map_err(app::repository_access_error)?;
    match document.pending_membership_changes.get(&organization) {
        Some(Pending::Departure(decision)) => {
            finish_departure(server, organization, decision).await?;
        }
        Some(Pending::Rejoin(rejoin)) => {
            finish_rejoin(server, organization, rejoin).await?;
        }
        Some(Pending::ManagedProjection(managed)) => {
            projection::finish(server, organization, managed).await?;
        }
        Some(Pending::NativeAuthority(edit)) => {
            native_authority::finish(server, edit).await?;
        }
        None => {}
    }
    Ok(())
}

pub(crate) async fn recover(server: &Server, organization: Uuid) -> Result<()> {
    with_ruleset_lease(
        server,
        RulesetScope::Organization(organization),
        &server.cancellation,
        |cancel| async move {
            if cancel.is_cancelled() {
                return Err(Error::MergeBusy);
            }
            require_ready(server, organization).await?;
            recover_locked(server, organization).await
        },
    )
    .await
}

async fn require_ready(server: &Server, organization: Uuid) -> Result<()> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    app::query_output(
        cells
            .query::<membership::RequireReady>(target(organization)?, None, ())
            .await,
    )
}

/// Native preparation and current canonical journal admission are separate states.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OrganizationMembershipStatus {
    pub native: membership::OrganizationMembershipState,
    pub admitted: bool,
}

pub(crate) async fn preparation_status(
    server: &Server,
    organization: Uuid,
    owner: Uuid,
) -> Result<OrganizationMembershipStatus> {
    with_ruleset_lease(
        server,
        RulesetScope::Organization(organization),
        &server.cancellation,
        |_| async {
            let cells = server.cells().ok_or(Error::CellUnavailable)?;
            let native = app::query_output(
                cells
                    .query::<membership::GetPreparation>(
                        target(organization)?,
                        None,
                        Caller { actor: owner },
                    )
                    .await,
            )?;
            let catalog = server.catalog().ok_or(Error::NotFound)?;
            let (document, _) = catalog.load().await.map_err(app::repository_access_error)?;
            let admitted = native == membership::OrganizationMembershipState::Ready
                && !document
                    .pending_membership_changes
                    .contains_key(&organization);
            Ok(OrganizationMembershipStatus { native, admitted })
        },
    )
    .await
}

pub(crate) async fn prepare(
    server: &Arc<Server>,
    organization: Uuid,
    input: membership::PrepareInput,
) -> Result<OrganizationMembershipStatus> {
    let worker = Arc::clone(server);
    server
        .receives
        .spawn(async move {
            with_ruleset_lease(
                &worker,
                RulesetScope::Organization(organization),
                &worker.cancellation,
                |cancel| {
                    let worker = &worker;
                    async move {
                        let cells = worker.cells().ok_or(Error::CellUnavailable)?;
                        // Preparation alone can backfill beside an existing frozen human
                        // journal. It never admits ordinary work or substitutes its decision.
                        app::query_output(
                            cells
                                .query::<membership::GetPreparation>(
                                    target(organization)?,
                                    None,
                                    Caller { actor: input.actor },
                                )
                                .await,
                        )?;
                        let catalog = worker.catalog().ok_or(Error::NotFound)?;
                        let (document, _) =
                            catalog.load().await.map_err(app::repository_access_error)?;
                        if document
                            .pending_membership_changes
                            .get(&organization)
                            .is_some_and(|pending| {
                                !matches!(pending, Pending::Departure(_) | Pending::Rejoin(_))
                            })
                        {
                            return Err(Error::Invalid(
                                "Finish managed membership recovery before preparation",
                            ));
                        }
                        if cancel.is_cancelled() {
                            return Err(Error::MergeBusy);
                        }
                        let native = app::command_output(
                            cells
                                .command::<membership::Prepare>(
                                    target(organization)?,
                                    app::mutation_identity()?,
                                    input,
                                )
                                .await,
                        )?;
                        if cancel.is_cancelled() {
                            return Err(Error::MergeBusy);
                        }
                        let admitted = if native == membership::OrganizationMembershipState::Ready {
                            // The backfill is authority-neutral. The final frame keeps the
                            // same policy lease through old human finalization and Finish;
                            // native Ready alone must never be advertised as admission.
                            recover_locked(worker, organization).await?;
                            let (document, _) =
                                catalog.load().await.map_err(app::repository_access_error)?;
                            if document
                                .pending_membership_changes
                                .contains_key(&organization)
                            {
                                return Err(Error::MergeBusy);
                            }
                            true
                        } else {
                            false
                        };
                        Ok(OrganizationMembershipStatus { native, admitted })
                    }
                },
            )
            .await
        })
        .await
        .map_err(|_| Error::MergeBusy)?
}

#[cfg(test)]
mod tests;
