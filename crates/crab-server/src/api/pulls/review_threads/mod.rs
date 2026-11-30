use crate::cells::repository::RepositoryActor;
use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State, rejection::JsonRejection},
    http::StatusCode,
    response::IntoResponse,
    routing::get,
};
use crab_remote_git::{GitPath, RemoteGitRepository};
use serde::Deserialize;
use serde_json::{Value, json};

mod pending;
mod replies;
pub(super) mod storage;
mod suggestions;
pub(crate) use suggestions::authorize_suggestion_publication;

use super::{current_branches, git::PullGit, storage as pull_storage};
use crate::{
    api::{self, reactions},
    app::{self, Error, Result},
    auth::Principal,
    cells::repository::collaboration::Target,
    cells::repository::{
        CreatePullReviewThreadInput, GetReviewNavigation, PullReviewThreadListInput,
        PullReviewThreadSide, ReviewNavigationInput,
    },
    repository::Repository,
    server::Server,
};

const MAX_NUMBER: u64 = 9_007_199_254_740_991;
const MAX_LINE_RANGE: u64 = 200;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/pulls/{number}/threads",
            get(list).post(create),
        )
        .route(
            "/api/repos/{owner}/{name}/pulls/{number}/threads/{thread}",
            get(detail).patch(edit),
        )
        .route(
            "/api/repos/{owner}/{name}/pulls/{number}/threads/navigation",
            get(navigation),
        )
        .merge(replies::routes())
        .merge(pending::routes())
        .route(
            "/api/repos/{owner}/{name}/pulls/{number}/suggestions",
            axum::routing::post(suggestions::apply),
        )
        .route(
            "/api/repos/{owner}/{name}/upstream-pulls/{number}/suggestions",
            axum::routing::post(suggestions::apply_to_fork),
        )
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ListParameters {
    before: Option<u64>,
    limit: Option<usize>,
    path_hex: Option<String>,
    resolved: Option<bool>,
    outdated: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NavigationParameters {
    around: Option<u64>,
}

impl ListParameters {
    fn limit(&self) -> Result<u8> {
        let limit = self.limit.unwrap_or(30);
        if !(1..=50).contains(&limit)
            || self
                .before
                .is_some_and(|value| value == 0 || value > MAX_NUMBER)
        {
            return Err(Error::Invalid("Invalid review thread page"));
        }
        u8::try_from(limit).map_err(|_| Error::Invalid("Invalid review thread page"))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewThread {
    request_id: String,
    body: String,
    suggested_text: Option<String>,
    base_oid: String,
    head_oid: String,
    path_hex: String,
    side: PullReviewThreadSide,
    start_line: u64,
    end_line: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ThreadEdit {
    version: u64,
    body: Option<String>,
    suggested_text: Option<Option<String>>,
    resolved: Option<bool>,
}

struct Comparison {
    base_oid: String,
    head_oid: String,
    repository: Option<RemoteGitRepository>,
    live: bool,
}

async fn load_pull(
    server: &Server,
    repo: &Repository,
    number: u64,
) -> Result<pull_storage::PullRequest> {
    pull_storage::pull(server, repo, number)
        .await?
        .ok_or(Error::NotFound)
}

async fn comparison(
    server: &Server,
    principal: &Principal,
    repo: &Repository,
    pull: &pull_storage::PullRequest,
) -> Result<Comparison> {
    if pull.merge.is_some() {
        let (base_oid, head_oid) =
            super::merged_comparison::anchors(server, principal, repo, pull).await?;
        // The immutable comparison OIDs already bind every saved anchor to
        // its original Git tree. A completed PR has no live suggestion target.
        return Ok(Comparison {
            base_oid,
            head_oid,
            repository: None,
            live: false,
        });
    }
    let repository = PullGit::open(server, repo, pull.head_repository).await.ok();
    let current = repository
        .as_ref()
        .and_then(|repository| current_branches(repository, pull));
    let live = current.is_some();
    let (base_tip, head_oid) = current
        .or_else(|| {
            repository.as_ref().map(|_| {
                let (base, head) = pull.comparison_snapshot();
                (base.to_owned(), head.to_owned())
            })
        })
        .ok_or(Error::Invalid("Pull request comparison is unavailable"))?;
    let base_oid = match &repository {
        Some(repository) => api::query::pull_comparison_base(
            &repository.base,
            repository.fork.as_ref(),
            &base_tip,
            &head_oid,
            &server.cancellation,
        )
        .await
        .map_err(|error| Error::Repository(crate::Error::Remote(error)))?,
        None => base_tip,
    };
    Ok(Comparison {
        base_oid,
        head_oid,
        repository: repository.map(|git| git.fork.unwrap_or(git.base)),
        live,
    })
}

fn parse_path(value: &str) -> Result<(Vec<u8>, GitPath)> {
    if value.is_empty()
        || value.len() > 2 * 1024
        || !value.len().is_multiple_of(2)
        || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(Error::Invalid("Invalid review path"));
    }
    let bytes = (0..value.len())
        .step_by(2)
        .map(|index| {
            u8::from_str_radix(&value[index..index + 2], 16)
                .map_err(|_| Error::Invalid("Invalid review path"))
        })
        .collect::<Result<Vec<_>>>()?;
    let path = GitPath::new(bytes.clone()).map_err(|_| Error::Invalid("Invalid review path"))?;
    if path.is_root() {
        return Err(Error::Invalid("Review comments require a file path"));
    }
    Ok((bytes, path))
}

fn path_hex(path: &[u8]) -> String {
    api::encode_hex(path)
}

fn validate_text(value: &str, required: bool) -> Result<()> {
    app::body(value, required)?;
    if value.contains('\0') {
        return Err(Error::Invalid(
            "Review text must be valid UTF-8 without NUL characters",
        ));
    }
    Ok(())
}

fn line_count(blob: &crab_remote_git::Blob) -> Result<u64> {
    if blob.bytes.contains(&0) {
        return Err(Error::Invalid("Review comments require a UTF-8 text file"));
    }
    let text = std::str::from_utf8(&blob.bytes)
        .map_err(|_| Error::Invalid("Review comments require a UTF-8 text file"))?;
    if blob.bytes.len() > 1024 * 1024 {
        return Err(Error::Invalid(
            "Review comments require a file of at most 1 MiB",
        ));
    }
    let lines = text.lines().count();
    u64::try_from(lines).map_err(|_| Error::Invalid("Review line range is too large"))
}

fn validate_range(start_line: u64, end_line: u64, blob: &crab_remote_git::Blob) -> Result<()> {
    if start_line == 0
        || end_line < start_line
        || end_line - start_line >= MAX_LINE_RANGE
        || end_line > line_count(blob)?
    {
        return Err(Error::Invalid(
            "Review line range is outside the selected file",
        ));
    }
    Ok(())
}

fn blob_oid(blob: Option<&crab_remote_git::Blob>) -> Option<String> {
    blob.map(|blob| blob.metadata.oid.to_string())
}

fn comparison_status(
    thread: &storage::PullReviewThread,
    comparison: &Comparison,
    old_blob_oid: Option<&str>,
    new_blob_oid: Option<&str>,
    anchors_checked: bool,
) -> (bool, bool) {
    let anchor_matches = !anchors_checked
        || match thread.side {
            PullReviewThreadSide::Old => thread.old_blob_oid.as_deref() == old_blob_oid,
            PullReviewThreadSide::New => thread.new_blob_oid.as_deref() == new_blob_oid,
        };
    let outdated = thread.base_oid != comparison.base_oid
        || thread.head_oid != comparison.head_oid
        || !anchor_matches;
    let vanished = anchors_checked
        && match thread.side {
            PullReviewThreadSide::Old => old_blob_oid.is_none(),
            PullReviewThreadSide::New => new_blob_oid.is_none(),
        };
    (outdated, vanished)
}

fn thread_view(
    authors: &crate::api::profiles::attribution::Authors,
    thread: &storage::PullReviewThread,
    actor: &RepositoryActor,
    can_reply: bool,
    can_resolve: bool,
    status: (bool, bool),
    reactions: &reactions::View,
) -> Value {
    let (outdated, vanished) = status;
    json!({
        "number": thread.number,
        "author": authors.view(&thread.author),
        "body": thread.body,
        "reactions": reactions,
        "has_edit_history": reactions.has_edit_history,
        "minimization": reactions.minimization,
        "suggested_text": thread.suggested_text,
        "base_oid": thread.base_oid,
        "head_oid": thread.head_oid,
        "path": api::display_path(&thread.path),
        "path_hex": path_hex(&thread.path),
        "old_blob_oid": thread.old_blob_oid,
        "new_blob_oid": thread.new_blob_oid,
        "side": thread.side,
        "start_line": thread.start_line,
        "end_line": thread.end_line,
        "resolved": thread.resolved,
        "resolved_by": thread.resolved_by.as_ref().map(|author| authors.view(author)),
        "resolved_at": thread.resolved_at,
        "outdated": outdated,
        "vanished": vanished,
        "current": !outdated,
        "version": thread.version,
        "created_at": thread.created_at,
        "updated_at": thread.updated_at,
        "can_edit": same_author(&thread.author, actor),
        "can_reply": can_reply,
        "can_resolve": can_resolve,
    })
}

fn same_author(left: &RepositoryActor, right: &RepositoryActor) -> bool {
    left.authority == right.authority
}

async fn current_blobs(
    server: &Server,
    comparison: &Comparison,
    path: &GitPath,
) -> Result<(Option<String>, Option<String>)> {
    let Some(repository) = comparison.repository.as_ref() else {
        return Ok((None, None));
    };
    let blobs = api::comparison_blobs(
        repository,
        &comparison.base_oid,
        &comparison.head_oid,
        path,
        &server.cancellation,
    )
    .await
    .map_err(|error| Error::Repository(crate::Error::Remote(error)))?;
    Ok((blob_oid(blobs.old.as_ref()), blob_oid(blobs.new.as_ref())))
}

async fn list(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, u64)>,
    Query(params): Query<ListParameters>,
) -> Result<Json<Value>> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    let repo = repo.as_ref();
    let actor = app::repository_actor(&principal)?;
    let pull = load_pull(&server, repo, app::number(id)?).await?;
    let comparison = comparison(&server, &principal, repo, &pull).await?;
    let path = params
        .path_hex
        .as_deref()
        .map(parse_path)
        .transpose()?
        .map(|(bytes, _)| bytes);
    let page = storage::threads(
        &server,
        repo,
        PullReviewThreadListInput {
            pull: pull.number,
            before: params.before,
            limit: params.limit()?,
            path,
            resolved: params.resolved,
            comparison_base_oid: Some(comparison.base_oid.clone()),
            comparison_head_oid: Some(comparison.head_oid.clone()),
            outdated: params.outdated,
        },
    )
    .await?
    .ok_or(Error::NotFound)?;
    let targets = page
        .0
        .iter()
        .map(|thread| Target::PullThread {
            pull: pull.number,
            number: thread.number,
        })
        .collect();
    let reactions = reactions::read(&server, repo, Some(&actor), targets).await?;
    let actors: Vec<_> = page
        .0
        .iter()
        .flat_map(|thread| std::iter::once(&thread.author).chain(thread.resolved_by.as_ref()))
        .collect();
    let authors =
        crate::api::profiles::attribution::Authors::load(&server, &principal, actors.into_iter())
            .await?;
    let principal = app::membership(&server, &principal, repo).await?.principal;
    let can_resolve = principal.can_write(repo.id) || same_author(&pull.author, &actor);
    let can_reply = principal.can_read(repo.id);
    let items = page
        .0
        .iter()
        .zip(reactions)
        .map(|(thread, reactions)| {
            let status = comparison_status(thread, &comparison, None, None, false);
            thread_view(
                &authors,
                thread,
                &actor,
                can_reply,
                can_resolve,
                status,
                &reactions,
            )
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({"items": items, "next": page.1})))
}

async fn navigation(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, u64)>,
    Query(params): Query<NavigationParameters>,
) -> Result<Json<Value>> {
    let around = params.around.map(app::number).transpose()?;
    let repo = app::repository(&server, &principal, &(owner, name))?;
    let pull = load_pull(&server, &repo, app::number(id)?).await?;
    let comparison = comparison(&server, &principal, &repo, &pull).await?;
    let routed = app::repository_cell(&server, &repo)?;
    let summary = app::query_output(
        routed
            .client
            .query::<GetReviewNavigation>(
                &routed.target,
                None,
                ReviewNavigationInput {
                    pull: pull.number,
                    base_oid: comparison.base_oid.clone(),
                    head_oid: comparison.head_oid.clone(),
                    around,
                },
            )
            .await,
    )?
    .ok_or(Error::NotFound)?;
    app::membership(&server, &principal, &repo).await?;
    Ok(Json(json!({
        "base_oid": comparison.base_oid,
        "head_oid": comparison.head_oid,
        "summary": summary,
    })))
}

