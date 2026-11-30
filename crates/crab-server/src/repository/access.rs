use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    time::Duration,
};

use futures_util::{StreamExt, TryStreamExt};
use uuid::Uuid;

use crate::{
    RepositoryAccess, RepositoryMember,
    app::{self, Error, Result},
    auth::Principal,
    catalog::{
        ForkCreatorAccess, MembershipSnapshot, RepositoryApplicationState, RepositoryBaseline,
        TeamGrant,
    },
    cells::{
        Address, CellClient,
        directory::{
            AccountsExist, GetActor, IdentityKey, LookupAccounts, LookupIdentities, LookupProfiles,
            LookupRoutingAccounts, RoutingLookup,
        },
        organization::{
            Caller, GetOrganization, Role,
            discovery::{GetLanding, Landing},
            teams::{
                repository_access::{
                    ActorTeams, RepositoryActor, RepositoryRosterQuery, RepositoryTeamNames,
                    RepositoryTeamQuery, RepositoryTeamRoster, RepositoryTeamsForActor,
                    VisibleRepositoryTeams,
                },
                review_routing::{Algorithm, ReviewRoster},
            },
        },
        repository::{
            MergeReviewers, RepositoryAuthor,
            review_requests::{automatic::TeamRecipients, routing},
        },
    },
    server::Server,
};

use super::Repository;

pub(crate) async fn actor_id(server: &Server, key: IdentityKey) -> Result<Option<Uuid>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let result = app::query_output(
        cells
            .query::<LookupAccounts>(Address::Directory, None, vec![key])
            .await,
    )?;
    match result.as_slice() {
        [id] => Ok(*id),
        _ => Err(Error::CellContract(
            "Account lookup returned an invalid result count",
        )),
    }
}

pub(crate) async fn credential_account(
    server: &Server,
    principal: &Principal,
) -> Result<Option<Uuid>> {
    if principal.is_local() {
        // Local trust has no browser credential. Read its registered operator;
        // account reads must not allocate a second local identity.
        return authority_account(server, crate::auth::AccountAuthority::Local).await;
    }
    let Some(account) = principal.account_id() else {
        return Ok(None);
    };
    Ok(account_exists(server, account).await?.then_some(account))
}

pub(crate) async fn authority_account(
    server: &Server,
    authority: crate::auth::AccountAuthority,
) -> Result<Option<Uuid>> {
    match authority {
        crate::auth::AccountAuthority::Account { account } => {
            Ok(account_exists(server, account).await?.then_some(account))
        }
        crate::auth::AccountAuthority::Local if server.auth.is_none() => {
            actor_id(server, app::account(&Principal::local())?).await
        }
        crate::auth::AccountAuthority::Local => Ok(None),
    }
}

pub(crate) async fn account_exists(server: &Server, account: Uuid) -> Result<bool> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let exists = app::query_output(
        cells
            .query::<AccountsExist>(Address::Directory, None, vec![account])
            .await,
    )?;
    match exists.as_slice() {
        [exists] => Ok(*exists),
        _ => Err(Error::CellContract(
            "Account existence lookup returned an invalid result count",
        )),
    }
}

pub(crate) async fn validate_credential_account(
    server: &Server,
    principal: &Principal,
) -> Result<()> {
    // Credentials can survive Directory recovery. Their retained provider
    // claims cannot supply grants for an account absent from current authority.
    // Machine credentials have their own repository/organization owners.
    if principal.account_id().is_some() && credential_account(server, principal).await?.is_none() {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// The username that addresses an account's new personal repositories.
///
/// Returns `None` without a usable username; callers then use the account's
/// derived namespace. Profiles can be renamed, so callers bind the result to
/// the verified account instead of treating the address as ownership proof.
pub(crate) async fn username(server: &Server, account: Uuid) -> Result<Option<String>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let profile = app::query_output(
        cells
            .query::<GetActor>(Address::Directory, None, account)
            .await,
    )?;
    Ok(profile
        .map(|profile| profile.handle)
        .filter(|handle| crate::catalog::valid_account_namespace(handle)))
}

pub(crate) async fn organization_role(
    server: &Server,
    organization: Uuid,
    actor: Uuid,
) -> Result<Option<Role>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    match cells
        .query::<GetOrganization>(Address::Organization(organization), None, Caller { actor })
        .await
    {
        Ok(result) => Ok(result.output.map(|view| view.role)),
        Err(crate::cells::Error::NotInitialized | crate::cells::Error::AccessDenied) => Ok(None),
        Err(error) => Err(Error::Cell(error)),
    }
}

