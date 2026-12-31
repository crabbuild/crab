use axum::{
    extract::{Query, Request},
    http::Method,
    response::{IntoResponse, Response},
    routing::post,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use gix_hash::ObjectId;
use hmac::{Hmac, Mac};
use sha2::Sha256;

use super::*;
use crate::{
    api::checks,
    cells::repository::{GetPull, PullState},
    git,
};

pub(super) const PREFIX: &str = "/ci/runs/";
type Address = (Uuid, Uuid, String);

/// Whether a request is a CI run's checkout, confirmation or review, which
/// authenticate with run-scoped connection tokens instead of a session.
pub(crate) fn machine_path(method: &Method, path: &str) -> bool {
    let Some(tail) = path.strip_prefix(PREFIX) else {
        return false;
    };
    let mut parts = tail.splitn(3, '/');
    let (Some(repository), Some(run), Some(endpoint)) = (parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    Uuid::parse_str(repository).is_ok()
        && Uuid::parse_str(run).is_ok()
        && match *method {
            Method::GET => matches!(endpoint, "head.git/info/refs" | "base.git/info/refs"),
            Method::POST => matches!(
                endpoint,
                "head.git/git-upload-pack" | "base.git/git-upload-pack" | "confirm" | "review"
            ),
            _ => false,
        }
}

pub(in crate::api::integrations) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/ci/runs/{repository}/{run}/{checkout}/info/refs",
            get(advertise),
        )
        .route(
            "/ci/runs/{repository}/{run}/{checkout}/git-upload-pack",
            post(fetch).layer(DefaultBodyLimit::max(git::MAX_BODY_BYTES)),
        )
        .route(
            "/ci/runs/{repository}/{run}/confirm",
            post(confirm).layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/ci/runs/{repository}/{run}/review",
            post(review).layer(DefaultBodyLimit::max(256 * 1024)),
        )
}

pub(super) fn organization_key(
    root: &[u8; 32],
    organization: Uuid,
    binding: Uuid,
    scope: &[u8],
) -> Result<Hmac<Sha256>> {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(root).map_err(|_| Error::CellContract("Invalid CI key"))?;
    mac.update(b"crab organization pipeline v2\0");
    mac.update(organization.as_bytes());
    mac.update(binding.as_bytes());
    mac.update(scope);
    Ok(mac)
}

fn key(
    root: &[u8; 32],
    repo: Uuid,
    row: &stored::Connection,
    scope: &[u8],
) -> Result<Hmac<Sha256>> {
    if let Some(organization) = row.organization {
        return organization_key(root, organization, row.pipeline.binding, scope);
    }
    let mut mac =
        Hmac::<Sha256>::new_from_slice(root).map_err(|_| Error::CellContract("Invalid CI key"))?;
    mac.update(b"crab pipeline v1\0");
    mac.update(repo.as_bytes());
    mac.update(row.id.as_bytes());
    mac.update(row.credential.as_bytes());
    mac.update(scope);
    Ok(mac)
}

/// The connection's CI token, which checks out and confirms runs, and its
/// review token when the connection has a reviewer.
pub(in crate::api::integrations) fn credentials(
    root: &[u8; 32],
    repo: Uuid,
    row: &stored::Connection,
) -> Result<(String, Option<String>)> {
    let ci = crate::api::encode_hex(&key(root, repo, row, b"ci")?.finalize().into_bytes());
    let review = if row.pipeline.reviewer.is_some() {
        Some(crate::api::encode_hex(
            &key(root, repo, row, b"review")?.finalize().into_bytes(),
        ))
    } else {
        None
    };
    Ok((ci, review))
}

pub(super) struct LiveHead {
    pub base: String,
    pub head: String,
    fork: Option<Arc<Repository>>,
    base_ref: String,
    head_ref: String,
}

pub(super) async fn live_head(
    server: &Server,
    repo: &Repository,
    pull: u64,
) -> Result<Option<LiveHead>> {
    let cell = app::repository_cell(server, repo)?;
    let Some(record) =
        app::query_output(cell.client.query::<GetPull>(cell.target, None, pull).await)?
            .filter(|row| row.state == PullState::Open && !row.draft)
    else {
        return Ok(None);
    };
    let fork = match record
        .head_repository
        .map(|id| pulls::git::fork_repository(server, repo, id))
        .transpose()
    {
        Ok(fork) => fork,
        Err(Error::NotFound) => return Ok(None),
        Err(error) => return Err(error),
    };
    let source = fork.as_deref().unwrap_or(repo);
    let (base, head) = tokio::try_join!(
        repo.ref_oid(&record.base_ref),
        source.ref_oid(&record.head_ref)
    )?;
    Ok(base.zip(head).map(|(base, head)| LiveHead {
        base,
        head,
        fork,
        base_ref: record.base_ref,
        head_ref: record.head_ref,
    }))
}

