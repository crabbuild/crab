use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    routing::get,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    app::{self, Error, Result},
    auth::Principal,
    cells::repository::rulesets::{
        BypassActor, Enforcement, GetRulesets, ReplaceRulesets, ReplaceRulesetsInput,
        ReplaceRulesetsOutcome, ReviewDismissalActor, Rulesets,
    },
    repository::settings::{RulesetScope, with_ruleset_lease},
    server::Server,
};

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/api/repos/{owner}/{name}/rulesets", get(read).put(replace))
        .route("/api/repos/{owner}/{name}/rulesets/check", get(check))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    reference: String,
}

async fn check(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(key): Path<(String, String)>,
    Query(Check { reference }): Query<Check>,
) -> Result<Json<Value>> {
    if !(reference.starts_with("refs/heads/") || reference.starts_with("refs/tags/"))
        || crab_git::refname::validate_push_refname(&reference).is_err()
    {
        return Err(Error::Invalid("Choose a full branch or tag reference"));
    }
    let repo = app::repository(&server, &principal, &key)?;
    let policy = crate::repository::settings::load_ref_policy(&server, &repo).await?;
    let default_ref = policy.default_ref(&repo).await?;
    let grant = app::membership(&server, &principal, &repo).await?;
    let teams = policy.organization_teams(&server, &grant).await?;
    let actor = grant
        .bypass_context(repo.id)
        .organization_teams(teams.as_deref());
    let mut matches = Vec::new();
    for (id, rule) in policy.active()?.matches(&reference, &default_ref) {
        // Use receive's actor and inherited identity before removing private grants.
        let bypass = rule.allows_bypass(actor.for_rule(id), false);
        let mut visible = rule.clone();
        visible.bypass_actors.clear();
        if let Some(actors) = &mut visible.review_dismissal {
            actors.clear();
        }
        matches.push(json!({
            "source": id, "ruleset": visible, "can_bypass": bypass,
            "blocks_direct_update": !bypass && (rule.restrict_updates || rule.requires_pull())
        }));
    }
    Ok(Json(json!({
        "reference":reference, "matches":matches,
        "classic_protection":policy.protections.protection(&reference).is_some()
    })))
}

#[derive(Serialize)]
struct Inherited {
    organization: Uuid,
    rulesets: Vec<crate::cells::repository::rulesets::Ruleset>,
}

async fn inherited(
    server: &Server,
    repo: &crate::repository::Repository,
) -> Result<Option<Inherited>> {
    let Some(organization) = repo.organization else {
        return Ok(None);
    };
    let mut inherited = crate::repository::settings::inherited_rulesets(server, repo).await?;
    for rule in &mut inherited.rulesets {
        rule.bypass_actors.clear();
        if let Some(actors) = &mut rule.review_dismissal {
            actors.clear();
        }
    }
    Ok(Some(Inherited {
        organization,
        rulesets: inherited.rulesets,
    }))
}

#[derive(Serialize)]
struct View {
    #[serde(flatten)]
    settings: Rulesets,
    can_manage: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    inherited: Option<Inherited>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bypass_options: Option<BypassOptions>,
}

#[derive(Default, Serialize)]
struct BypassOptions {
    organization_owner: bool,
    teams: Vec<TeamOption>,
}

#[derive(Serialize)]
struct TeamOption {
    id: Uuid,
    name: String,
}

async fn bypass_options(server: &Server, grant: &app::Membership) -> Result<BypassOptions> {
    use crate::cells::{
        Address,
        organization::teams::repository_access::{CodeOwnerTeamQuery, CodeOwnerTeams},
    };
    let Some(organization) = grant.fork_destination.or(grant.organization) else {
        return Ok(BypassOptions::default());
    };
    let teams = if grant.fork_destination.is_some() || grant.teams.is_empty() {
        Vec::new()
    } else {
        let cells = server.cells().ok_or(Error::CellUnavailable)?;
        app::query_output(
            cells
                .query::<CodeOwnerTeams>(
                    Address::Organization(organization),
                    None,
                    CodeOwnerTeamQuery {
                        teams: grant.teams.iter().map(|grant| grant.team).collect(),
                        approvers: Vec::new(),
                    },
                )
                .await,
        )?
        .into_iter()
        .map(|team| TeamOption {
            id: team.id,
            name: team.name,
        })
        .collect()
    };
    Ok(BypassOptions {
        organization_owner: true,
        teams,
    })
}