async fn detail(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id, thread)): Path<(String, String, u64, u64)>,
) -> Result<Json<Value>> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    let repo = repo.as_ref();
    let actor = app::repository_actor(&principal)?;
    let pull = load_pull(&server, repo, app::number(id)?).await?;
    let comparison = comparison(&server, &principal, repo, &pull).await?;
    let thread = storage::thread(&server, repo, pull.number, app::number(thread)?)
        .await?
        .ok_or(Error::NotFound)?;
    let (_, path) = parse_path(&path_hex(&thread.path))?;
    let (old_blob_oid, new_blob_oid) = current_blobs(&server, &comparison, &path).await?;
    let status = comparison_status(
        &thread,
        &comparison,
        old_blob_oid.as_deref(),
        new_blob_oid.as_deref(),
        comparison.repository.is_some(),
    );
    let reaction = reactions::one(
        &server,
        repo,
        Some(&actor),
        Target::PullThread {
            pull: pull.number,
            number: thread.number,
        },
    )
    .await?;
    let authors = crate::api::profiles::attribution::Authors::load(
        &server,
        &principal,
        std::iter::once(&thread.author).chain(thread.resolved_by.as_ref()),
    )
    .await?;
    let principal = app::membership(&server, &principal, repo).await?.principal;
    Ok(Json(thread_view(
        &authors,
        &thread,
        &actor,
        principal.can_read(repo.id),
        principal.can_write(repo.id) || same_author(&pull.author, &actor),
        status,
        &reaction,
    )))
}