async fn authorized(
    server: &Server,
    repository: Uuid,
    id: Uuid,
    token: Option<&str>,
    scope: &[u8],
) -> Result<(Arc<Repository>, cell::Run, stored::Connection)> {
    let signature = token
        .and_then(|value| blake3::Hash::from_hex(value).ok())
        .ok_or(Error::NotFound)?;
    let root = shared_key(server).ok_or(Error::NotFound)?;
    let repo = server
        .repositories
        .by_id(repository)
        .ok_or(Error::NotFound)?;
    let routed = app::repository_cell(server, &repo)?;
    let (run, row) = app::query_output(
        routed
            .client
            .query::<cell::Get>(routed.target, None, id)
            .await,
    )?
    .ok_or(Error::NotFound)?;
    if row.pipeline.provider.reads_results() {
        return Err(Error::NotFound);
    }
    key(root, repo.id, &row, scope)?
        .verify_slice(signature.as_bytes())
        .map_err(|_| Error::NotFound)?;
    let now = u64::try_from(crate::cells::unix_now_ms().map_err(Error::Cell)?)
        .map_err(|_| Error::CellContract("Cell clock is negative"))?;
    if now.saturating_sub(run.created_at) >= cell::RUN_MS || !active(server, &repo, &row).await? {
        return Err(Error::NotFound);
    }
    Ok((repo, run, row))
}

async fn checkout(
    server: &Server,
    (repository, id, side): Address,
    headers: &HeaderMap,
) -> Result<(Arc<Repository>, (String, ObjectId))> {
    let credential = one_header(headers, "authorization")
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, encoded)| scheme.eq_ignore_ascii_case("basic") && encoded.len() <= 128)
        .and_then(|(_, raw)| STANDARD.decode(raw).ok())
        .and_then(|bytes| String::from_utf8(bytes).ok());
    let token = credential
        .as_deref()
        .and_then(|value| value.strip_prefix("crab-ci:"));
    let (repo, run, _) = authorized(server, repository, id, token, b"ci").await?;
    server.catch_up(&repo).await?;
    let target = &run.target;
    let oid = statuses::parse_oid(&target.oid)?;
    if let Some(expected_base) = &target.base {
        let live = live_head(server, &repo, target.pull)
            .await?
            .ok_or(Error::NotFound)?;
        if live.head != target.oid || live.base != *expected_base {
            return Err(Error::NotFound);
        }
        return match side.as_str() {
            "head.git" => Ok((live.fork.unwrap_or(repo), (live.head_ref, oid))),
            "base.git" => Ok((repo, (live.base_ref, statuses::parse_oid(&live.base)?))),
            _ => Err(Error::NotFound),
        };
    }
    if side != "head.git" {
        return Err(Error::NotFound);
    }
    pulls::candidate::require_check_target(server, &repo, target.pull, oid).await?;
    Ok((repo, (git::receive::merge_candidate_ref(target.pull), oid)))
}

fn one_header<'a>(headers: &'a HeaderMap, name: &'static str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn git_error(error: Error) -> Response {
    if matches!(error, Error::NotFound) {
        return (
            StatusCode::UNAUTHORIZED,
            [("www-authenticate", "Basic realm=\"Crab CI\"")],
        )
            .into_response();
    }
    error.into_response()
}

async fn advertise(
    State(server): State<Arc<Server>>,
    Path(address): Path<Address>,
    Query(discovery): Query<git::Discovery>,
    headers: HeaderMap,
) -> Response {
    match checkout(&server, address, &headers).await {
        Ok(_) => git::advertise_read(&server, discovery, &headers)
            .await
            .into_response(),
        Err(error) => git_error(error),
    }
}