pub(crate) async fn organization_landing(
    server: &Server,
    organization: Uuid,
    actor: Uuid,
) -> Result<Option<Landing>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    match cells
        .query::<GetLanding>(Address::Organization(organization), None, Caller { actor })
        .await
    {
        Ok(result) => Ok(result.output),
        Err(crate::cells::Error::NotInitialized | crate::cells::Error::AccessDenied) => Ok(None),
        Err(error) => Err(Error::Cell(error)),
    }
}

pub(crate) fn organization_access(
    grant: &ActorTeams,
    teams: &[TeamGrant],
    baseline: RepositoryBaseline,
) -> Option<RepositoryAccess> {
    organization_access_with_owner(grant, teams, baseline, RepositoryAccess::Admin)
}

pub(crate) fn organization_access_with_owner(
    grant: &ActorTeams,
    teams: &[TeamGrant],
    baseline: RepositoryBaseline,
    owner_access: RepositoryAccess,
) -> Option<RepositoryAccess> {
    if grant.owner {
        return Some(owner_access);
    }
    let baseline = grant
        .member
        .then(|| baseline.resolve(grant.baseline))
        .flatten();
    teams
        .iter()
        .filter(|team| grant.teams.binary_search(&team.team).is_ok())
        .map(|team| team.access)
        .chain(baseline)
        .max()
}

pub(crate) fn snapshot_organization_access(
    snapshot: &MembershipSnapshot,
    grants: &HashMap<Uuid, ActorTeams>,
    principal: &Principal,
    config: &crate::RepositoryConfig,
    issuer: &str,
) -> Option<RepositoryAccess> {
    if snapshot
        .fork_destination
        .and_then(|id| grants.get(&id))
        .is_some_and(|grant| grant.owner)
    {
        return Some(RepositoryAccess::Admin);
    }
    let source = snapshot.organization.as_ref()?;
    let grant = grants.get(&source.id)?;
    let owner_access = if snapshot.fork_destination.is_some() {
        RepositoryAccess::Read
    } else {
        RepositoryAccess::Admin
    };
    let inherited =
        organization_access_with_owner(grant, &source.teams, snapshot.baseline, owner_access);
    let Some(creator) = &snapshot.fork_creator else {
        return inherited;
    };
    let destination = snapshot.fork_destination.unwrap_or(source.id);
    if !grants.get(&destination).is_some_and(|grant| grant.member)
        || principal.account_authority() != Some(creator.actor.authority)
    {
        return inherited;
    }
    // Evaluate upstream ACLs for the creator without widening a fork-scoped Git
    // credential. Only the resulting Write grant belongs to the fork.
    let upstream = organization_access(grant, &source.teams, creator.source_baseline);
    let mut source_acl = config.clone();
    source_acl.members = creator.source_member.clone().into_iter().collect();
    source_acl.groups = creator.source_groups.clone();
    let can_read_source = principal
        .with_catalog_membership(
            snapshot.repository_id,
            &source_acl,
            issuer,
            upstream,
            snapshot.renamed,
            None,
        )
        .can_read(snapshot.repository_id);
    inherited.max(can_read_source.then_some(RepositoryAccess::Write))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ForkCreatorGrant {
    Durable,
    Group,
}

pub(crate) async fn fork_creator_grant(
    server: &Server,
    creator: &ForkCreatorAccess,
    source: Uuid,
    teams: &[TeamGrant],
    destination: Option<Uuid>,
) -> Result<Option<(Uuid, ForkCreatorGrant)>> {
    let Some(actor) = creator.actor.authority.account() else {
        return Ok(None);
    };
    if !account_exists(server, actor).await? {
        return Ok(None);
    }
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let destination = destination.unwrap_or(source);
    let grant = organization_grant(
        &cells,
        destination,
        actor,
        destination == source && !teams.is_empty(),
    )
    .await?;
    if !grant.member {
        return Ok(None);
    }
    if creator.source_member.is_some() {
        return Ok(Some((actor, ForkCreatorGrant::Durable)));
    }
    let source_grant = if destination == source {
        grant
    } else {
        organization_grant(&cells, source, actor, !teams.is_empty()).await?
    };
    if organization_access(&source_grant, teams, creator.source_baseline).is_some() {
        return Ok(Some((actor, ForkCreatorGrant::Durable)));
    }
    Ok((server
        .auth
        .as_ref()
        .is_some_and(|auth| auth.is_oidc() && auth.issuer() == creator.actor.identity.issuer)
        && !creator.source_groups.is_empty())
    .then_some((actor, ForkCreatorGrant::Group)))
}

pub(crate) async fn organization_grants(
    server: &Server,
    principal: &Principal,
    organizations: HashMap<Uuid, bool>,
) -> Result<HashMap<Uuid, ActorTeams>> {
    if organizations.is_empty() {
        return Ok(HashMap::new());
    }
    let Some(actor) = credential_account(server, principal).await? else {
        return Ok(HashMap::new());
    };
    organization_grants_for_account(server, actor, organizations).await
}

pub(crate) async fn organization_grants_for_account(
    server: &Server,
    actor: Uuid,
    organizations: HashMap<Uuid, bool>,
) -> Result<HashMap<Uuid, ActorTeams>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    futures_util::stream::iter(
        organizations
            .into_iter()
            .map(|(organization, include_teams)| {
                let cells = &cells;
                async move {
                    let grant =
                        organization_grant(cells, organization, actor, include_teams).await?;
                    Ok((organization, grant))
                }
            }),
    )
    .buffer_unordered(8)
    .try_collect()
    .await
}