async fn read(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(key): Path<(String, String)>,
) -> Result<Json<View>> {
    let repo = app::repository(&server, &principal, &key)?;
    let grant = app::membership(&server, &principal, &repo).await?;
    let can_manage = grant.principal.can_admin(repo.id);
    let routed = app::repository_cell(&server, &repo)?;
    let mut settings = app::query_output(
        routed
            .client
            .query::<GetRulesets>(&routed.target, None, ())
            .await,
    )?;
    let bypass_options = if can_manage {
        Some(bypass_options(&server, &grant).await?)
    } else {
        settings
            .rulesets
            .retain(|rule| rule.enforcement == Enforcement::Active);
        for rule in &mut settings.rulesets {
            rule.bypass_actors.clear();
            if let Some(actors) = &mut rule.review_dismissal {
                actors.clear();
            }
        }
        None
    };
    Ok(Json(View {
        settings,
        can_manage,
        inherited: inherited(&server, &repo).await?,
        bypass_options,
    }))
}

async fn replace(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(key): Path<(String, String)>,
    Json(input): Json<ReplaceRulesetsInput>,
) -> Result<Json<View>> {
    let repo = app::repository(&server, &principal, &key)?;
    let grant = app::membership(&server, &principal, &repo).await?;
    if !grant.principal.can_admin(repo.id) {
        return Err(Error::Forbidden);
    }
    if !input.valid() {
        return Err(Error::Invalid(
            "Choose unique ruleset names, valid ref patterns and at least one rule per ruleset",
        ));
    }
    let options = bypass_options(&server, &grant).await?;
    let invalid = input
        .rulesets
        .iter()
        .flat_map(|rule| &rule.bypass_actors)
        .any(|grant| match grant.actor {
            BypassActor::OrganizationOwner => !options.organization_owner,
            BypassActor::Team { id } => !options.teams.iter().any(|team| team.id == id),
            _ => false,
        });
    if invalid {
        return Err(Error::Invalid(
            "Choose a visible team with repository access for ruleset bypass",
        ));
    }
    let dismissers: std::collections::HashSet<_> = input
        .rulesets
        .iter()
        .flat_map(|rule| rule.review_dismissal.iter().flatten())
        .copied()
        .collect();
    if !dismissers.is_empty() {
        let current = app::query_output({
            let routed = app::repository_cell(&server, &repo)?;
            routed
                .client
                .query::<GetRulesets>(&routed.target, None, ())
                .await
        })?;
        let previous: std::collections::HashSet<_> = current
            .rulesets
            .iter()
            .flat_map(|rule| rule.review_dismissal.iter().flatten())
            .copied()
            .collect();
        let new: Vec<_> = dismissers.difference(&previous).collect();
        let roster = if new
            .iter()
            .any(|entry| matches!(entry, ReviewDismissalActor::User { .. }))
        {
            Some(super::members::roster::Roster::load(&server, &principal, &repo).await?)
        } else {
            None
        };
        if new.iter().any(|entry| match entry {
            ReviewDismissalActor::User { id } => roster
                .as_ref()
                .is_none_or(|roster| roster.author(*id).is_none()),
            ReviewDismissalActor::Team { id } => !options.teams.iter().any(|team| team.id == *id),
        }) {
            return Err(Error::Invalid(
                "Choose repository collaborators or visible teams with repository access for review dismissal",
            ));
        }
    }
    let inherited = inherited(&server, &repo).await?;
    let (send, reply) = tokio::sync::oneshot::channel();
    let tracker = server.receives.clone();
    tracker.spawn(async move {
        let server = server.as_ref();
        let repo = repo.as_ref();
        let outcome = with_ruleset_lease(
            server,
            RulesetScope::Repository(repo),
            &server.cancellation,
            |cancel| async move {
                let grant = app::membership(server, &principal, repo).await?;
                if !grant.principal.can_admin(repo.id) {
                    return Err(Error::Forbidden);
                }
                if cancel.is_cancelled() {
                    return Err(Error::MergeBusy);
                }
                let routed = app::repository_cell(server, repo)?;
                app::command_output(
                    routed
                        .client
                        .command::<ReplaceRulesets>(
                            &routed.target,
                            app::mutation_identity()?,
                            input,
                        )
                        .await,
                )
            },
        )
        .await;
        let _ = send.send(outcome);
    });
    match reply.await.map_err(|_| Error::MergeBusy)?? {
        ReplaceRulesetsOutcome::Saved(settings) => Ok(Json(View {
            settings,
            can_manage: true,
            inherited,
            bypass_options: Some(options),
        })),
        ReplaceRulesetsOutcome::Conflict => Err(Error::Conflict),
        ReplaceRulesetsOutcome::Archived => Err(Error::Archived),
    }
}

#[cfg(test)]
#[path = "rulesets_tests.rs"]
mod tests;
