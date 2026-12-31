use crate::cells::repository::search::completion::{CompleteSearch, CompletionInput, Suggestions};
use crate::{
    app::{self, Result},
    auth::Principal,
    server::Server,
};
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    middleware,
    routing::get,
};
use std::sync::Arc;
mod assignees;
mod authors;
mod composer;
mod heads;
pub(super) mod issue_types;
mod people;
pub(super) mod review_teams;
mod reviews;
mod team_mentions;

pub(super) async fn resolve_people(
    server: &Server,
    principal: &Principal,
    repo: &crate::repository::Repository,
    input: &mut crate::cells::repository::SearchInput,
) -> Result<Option<review_teams::Bound>> {
    bind_people(server, principal, input).await?;
    bind_repository(server, principal, repo, input).await
}

pub(super) async fn bind_people(
    server: &Server,
    principal: &Principal,
    input: &mut crate::cells::repository::SearchInput,
) -> Result<()> {
    people::resolve(server, principal, input).await?;
    assignees::resolve(server, principal, input).await
}

pub(super) async fn bind_repository(
    server: &Server,
    principal: &Principal,
    repo: &crate::repository::Repository,
    input: &mut crate::cells::repository::SearchInput,
) -> Result<Option<review_teams::Bound>> {
    use crate::cells::repository::search::Query;
    input.public_reader = principal.is_public_reader(repo.id);
    let query = Query::parse(input.query.as_deref()).map_err(app::Error::Invalid)?;
    if query.needs_pull_heads() {
        if input.public_reader {
            return Err(app::Error::Invalid(
                "Review and check filters require repository access",
            ));
        }
        let default_ref = heads::bind(server, repo, input).await?;
        if query.needs_review_source() {
            reviews::bind_policy(server, principal, repo, input, default_ref).await?;
        }
    }
    review_teams::bind(server, principal, repo, input).await
}

pub(super) fn routes(server: Arc<Server>) -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/discussion-search/mentions",
            get(composer::mentions),
        )
        .route(
            "/api/repos/{owner}/{name}/discussion-search/team-mentions",
            get(team_mentions::complete),
        )
        .route(
            "/api/repos/{owner}/{name}/mention-settings",
            get(team_mentions::get_settings).put(team_mentions::put_settings),
        )
        .route(
            "/api/repos/{owner}/{name}/discussion-search/references",
            get(composer::references),
        )
        .route(
            "/api/discussion-references/{repository_id}/{kind}/{number}",
            get(composer::open_reference),
        )
        .route(
            "/api/repos/{owner}/{name}/discussion-search/labels",
            get(labels),
        )
        .route(
            "/api/repos/{owner}/{name}/discussion-search/milestones",
            get(milestones),
        )
        .route(
            "/api/repos/{owner}/{name}/discussion-search/issue-types",
            get(issue_types::options),
        )
        .route(
            "/api/repos/{owner}/{name}/discussion-search/authors",
            get(authors::options),
        )
        .route(
            "/api/repos/{owner}/{name}/discussion-search/assignees",
            get(assignees::options),
        )
        .route(
            "/api/repos/{owner}/{name}/discussion-search/reviews",
            get(reviews::menu),
        )
        .route("/api/repos/{owner}/{name}/discussion-search", get(complete))
        .route_layer(middleware::from_fn_with_state(server, app::admit))
}