pub(crate) async fn organization_grant(
    cells: &CellClient,
    organization: Uuid,
    actor: Uuid,
    include_teams: bool,
) -> Result<ActorTeams> {
    match cells
        .query::<RepositoryTeamsForActor>(
            Address::Organization(organization),
            None,
            RepositoryActor {
                actor,
                include_teams,
            },
        )
        .await
    {
        Ok(result) => Ok(result.output),
        Err(crate::cells::Error::NotInitialized | crate::cells::Error::AccessDenied) => {
            Ok(ActorTeams::default())
        }
        Err(error) => Err(Error::Cell(error)),
    }
}

pub(crate) async fn visible_team_names(
    server: &Server,
    principal: &Principal,
    organization: Uuid,
    teams: Vec<Uuid>,
) -> Result<VisibleRepositoryTeams> {
    app::account(principal)?;
    let Some(actor) = credential_account(server, principal).await? else {
        return Ok(VisibleRepositoryTeams::default());
    };
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    app::query_output(
        cells
            .query::<RepositoryTeamNames>(
                Address::Organization(organization),
                None,
                RepositoryTeamQuery { actor, teams },
            )
            .await,
    )
}

pub(crate) async fn organization_members(
    server: &Server,
    organization: Uuid,
    teams: &[TeamGrant],
    baseline: RepositoryBaseline,
    owner_access: RepositoryAccess,
    principal: Option<&Principal>,
) -> Result<Vec<RepositoryMember>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let roster = app::query_output(
        cells
            .query::<RepositoryTeamRoster>(
                Address::Organization(organization),
                None,
                RepositoryRosterQuery {
                    teams: teams.iter().map(|grant| grant.team).collect(),
                    baseline,
                },
            )
            .await,
    )?;
    let mut grants = BTreeMap::new();
    if let Some((access, actors)) = roster.baseline {
        grants.extend(actors.into_iter().map(|actor| (actor, access)));
    }
    for (team, actor) in roster.members {
        let access = teams
            .iter()
            .find(|grant| grant.team == team)
            .ok_or(Error::CellContract(
                "Team roster returned an unrelated team",
            ))?
            .access;
        grants
            .entry(actor)
            .and_modify(|current: &mut RepositoryAccess| *current = (*current).max(access))
            .or_insert(access);
    }
    for owner in roster.owners {
        grants.insert(owner, owner_access);
    }

    let ids: Vec<_> = grants.keys().copied().collect();
    let mut members = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(100) {
        let exists = app::query_output(
            cells
                .query::<AccountsExist>(Address::Directory, None, chunk.to_vec())
                .await,
        )?;
        if exists.len() != chunk.len() || exists.iter().any(|exists| !exists) {
            return Err(Error::CellContract(
                "Organization member is missing a Directory account",
            ));
        }
        let profiles = app::query_output(
            cells
                .query::<LookupProfiles>(Address::Directory, None, chunk.to_vec())
                .await,
        )?;
        if profiles.len() != chunk.len() {
            return Err(Error::CellContract(
                "Organization profile lookup returned an invalid result count",
            ));
        }
        members.extend(
            chunk
                .iter()
                .zip(profiles)
                .map(|(id, profile)| {
                    if profile.as_ref().is_some_and(|profile| profile.id != *id) {
                        return Err(Error::CellContract(
                            "Organization profile lookup returned another account",
                        ));
                    }
                    let name = profile
                        .map(|profile| profile.name)
                        .or_else(|| {
                            principal
                                .filter(|principal| principal.account_id() == Some(*id))
                                .and_then(Principal::identity)
                                .map(|identity| identity.name)
                        })
                        .unwrap_or_else(|| "Organization member".into());
                    Ok(RepositoryMember {
                        account: *id,
                        name,
                        access: grants[id],
                    })
                })
                .collect::<Result<Vec<_>>>()?,
        );
    }
    Ok(members)
}