async fn prepare_thread(
    server: &Server,
    pull: u64,
    actor: &RepositoryActor,
    comparison: &Comparison,
    input: NewThread,
) -> Result<CreatePullReviewThreadInput> {
    validate_text(&input.body, true)?;
    if let Some(text) = &input.suggested_text {
        validate_text(text, false)?;
    }
    if input.base_oid != comparison.base_oid || input.head_oid != comparison.head_oid {
        return Err(Error::Conflict);
    }
    let (path_bytes, path) = parse_path(&input.path_hex)?;
    let Some(repository) = comparison.repository.as_ref() else {
        return Err(Error::Invalid(
            "Pull request branches must exist before commenting",
        ));
    };
    let blobs = api::comparison_blobs(
        repository,
        &comparison.base_oid,
        &comparison.head_oid,
        &path,
        &server.cancellation,
    )
    .await
    .map_err(|error| Error::Repository(crate::Error::Remote(error)))?;
    if !blobs.changed {
        return Err(Error::Invalid("Review comments must target a changed file"));
    }
    let anchor = match input.side {
        PullReviewThreadSide::Old => blobs.old.as_ref().ok_or(Error::Invalid(
            "The selected old-side line no longer exists",
        ))?,
        PullReviewThreadSide::New => blobs.new.as_ref().ok_or(Error::Invalid(
            "The selected new-side line no longer exists",
        ))?,
    };
    validate_range(input.start_line, input.end_line, anchor)?;
    if input.side == PullReviewThreadSide::Old && input.suggested_text.is_some() {
        return Err(Error::Invalid("Suggestions can only target added lines"));
    }
    Ok(CreatePullReviewThreadInput {
        can_post_locked: false,
        pull,
        author: actor.clone(),
        submission_id: pull_storage::submission_id(&input.request_id)?,
        body: input.body,
        suggested_text: input.suggested_text,
        base_oid: comparison.base_oid.clone(),
        head_oid: comparison.head_oid.clone(),
        path: path_bytes,
        old_blob_oid: blob_oid(blobs.old.as_ref()),
        new_blob_oid: blob_oid(blobs.new.as_ref()),
        side: input.side,
        start_line: input.start_line,
        end_line: input.end_line,
    })
}

