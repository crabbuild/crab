use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use futures_util::{StreamExt, TryStreamExt, stream};
use uuid::Uuid;

use super::Server;
use crate::{
    RepositoryGroup,
    app::{self, Error, Result},
    catalog::MembershipSnapshot,
    cells::{
        self, Address, CellClient,
        directory::{
            IdentityKey, LookupIdentities, LookupProfiles,
            notifications::{
                Access, Deliver, Delivery, HandlesAt, MAX_RECIPIENTS, Notice, NoticeTarget, Reason,
                Recipient, ReleaseKind, ResolveHandlesAt,
            },
        },
        organization::teams::{MentionMembers, MentionMembersInput, MentionRoster, Page},
        repository::collaboration::{
            mention_settings::{self, Settings},
            mentions::{
                Acknowledge, Enroll, Enrollment, Event, EventKey, FollowSource, Mention, Pending,
            },
            watches,
        },
    },
    repository::{Repository, access},
};

mod grants;
use grants::{DeliveryScope, fork_creator_delivery, recipient_eligible};
pub(super) use grants::{current_grants, recipient_has_grant};

const SWEEP_INTERVAL: Duration = Duration::from_secs(2);
const SWEEP_BATCH: usize = 16;

async fn raw_handles(client: &CellClient, event: &Event) -> Result<BTreeMap<String, Uuid>> {
    let names: Vec<_> = event
        .current
        .iter()
        .chain(&event.previous)
        .filter_map(|mention| match mention {
            Mention::Handle(handle) => Some(handle.clone()),
            _ => None,
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if names.is_empty() {
        return Ok(BTreeMap::new());
    }
    let result = app::query_output(
        client
            .query::<ResolveHandlesAt>(
                Address::Directory,
                None,
                HandlesAt {
                    names: names.clone(),
                    before_ms: event.created_at_ms,
                },
            )
            .await,
    )?;
    if names.len() != result.len() {
        return Err(Error::CellContract(
            "Notification handle lookup returned an invalid count",
        ));
    }
    Ok(names
        .into_iter()
        .zip(result)
        .filter_map(|(name, id)| Some((name, id?)))
        .collect())
}

type TeamKey = (Uuid, Uuid);

async fn team_members(
    client: &CellClient,
    event: &Event,
    settings: &Settings,
    sender: Option<Uuid>,
    candidates: Option<&[Uuid]>,
) -> Result<BTreeMap<TeamKey, Vec<Uuid>>> {
    let Some(sender) = sender else {
        return Ok(BTreeMap::new());
    };
    let teams: BTreeSet<_> = event
        .current
        .iter()
        .chain(&event.previous)
        .filter_map(|mention| {
            let Mention::Team { organization, team } = mention else {
                return None;
            };
            // An association removed between commit and processing cannot deliver
            // an old queued mention to a team no longer mentionable in this repo.
            (settings.organization == Some(*organization)
                && settings.teams.iter().any(|alias| alias.id == *team))
            .then_some((*organization, *team))
        })
        .collect();
    let mut result = BTreeMap::new();
    'teams: for (organization, team) in teams {
        let mut members = Vec::new();
        let mut batches = candidates.unwrap_or_default().chunks(100);
        let mut cursor = None;
        loop {
            let roster = if candidates.is_some() {
                let Some(batch) = batches.next() else { break };
                MentionRoster::Candidates(batch.to_vec())
            } else {
                MentionRoster::Page(cursor.take())
            };
            match client
                .query::<MentionMembers>(
                    Address::Organization(organization),
                    None,
                    MentionMembersInput {
                        actor: sender,
                        team,
                        roster,
                    },
                )
                .await
            {
                Ok(found) => match found.output {
                    Page::Changed => return Err(Error::PageChanged),
                    Page::Page { items, next, .. } => {
                        members.extend(items);
                        if candidates.is_none() && next.is_none() {
                            break;
                        }
                        cursor = next;
                    }
                },
                Err(cells::Error::AccessDenied | cells::Error::NotInitialized) => continue 'teams,
                Err(error) => return Err(Error::Cell(error)),
            }
        }
        result.insert((organization, team), members);
    }
    Ok(result)
}

fn expand(
    mentions: &[Mention],
    handles: &BTreeMap<String, Uuid>,
    teams: &BTreeMap<TeamKey, Vec<Uuid>>,
) -> BTreeMap<Uuid, Reason> {
    let mut expanded = BTreeMap::new();
    for mention in mentions {
        match mention {
            Mention::Actor(id) => {
                expanded.insert(*id, Reason::Mention);
            }
            Mention::Handle(handle) => {
                if let Some(id) = handles.get(handle) {
                    expanded.insert(*id, Reason::Mention);
                }
            }
            Mention::Team { organization, team } => {
                if let Some(actors) = teams.get(&(*organization, *team)) {
                    for actor in actors {
                        expanded.entry(*actor).or_insert(Reason::TeamMention);
                    }
                }
            }
        }
    }
    expanded
}

async fn publish(
    server: &Server,
    client: &CellClient,
    grants: &MembershipSnapshot,
    notice: &Notice,
    recipients: Vec<Recipient>,
) -> Result<()> {
    if recipients.is_empty() {
        return Ok(());
    }
    if !server.preparation.ready() {
        return Err(Error::PageChanged);
    }
    let mut current = Vec::with_capacity(recipients.len());
    for recipient in recipients {
        if recipient_eligible(server, grants, recipient.actor).await? {
            current.push(recipient);
        }
    }
    if current.is_empty() {
        return Ok(());
    }
    let recipients = current;
    // Directory deduplicates the event per account before acknowledging it.
    app::command_output(
        client
            .command::<Deliver>(
                Address::Directory,
                app::mutation_identity()?,
                Delivery {
                    notice: notice.clone(),
                    recipients,
                    email: server.email.is_some(),
                },
            )
            .await,
    )?;
    Ok(())
}

async fn watched_recipients(
    client: &CellClient,
    scope: &DeliveryScope,
    candidates: Vec<Uuid>,
    reason: Reason,
) -> Result<Vec<Recipient>> {
    let identities = app::query_output(
        client
            .query::<LookupIdentities>(Address::Directory, None, candidates.clone())
            .await,
    )?;
    if identities.len() != candidates.len() {
        return Err(Error::CellContract(
            "Notification group provenance lookup returned an invalid count",
        ));
    }
    Ok(candidates
        .into_iter()
        .zip(identities)
        .filter_map(|(actor, identity)| {
            let access = scope.access(actor, identity.as_ref())?;
            Some(Recipient {
                actor,
                reason,
                access,
            })
        })
        .collect())
}

enum Progress {
    Ready(Option<Uuid>),
    WaitingForFollow,
}

async fn enroll(
    server: &Server,
    repo: &Repository,
    client: &CellClient,
    scope: &DeliveryScope,
    source: FollowSource,
    candidates: Vec<(Recipient, Option<IdentityKey>)>,
) -> Result<()> {
    let Some(auth) = server.auth.as_ref() else {
        return Ok(());
    };
    // Group notices can be queued for offline readers. A durable follow
    // requires current signed access evidence for those same accounts.
    let enrolled: Vec<Option<Uuid>> = stream::iter(candidates)
        .map(|(candidate, identity)| async move {
            if !recipient_eligible(server, &scope.grants, candidate.actor).await? {
                return Ok(None);
            }
            if candidate.access == Access::Direct
                || if let Some(identity) = identity.as_ref() {
                    auth.mention_group(&identity.subject, scope.group_grants(identity))
                        .await?
                        .is_some_and(|proof| proof.account_id() == candidate.actor)
                } else {
                    false
                }
            {
                Ok::<_, Error>(Some(candidate.actor))
            } else {
                Ok(None)
            }
        })
        .buffer_unordered(6)
        .try_collect()
        .await?;
    let recipients: Vec<_> = enrolled.into_iter().flatten().collect();
    if !server.preparation.ready() {
        return Err(Error::PageChanged);
    }
    if !recipients.is_empty() && scope.current(server, repo).await? {
        app::command_output(
            client
                .command::<Enroll>(
                    Address::Repository(repo.id),
                    app::mutation_identity()?,
                    Enrollment { source, recipients },
                )
                .await,
        )?;
    }
    Ok(())
}

async fn deliver(
    server: &Server,
    repo: &Repository,
    client: &CellClient,
    scope: &DeliveryScope,
    settings: &Settings,
    event: &Event,
) -> Result<Progress> {
    let mut notice = Notice {
        id: event.id,
        repository: repo.id,
        target: event.target.into(),
        created_at_ms: event.created_at_ms,
        sender: event.actor.name.clone(),
    };
    if let Some(watch) = event.watch {
        let Some(page) = app::query_output(
            client
                .query::<watches::ListWatchers>(
                    Address::Repository(repo.id),
                    None,
                    watches::Query {
                        subject: event.target.subject(),
                        activity: event.version,
                        before: watch.before,
                    },
                )
                .await,
        )?
        else {
            return Ok(Progress::WaitingForFollow);
        };
        let candidates: Vec<_> = page.recipients.into_iter().collect();
        if !candidates.is_empty() && scope.current(server, repo).await? {
            publish(
                server,
                client,
                &scope.grants,
                &notice,
                watched_recipients(client, scope, candidates, Reason::Subscribed).await?,
            )
            .await?;
        }
        return Ok(Progress::Ready(page.next));
    }
    let sender = event.authority.account();
    let origin = if let Some(id) = event.transfer_origin {
        let Some(origin) = server.repositories.by_id(id) else {
            return Ok(Progress::Ready(None));
        };
        let Some(grants) = current_grants(server, &origin).await? else {
            return Ok(Progress::Ready(None));
        };
        let profiles = app::query_output(
            client
                .query::<LookupProfiles>(Address::Directory, None, sender.into_iter().collect())
                .await,
        )?;
        if profiles.len() != usize::from(sender.is_some()) {
            return Err(Error::CellContract(
                "Transfer sender lookup returned an invalid count",
            ));
        }
        if let Some(Some(profile)) = profiles.first() {
            notice.sender.clone_from(&profile.name);
        }
        let crate::cells::repository::collaboration::Target::Issue { number } = event.target else {
            return Err(Error::CellContract("Transfer notice must target an issue"));
        };
        notice.target = NoticeTarget::IssueTransfer { origin: id, number };
        Some((origin, grants))
    } else {
        None
    };
    let recipients: BTreeMap<_, _> = if !event.assignees.is_empty() {
        event
            .assignees
            .iter()
            .copied()
            .filter(|id| Some(*id) != sender)
            .map(|id| (id, Reason::Assigned))
            .collect()
    } else if event.reviewers.is_empty() {
        let handles = raw_handles(client, event).await?;
        let candidates: Vec<_> = scope
            .direct
            .iter()
            .copied()
            .chain(scope.creator.iter().map(|creator| creator.actor))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let origin_settings = if event
            .current
            .iter()
            .any(|mention| matches!(mention, Mention::Team { .. }))
            && let Some((origin, _)) = &origin
        {
            Some(app::query_output(
                client
                    .query::<mention_settings::Get>(Address::Repository(origin.id), None, ())
                    .await,
            )?)
        } else {
            None
        };
        let teams = team_members(
            client,
            event,
            origin_settings.as_ref().unwrap_or(settings),
            sender,
            scope.groups.is_empty().then_some(candidates.as_slice()),
        )
        .await?;
        let previous = expand(&event.previous, &handles, &teams);
        let mut recipients = expand(&event.current, &handles, &teams);
        recipients.retain(|actor, _| Some(*actor) != sender && !previous.contains_key(actor));
        recipients
    } else {
        event
            .reviewers
            .iter()
            .copied()
            .filter(|id| Some(*id) != sender)
            .map(|id| (id, Reason::ReviewRequested))
            .collect()
    };
    if recipients.is_empty() || !scope.current(server, repo).await? {
        return Ok(Progress::Ready(None));
    }
    let recipients: Vec<_> = recipients.into_iter().collect();
    for batch in recipients.chunks(MAX_RECIPIENTS) {
        let identities = app::query_output(
            client
                .query::<LookupIdentities>(
                    Address::Directory,
                    None,
                    batch.iter().map(|(actor, _)| *actor).collect(),
                )
                .await,
        )?;
        if identities.len() != batch.len() {
            return Err(Error::CellContract(
                "Notification recipient lookup returned an invalid count",
            ));
        }
        let mut candidates = Vec::new();
        let mut qualified = Vec::new();
        for (&(actor, reason), identity) in batch.iter().zip(identities) {
            if let Some(access) = scope.access(actor, identity.as_ref()) {
                candidates.push(Recipient {
                    actor,
                    reason: if origin.is_some() {
                        Reason::IssueTransferred
                    } else {
                        reason
                    },
                    access,
                });
                qualified.push((actor, identity));
            }
        }
        if candidates.is_empty() {
            continue;
        }
        let unmuted = app::query_output(
            client
                .query::<watches::Unmuted>(
                    Address::Repository(repo.id),
                    None,
                    qualified.iter().map(|(actor, _)| *actor).collect(),
                )
                .await,
        )?;
        if unmuted.len() != candidates.len() {
            return Err(Error::CellContract(
                "Notification preference lookup returned an invalid count",
            ));
        }
        let mut recipients: Vec<_> = candidates
            .into_iter()
            .zip(qualified.into_iter().map(|(_, identity)| identity))
            .zip(unmuted)
            .filter_map(|(candidate, enabled)| enabled.then_some(candidate))
            .collect();
        if let Some((origin, origin_grants)) = &origin {
            let Some(destination_grants) = current_grants(server, repo).await? else {
                return Ok(Progress::Ready(None));
            };
            if destination_grants.revision != scope.revision {
                return Err(Error::PageChanged);
            }
            let checked: Vec<_> = stream::iter(recipients)
                .map(|(recipient, identity)| {
                    let destination_grants = &destination_grants;
                    async move {
                        let allowed = recipient_has_grant(
                            server,
                            origin_grants,
                            recipient.actor,
                            identity.as_ref(),
                        )
                        .await?
                            && recipient_has_grant(
                                server,
                                destination_grants,
                                recipient.actor,
                                identity.as_ref(),
                            )
                            .await?;
                        Ok::<_, Error>(allowed.then_some((recipient, identity)))
                    }
                })
                .buffer_unordered(6)
                .try_collect()
                .await?;
            recipients = checked.into_iter().flatten().collect();
            let Some(fresh) = current_grants(server, origin).await? else {
                return Ok(Progress::Ready(None));
            };
            if fresh.revision != origin_grants.revision || !scope.current(server, repo).await? {
                return Err(Error::PageChanged);
            }
        }
        if scope.creator.as_ref().is_some_and(|creator| {
            recipients
                .iter()
                .any(|(recipient, _)| recipient.actor == creator.actor)
        }) && !scope.current(server, repo).await?
        {
            return Ok(Progress::Ready(None));
        }
        publish(
            server,
            client,
            &scope.grants,
            &notice,
            recipients.iter().map(|(recipient, _)| *recipient).collect(),
        )
        .await?;
        if let Some(source) = event.follow {
            enroll(server, repo, client, scope, source, recipients).await?;
        }
    }
    Ok(Progress::Ready(None))
}

async fn deliver_release(
    server: &Server,
    repo: &Repository,
    client: &CellClient,
    scope: Option<&DeliveryScope>,
    event: watches::ReleaseEvent,
) -> Result<()> {
    let cursor = event.cursor();
    let mut next = None;
    if let Some(scope) = scope {
        let Some(page) = app::query_output(
            client
                .query::<watches::ReleaseWatchers>(Address::Repository(repo.id), None, cursor)
                .await,
        )?
        else {
            return Ok(());
        };
        let candidates: Vec<_> = page.recipients.into_iter().collect();
        if !candidates.is_empty() && scope.current(server, repo).await? {
            let notice = Notice {
                id: event.id,
                repository: repo.id,
                target: NoticeTarget::Release {
                    kind: ReleaseKind::Release,
                    number: event.number,
                },
                created_at_ms: event.published_at_ms,
                sender: event.publisher.name,
            };
            publish(
                server,
                client,
                &scope.grants,
                &notice,
                watched_recipients(client, scope, candidates, Reason::Release).await?,
            )
            .await?;
        }
        next = page.next;
    }
    if !server.preparation.ready() {
        return Ok(());
    }
    app::command_output(
        client
            .command::<watches::AcknowledgeRelease>(
                Address::Repository(repo.id),
                app::mutation_identity()?,
                watches::AcknowledgeReleaseInput { cursor, next },
            )
            .await,
    )
}

pub(crate) async fn drain_repository(server: &Server, repo: &Repository) -> Result<()> {
    if !server.preparation.ready() {
        return Ok(());
    }
    let cell = app::repository_cell(server, repo)?;
    let events = app::query_output(cell.client.query::<Pending>(&cell.target, None, ()).await)?;
    if events.discussions.is_empty() && events.releases.is_empty() {
        return Ok(());
    }
    let grants = current_grants(server, repo).await?;
    let roster = match (server.auth.as_ref(), grants.as_ref()) {
        (Some(auth), Some(snapshot)) => {
            let mut members = snapshot.members.clone();
            if let Some(access) = &snapshot.organization {
                members.extend(
                    crate::repository::access::organization_members(
                        server,
                        access.id,
                        &access.teams,
                        snapshot.baseline,
                        if snapshot.fork_destination.is_some() {
                            crate::RepositoryAccess::Read
                        } else {
                            crate::RepositoryAccess::Admin
                        },
                        None,
                    )
                    .await?,
                );
            }
            if let Some(destination) = snapshot.fork_destination {
                members.extend(
                    crate::repository::access::organization_members(
                        server,
                        destination,
                        &[],
                        crate::catalog::RepositoryBaseline::None,
                        crate::RepositoryAccess::Admin,
                        None,
                    )
                    .await?,
                );
            }
            let ids: BTreeSet<_> = members.into_iter().map(|member| member.account).collect();
            let creator = fork_creator_delivery(server, snapshot).await?;
            // Group candidates are only visible when the inbox principal has a
            // current verified repository grant. No background session is used.
            Some(DeliveryScope {
                grants: snapshot.clone(),
                issuer: auth.issuer().to_owned(),
                direct: ids,
                revision: snapshot.revision,
                groups: if auth.is_oidc() {
                    snapshot.groups.clone()
                } else {
                    Vec::new()
                },
                creator,
            })
        }
        _ => None,
    };
    // A retry in one outbox must not prevent the other from advancing.
    let releases = async {
        for event in events.releases {
            deliver_release(server, repo, &cell.client, roster.as_ref(), event).await?;
        }
        Ok::<(), Error>(())
    };
    let discussions = async {
        if events.discussions.is_empty() {
            return Ok(());
        }
        let settings = app::query_output(
            cell.client
                .query::<mention_settings::Get>(&cell.target, None, ())
                .await,
        )?;
        for event in events.discussions {
            // Public watchers need no member roster entry. Skipping an empty
            // roster would acknowledge their event without delivering it.
            let progress = if let Some(scope) = &roster
                && (scope.grants.visibility.is_public()
                    || !scope.direct.is_empty()
                    || !scope.groups.is_empty()
                    || scope.creator.is_some())
            {
                deliver(server, repo, &cell.client, scope, &settings, &event).await?
            } else {
                Progress::Ready(None)
            };
            let Progress::Ready(next) = progress else {
                continue;
            };
            if !server.preparation.ready() {
                return Ok(());
            }
            app::command_output(
                cell.client
                    .command::<Acknowledge>(
                        &cell.target,
                        app::mutation_identity()?,
                        EventKey {
                            id: event.id,
                            created_at_ms: event.created_at_ms,
                            watch: event.watch,
                            next,
                            follow: event.follow,
                        },
                    )
                    .await,
            )?;
        }
        Ok(())
    };
    let (releases, discussions) = tokio::join!(releases, discussions);
    releases?;
    discussions
}

pub(super) async fn sweep(server: Arc<Server>) {
    let mut cursor = 0;
    loop {
        tokio::select! {
            () = server.cancellation.cancelled() => return,
            () = tokio::time::sleep(SWEEP_INTERVAL) => {}
        }
        let repositories = server.repositories.values();
        if repositories.is_empty() || server.cells().is_none() {
            continue;
        }
        let count = repositories.len().min(SWEEP_BATCH);
        for offset in 0..count {
            let repo = &repositories[(cursor + offset) % repositories.len()];
            tokio::select! {
                () = server.cancellation.cancelled() => return,
                result = drain_repository(&server, repo) => {
                    if let Err(error) = result {
                        tracing::warn!(repository_id = %repo.id, %error, "notification delivery will be retried");
                    }
                }
            }
        }
        cursor = (cursor + count) % repositories.len();
    }
}
#[cfg(test)]
mod tests;