pub(crate) async fn team_review_plan(
    server: &Server,
    membership: &app::Membership,
    team: Uuid,
    eligibility: Option<&MergeReviewers>,
) -> Result<TeamRecipients> {
    use crate::cells::repository::review_requests::teams::MAX_REVIEW_RECIPIENTS;

    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let roster = app::query_output(
        cells
            .query::<ReviewRoster>(
                Address::Organization(membership.organization.ok_or(Error::NotFound)?),
                None,
                team,
            )
            .await,
    )?;
    if roster.members.len() > MAX_REVIEW_RECIPIENTS {
        return Err(Error::Invalid(
            "Team review requests support up to 256 team members",
        ));
    }
    let automatic = roster.settings.algorithm != Algorithm::Disabled;
    let mut members = Vec::with_capacity(roster.members.len());
    for chunk in roster.members.chunks(100) {
        let identities = app::query_output(
            cells
                .query::<LookupRoutingAccounts>(
                    Address::Directory,
                    None,
                    RoutingLookup {
                        actors: chunk.to_vec(),
                        check_availability: automatic,
                    },
                )
                .await,
        )?;
        if identities.len() != chunk.len() || identities.iter().any(Option::is_none) {
            return Err(Error::CellContract(
                "Team member is missing a Directory account",
            ));
        }
        for (actor, account) in chunk.iter().copied().zip(identities.into_iter().flatten()) {
            if account.account != actor {
                return Err(Error::CellContract(
                    "Routing lookup returned another account",
                ));
            }
            members.push((actor, account.busy));
        }
    }
    let current;
    let eligibility = match eligibility {
        Some(eligibility) => eligibility,
        None => {
            current = membership.merge_reviewers(server).await?;
            &current
        }
    };
    members.retain(|(account, _)| {
        eligibility.contains(crate::auth::ActorAuthority::Account { account: *account })
    });
    if !automatic {
        return Ok(TeamRecipients {
            team,
            recipients: members.into_iter().map(|(account, _)| account).collect(),
            routing: None,
        });
    }
    let mut original = BTreeMap::new();
    for chunk in members.chunks(100) {
        let ids = chunk
            .iter()
            .map(|(account, _)| *account)
            .collect::<Vec<_>>();
        let values = app::query_output(
            cells
                .query::<LookupIdentities>(Address::Directory, None, ids.clone())
                .await,
        )?;
        if values.len() != ids.len() {
            return Err(Error::CellContract(
                "Routing attribution lookup returned an invalid count",
            ));
        }
        for (account, identity) in ids.into_iter().zip(values) {
            original.insert(
                account,
                identity.ok_or(Error::CellContract(
                    "Routing account attribution is missing",
                ))?,
            );
        }
    }
    let options = roster.settings.options;
    let mut count_existing = options.count_existing.then(Vec::new);
    let mut candidates = Vec::new();
    for (actor, busy) in members {
        if let Some(eligible) = &mut count_existing {
            eligible.push(actor);
        }
        if busy || roster.settings.excluded.binary_search(&actor).is_ok() {
            continue;
        }
        let name = membership
            .members
            .iter()
            .find(|member| member.account == actor)
            .map_or_else(
                || "Organization member".into(),
                |member| member.name.clone(),
            );
        let attribution = original.remove(&actor).ok_or(Error::CellContract(
            "Routing account attribution is missing",
        ))?;
        candidates.push(crate::cells::repository::RepositoryActor {
            authority: crate::auth::ActorAuthority::Account { account: actor },
            attribution: RepositoryAuthor {
                issuer: attribution.issuer,
                subject: attribution.subject,
                name,
            },
        });
    }
    Ok(TeamRecipients {
        team,
        recipients: Vec::new(),
        routing: Some(routing::Plan {
            algorithm: roster.settings.algorithm,
            reviewers: roster.settings.reviewers,
            candidates,
            count_existing,
            keep_team: options.keep_team,
            other_workload: BTreeMap::new(),
            other_rotation: BTreeMap::new(),
        }),
    })
}