async fn create(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, u64)>,
    input: std::result::Result<Json<NewThread>, JsonRejection>,
) -> Result<impl IntoResponse> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    let repo = repo.as_ref();
    let Json(input) = input?;
    let actor = app::repository_actor(&principal)?;
    let pull = load_pull(&server, repo, app::number(id)?).await?;
    if pull.state != pull_storage::PullState::Open {
        return Err(Error::Invalid("Closed pull requests cannot be reviewed"));
    }
    validate_text(&input.body, true)?;
    if let Some(suggested_text) = &input.suggested_text {
        validate_text(suggested_text, false)?;
    }
    let request_id = app::submission(&input.request_id)?;
    if let Some(existing) =
        storage::thread_submission(&server, repo, pull.number, &request_id).await?
    {
        if !same_author(&existing.author, &actor)
            || existing.body != input.body
            || existing.suggested_text != input.suggested_text
            || existing.base_oid != input.base_oid
            || existing.head_oid != input.head_oid
            || existing.path != parse_path(&input.path_hex)?.0
            || existing.side != input.side
            || existing.start_line != input.start_line
            || existing.end_line != input.end_line
        {
            return Err(Error::RequestConflict);
        }
        let comparison = comparison(&server, &principal, repo, &pull).await?;
        let status = comparison_status(&existing, &comparison, None, None, false);
        let reaction = reactions::one(
            &server,
            repo,
            Some(&actor),
            Target::PullThread {
                pull: pull.number,
                number: existing.number,
            },
        )
        .await?;
        let authors = crate::api::profiles::attribution::Authors::load(
            &server,
            &principal,
            std::iter::once(&existing.author).chain(existing.resolved_by.as_ref()),
        )
        .await?;
        let principal = app::membership(&server, &principal, repo).await?.principal;
        return Ok((
            StatusCode::CREATED,
            Json(thread_view(
                &authors,
                &existing,
                &actor,
                principal.can_read(repo.id),
                principal.can_write(repo.id) || same_author(&pull.author, &actor),
                status,
                &reaction,
            )),
        ));
    }
    let comparison = comparison(&server, &principal, repo, &pull).await?;
    let mut prepared = prepare_thread(&server, pull.number, &actor, &comparison, input).await?;
    prepared.can_post_locked = app::membership(&server, &principal, repo)
        .await?
        .principal
        .can_write(repo.id);
    let old_blob = prepared.old_blob_oid.clone();
    let new_blob = prepared.new_blob_oid.clone();
    let thread = storage::create_thread(&server, repo, prepared).await?;
    let status = comparison_status(
        &thread,
        &comparison,
        old_blob.as_deref(),
        new_blob.as_deref(),
        true,
    );
    let reaction = reactions::one(
        &server,
        repo,
        Some(&actor),
        Target::PullThread {
            pull: pull.number,
            number: thread.number,
        },
    )
    .await?;
    let authors = crate::api::profiles::attribution::Authors::load(
        &server,
        &principal,
        std::iter::once(&thread.author).chain(thread.resolved_by.as_ref()),
    )
    .await?;
    let principal = app::membership(&server, &principal, repo).await?.principal;
    Ok((
        StatusCode::CREATED,
        Json(thread_view(
            &authors,
            &thread,
            &actor,
            principal.can_read(repo.id),
            principal.can_write(repo.id) || same_author(&pull.author, &actor),
            status,
            &reaction,
        )),
    ))
}

