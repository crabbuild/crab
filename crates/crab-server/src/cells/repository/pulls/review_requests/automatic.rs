use std::collections::BTreeSet;

use uuid::Uuid;

use super::*;
use crate::cells::{Error, Result};

pub(crate) const MAX_RECIPIENTS: usize = 1_024;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    pub people: Vec<RepositoryActor>,
    pub teams: Vec<TeamRecipients>,
}

impl Plan {
    pub(crate) fn is_empty(&self) -> bool {
        self.people.is_empty() && self.teams.is_empty()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct TeamRecipients {
    pub team: Uuid,
    pub recipients: Vec<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing: Option<routing::Plan>,
}

pub(in crate::cells::repository::pulls) fn apply(
    context: &Transaction<'_>,
    pull: &PullRecord,
    actor: &RepositoryActor,
    plan: Plan,
) -> Result<()> {
    if plan.is_empty() {
        return Ok(());
    }
    if plan.people.len() > MAX_RECIPIENTS || plan.teams.len() > crate::catalog::MAX_TEAM_GRANTS {
        return Err(Error::Invalid(
            "automatic code owner requests exceed the request limit",
        ));
    }
    let mut notified = BTreeSet::new();
    let mut requested = false;
    let now = pull.updated_at_ms;
    super::super::super::search::index::ensure_ready(context)?;
    for reviewer in plan.people {
        actors::validate(&reviewer)?;
        let account = reviewer
            .authority
            .account()
            .ok_or(Error::Invalid("Code owner reviewers must be accounts"))?;
        if same_author(&reviewer, &pull.author)
            || load_owner(context, pull.number, &reviewer)?.is_some()
        {
            continue;
        }
        notified.insert(account);
        project(
            context,
            pull.number,
            &Request {
                id: blake3::Hash::from_bytes(actors::identity(reviewer.authority)?)
                    .to_hex()
                    .to_string(),
                reviewer,
                requested_by: actor.clone(),
                code_owner: true,
                state: State::Requested,
                requested_at: now,
                updated_at: now,
            },
        )?;
        requested = true;
    }
    if !plan.teams.is_empty() {
        let mut current = teams::load_teams(context, pull.number)?;
        let before = current.len();
        for team in plan.teams {
            if team.team.is_nil() || team.recipients.len() > teams::MAX_REVIEW_RECIPIENTS {
                return Err(Error::Invalid("invalid automatic team review request"));
            }
            let key = teams::requested_key(pull.number, team.team);
            if current.iter().any(|item| item.team == team.team)
                || context.document::<bool>(&key)?.is_some()
            {
                continue;
            }
            if current.len() >= crate::catalog::MAX_TEAM_GRANTS {
                return Err(Error::Invalid(
                    "pull requests support up to 100 team review requests",
                ));
            }
            context.put_document(&key, &true)?;
            current.push(teams::TeamRequest {
                team: team.team,
                state: State::Requested,
                code_owner: true,
            });
            // The team stays attached to its CODEOWNERS request. Individual
            // assignment and delivery do not change who can satisfy the rule.
            let recipients = match team.routing {
                Some(plan) => routing::assign(context, pull, actor, team.team, plan, true)?,
                None => team.recipients,
            };
            notified.extend(recipients);
        }
        if current.len() != before {
            context.put_document(&teams::key(pull.number), &current)?;
            requested = true;
        }
    }
    if !requested {
        return Ok(());
    }
    if let Some(account) = actor.authority.account() {
        notified.remove(&account);
    }
    if let Some(account) = pull.author.authority.account() {
        notified.remove(&account);
    }
    if notified.len() > MAX_RECIPIENTS {
        return Err(Error::Invalid(
            "automatic code owner requests exceed the recipient limit",
        ));
    }
    let event = activity::append(
        context,
        Target::Pull {
            number: pull.number,
        },
        actor,
        Action::CodeOwnerReviewsRequested,
    )?;
    super::super::super::collaboration::mentions::review_requested(context, &event, notified)
}