pub(crate) async fn add_review_history(
    server: &Server,
    repo: &Repository,
    teams: &mut [TeamRecipients],
) {
    let plans: Vec<_> = teams
        .iter_mut()
        .filter_map(|team| {
            team.routing
                .as_mut()
                .filter(|plan| !plan.candidates.is_empty())
                .map(|plan| (team.team, plan))
        })
        .collect();
    if plans.is_empty() {
        return;
    }
    let workload: BTreeSet<_> = plans
        .iter()
        .filter(|(_, plan)| plan.algorithm == Algorithm::FewestOpen)
        .flat_map(|(_, plan)| {
            plan.candidates
                .iter()
                .filter_map(|candidate| candidate.authority.account())
        })
        .collect();
    let subjects_by_team = plans
        .iter()
        .map(|(team, plan)| {
            let subjects = plan
                .candidates
                .iter()
                .filter_map(|candidate| candidate.authority.account())
                .collect();
            (*team, subjects)
        })
        .collect();
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        other_review_history(
            server,
            repo,
            workload.into_iter().collect(),
            subjects_by_team,
        ),
    )
    .await;
    let mut history = match result {
        Ok(Ok(history)) => history,
        other => {
            // Ranking is advisory. A sibling outage must not prevent the PR
            // or team request from committing, or silently bias the choice.
            tracing::warn!(repository = %repo.id, outcome = ?other, "team review assignment history unavailable");
            for (_, plan) in plans {
                plan.candidates.clear();
            }
            return;
        }
    };
    for (team, plan) in plans {
        plan.other_rotation = history.teams.remove(&team).unwrap_or_default();
        if plan.algorithm == Algorithm::FewestOpen {
            for candidate in &plan.candidates {
                if let Some(account) = candidate.authority.account() {
                    if let Some(load) = history.workload.get(&account) {
                        plan.other_workload.insert(account, *load);
                    }
                }
            }
        }
    }
}

async fn other_review_history(
    server: &Server,
    repo: &Repository,
    workload: Vec<Uuid>,
    teams: BTreeMap<Uuid, Vec<Uuid>>,
) -> Result<routing::History> {
    let organization = repo.organization.ok_or(Error::NotFound)?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let catalog = server.catalog().ok_or(Error::NotFound)?;
    let (document, _) = catalog
        .load()
        .await
        .map_err(|error| Error::Membership(Box::new(error)))?;
    let input = routing::HistoryQuery { workload, teams };
    // Catalog ownership scopes the private aggregate. Only the destination
    // repository may turn today's eligible candidates into actual requests.
    futures_util::stream::iter(document.repositories.into_iter().filter_map(|record| {
        (record.id != repo.id
            && record.organization_id() == Some(organization)
            && record.application == RepositoryApplicationState::CellReady)
            .then_some(record.id)
    }))
    .map(|repository| {
        let input = input.clone();
        let cells = &cells;
        async move {
            app::query_output(
                cells
                    .query::<routing::ReadHistory>(Address::Repository(repository), None, input)
                    .await,
            )
        }
    })
    .buffer_unordered(8)
    .try_fold(routing::History::default(), |mut history, sibling| async {
        history.add(sibling);
        Ok(history)
    })
    .await
}