async fn complete(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(key): Path<(String, String)>,
    Query(input): Query<CompletionInput>,
) -> Result<Json<Suggestions>> {
    let repo = app::repository(&server, &principal, &key)?;
    // Public input errors should be 400s; native ingress validates again
    // because peer callers cross a separate trust boundary.
    input.validate().map_err(app::Error::Invalid)?;
    let routed = app::repository_cell(&server, &repo)?;
    let prefix = crate::cells::repository::search::completion::person_prefix(&input)
        .map_err(app::Error::Invalid)?;
    let mut result = app::query_output(
        routed
            .client
            .query::<CompleteSearch>(
                &routed.target,
                None,
                CompletionInput {
                    query: input.query.clone(),
                    cursor: input.cursor,
                },
            )
            .await,
    )?;
    if let Some((qualifier, prefix)) =
        prefix.filter(|(_, prefix)| crate::cells::directory::validate_handle_prefix(prefix).is_ok())
    {
        let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
        let handles = app::query_output(
            cells
                .query::<crate::cells::directory::CompleteHandles>(
                    crate::cells::Address::Directory,
                    None,
                    prefix,
                )
                .await,
        )?;
        crate::cells::repository::search::completion::append_qualified_values(
            &input,
            &mut result,
            &qualifier,
            handles
                .items
                .into_iter()
                .map(|actor| (actor.handle, actor.name)),
        )
        .map_err(app::Error::Invalid)?;
    }
    if let Some(prefix) = crate::cells::repository::search::completion::team_prefix(&input)
        .map_err(app::Error::Invalid)?
    {
        review_teams::complete(&server, &principal, &repo, &input, &mut result, &prefix).await?;
    }
    issue_types::complete(&server, &repo, &input, &mut result).await?;
    // Recheck the durable grant after the awaited read: the materialized
    // repository may still contain a member whose access has been revoked.
    let access = app::membership(&server, &principal, &repo).await?;
    if access.principal.is_public_reader(repo.id) {
        result.items.retain(|item| {
            !matches!(
                item.value.trim_start_matches('-'),
                "is:queued"
                    | "parent-issue:"
                    | "descendant-of:"
                    | "has:sub-issue"
                    | "has:parent-issue"
                    | "no:parent-issue"
                    | "is:blocked"
                    | "is:blocking"
                    | "is:ready"
            )
        });
    }
    Ok(Json(result))
}

async fn milestones(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(key): Path<(String, String)>,
    Query(input): Query<crate::cells::repository::search::milestones::OptionInput>,
) -> Result<Json<crate::cells::repository::search::milestones::Options>> {
    use crate::cells::repository::search::milestones::MilestoneOptions;
    let repo = app::repository(&server, &principal, &key)?;
    input.validate().map_err(app::Error::Invalid)?;
    let cell = app::repository_cell(&server, &repo)?;
    let result = app::query_output(
        cell.client
            .query::<MilestoneOptions>(&cell.target, None, input)
            .await,
    )?;
    app::membership(&server, &principal, &repo).await?;
    Ok(Json(result))
}

async fn labels(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(key): Path<(String, String)>,
    Query(input): Query<crate::cells::repository::search::labels::OptionInput>,
) -> Result<Json<crate::cells::repository::search::labels::Options>> {
    use crate::cells::repository::search::labels::LabelOptions;
    let repo = app::repository(&server, &principal, &key)?;
    input.validate().map_err(app::Error::Invalid)?;
    let cell = app::repository_cell(&server, &repo)?;
    let result = app::query_output(
        cell.client
            .query::<LabelOptions>(cell.target, None, input)
            .await,
    )?;
    app::membership(&server, &principal, &repo).await?;
    Ok(Json(result))
}

#[cfg(test)]
mod tests;

#[derive(Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct ListParameters {
    pub before: Option<String>,
    pub limit: Option<u8>,
    pub q: Option<String>,
    pub sort: Option<crate::cells::repository::search::index::Sort>,
    pub direction: Option<crate::cells::repository::search::index::Direction>,
}

impl ListParameters {
    pub(super) fn input(
        &self,
        default_query: &str,
    ) -> Result<crate::cells::repository::SearchInput> {
        let input = crate::cells::repository::SearchInput {
            before: self.before.clone(),
            limit: self.limit.unwrap_or(30),
            query: app::search_query(self.q.as_deref().or(Some(default_query)))?,
            sort: self.sort.unwrap_or_default(),
            direction: self.direction.unwrap_or_default(),
            ..Default::default()
        };
        input.validate().map_err(app::Error::Invalid)?;
        Ok(input)
    }
}