async fn fetch(
    State(server): State<Arc<Server>>,
    Path(address): Path<Address>,
    headers: HeaderMap,
    request: Request,
) -> Response {
    match checkout(&server, address, &headers).await {
        Ok((repo, scope)) => git::upload_pack_read(server, repo, headers, request, Some(scope))
            .await
            .into_response(),
        Err(error) => git_error(error),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirmation {
    sha: String,
    #[serde(default)]
    results: Vec<stored::policies::Decision>,
}

/// Records the trusted step's report that it tested the run's exact commit.
/// The provider's passed build counts only for a confirmed run.
async fn confirm(
    State(server): State<Arc<Server>>,
    Path((repository, id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<StatusCode> {
    let token =
        one_header(&headers, "authorization").and_then(|value| value.strip_prefix("Bearer "));
    let (repo, run, _) = authorized(&server, repository, id, token, b"ci").await?;
    let mut input: Confirmation =
        serde_json::from_slice(&body).map_err(|_| Error::Invalid("Invalid confirmation"))?;
    input.results.sort_by(|a, b| a.provider.cmp(&b.provider));
    if input.sha != run.target.oid {
        return Err(Error::Conflict);
    }
    if input
        .results
        .iter()
        .any(|result| result.retrieval.is_some())
    {
        server.catch_up(&repo).await?;
        let base = if run.target.base.is_some() {
            let live = live_head(&server, &repo, run.target.pull)
                .await?
                .ok_or(Error::Conflict)?;
            if live.fork.is_some() || live.head != input.sha {
                return Err(Error::Conflict);
            }
            live.base
        } else {
            // Queue promotion can replace the prospective base without changing
            // the PR head. Verify the actual two-parent candidate at confirmation.
            let oid = statuses::parse_oid(&input.sha)?;
            pulls::candidate::require_check_target(&server, &repo, run.target.pull, oid)
                .await?
                .to_string()
        };
        if input
            .results
            .iter()
            .filter_map(|r| r.retrieval.as_ref())
            .any(|evidence| evidence.repository != repository || evidence.base != base)
        {
            return Err(Error::Conflict);
        }
    }
    let routed = app::repository_cell(&server, &repo)?;
    let confirmed = app::command_output(
        routed
            .client
            .command::<cell::Confirm>(
                routed.target,
                app::mutation_identity()?,
                cell::ConfirmInput {
                    id,
                    oid: input.sha,
                    results: input.results,
                },
            )
            .await,
    )?;
    if !confirmed {
        return Err(Error::Conflict);
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewReport {
    head_sha: String,
    base_sha: String,
    complete: bool,
    output: checks::CheckOutput,
}

async fn review(
    State(server): State<Arc<Server>>,
    Path((repository, id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<StatusCode> {
    let token =
        one_header(&headers, "authorization").and_then(|value| value.strip_prefix("Bearer "));
    let (repo, run, connection) = authorized(&server, repository, id, token, b"review").await?;
    if connection.pipeline.reviewer.is_none() {
        return Err(Error::NotFound);
    }
    if run.build.is_none() {
        return Err(Error::Conflict);
    }
    let input: ReviewReport =
        serde_json::from_slice(&body).map_err(|_| Error::Invalid("Invalid review report"))?;
    server.catch_up(&repo).await?;
    let live = live_head(&server, &repo, run.target.pull)
        .await?
        .ok_or(Error::NotFound)?;
    if live.head != input.head_sha
        || live.head != run.target.oid
        || live.base != input.base_sha
        || Some(&live.base) != run.target.base.as_ref()
    {
        return Err(Error::Conflict);
    }
    checks::validate_output(&input.output)?;
    let digest = *blake3::hash(&body).as_bytes();
    let routed = app::repository_cell(&server, &repo)?;
    let conclusion = if input.complete {
        CheckConclusion::Neutral
    } else {
        CheckConclusion::ActionRequired
    };
    let recorded = app::command_output(
        routed
            .client
            .command::<cell::Review>(
                routed.target,
                app::mutation_identity()?,
                cell::ReviewInput {
                    id,
                    digest,
                    report: CheckReportInput {
                        status: checks::status_code(CheckStatus::Completed),
                        conclusion: Some(checks::conclusion_code(conclusion)),
                        // The review links the build whose step posted it.
                        details_url: run.details_url().map(str::to_owned),
                        output: checks::output_record(input.output),
                    },
                },
            )
            .await,
    )?;
    if !recorded {
        return Err(Error::Conflict);
    }
    Ok(StatusCode::NO_CONTENT)
}