async fn edit(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id, thread)): Path<(String, String, u64, u64)>,
    input: std::result::Result<Json<ThreadEdit>, JsonRejection>,
) -> Result<Json<Value>> {
    let repo = app::repository(&server, &principal, &(owner, name))?;
    let repo = repo.as_ref();
    let Json(input) = input?;
    if input.body.is_none() && input.suggested_text.is_none() && input.resolved.is_none() {
        return Err(Error::Invalid("A review thread update cannot be empty"));
    }
    let actor = app::repository_actor(&principal)?;
    if let Some(body) = &input.body {
        validate_text(body, true)?;
    }
    if let Some(Some(suggested_text)) = &input.suggested_text {
        validate_text(suggested_text, false)?;
    }
    let pull = load_pull(&server, repo, app::number(id)?).await?;
    let number = app::number(thread)?;
    let updated = storage::update_thread(
        &server,
        repo,
        &principal,
        pull.number,
        number,
        storage::PullReviewThreadEdit {
            actor: actor.clone(),
            can_resolve: principal.can_write(repo.id) || same_author(&pull.author, &actor),
            version: input.version,
            body: input.body,
            suggested_text: input.suggested_text,
            resolved: input.resolved,
        },
    )
    .await?;
    let comparison = comparison(&server, &principal, repo, &pull).await?;
    let status = comparison_status(&updated, &comparison, None, None, false);
    let reaction = reactions::one(
        &server,
        repo,
        Some(&actor),
        Target::PullThread {
            pull: pull.number,
            number: updated.number,
        },
    )
    .await?;
    let authors = crate::api::profiles::attribution::Authors::load(
        &server,
        &principal,
        std::iter::once(&updated.author).chain(updated.resolved_by.as_ref()),
    )
    .await?;
    let principal = app::membership(&server, &principal, repo).await?.principal;
    Ok(Json(thread_view(
        &authors,
        &updated,
        &actor,
        principal.can_read(repo.id),
        principal.can_write(repo.id) || same_author(&pull.author, &actor),
        status,
        &reaction,
    )))
}
