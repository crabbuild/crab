//! Promotion takes a successful retrieval run. Rollback takes a saved release ID.
use super::*;
use crate::cells::{directory::IdentityKey, repository::lance_releases as ledger};
use axum::extract::DefaultBodyLimit;
use uuid::Uuid;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new().route(
        "/api/repos/{owner}/{name}/datasets/lance/releases",
        get(current)
            .post(activate)
            .layer(DefaultBodyLimit::max(4096)),
    )
}

async fn current(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &address)?;
    app::membership(&server, &principal, &repo).await?;
    let cell = app::repository_cell(&server, &repo)?;
    current_placement(&server, &repo).await?;
    let result = cell
        .client
        .query::<ledger::Current>(cell.target, None, index::scope(&repo))
        .await
        .map_err(app::Error::Cell)?
        .output;
    app::membership(&server, &principal, &repo).await?;
    current_placement(&server, &repo).await?;
    Ok(no_store(Json(result)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    request_id: Uuid,
    expected_generation: u64,
    action: Action,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Promote {
        commit: String,
        config: String,
        split: String,
        spec: String,
        run: Uuid,
    },
    Rollback {
        release: Uuid,
    },
}

async fn admin(
    server: &Server,
    principal: &Principal,
    repo: &Repository,
) -> Result<IdentityKey, Problem> {
    let current = app::membership(server, principal, repo).await?;
    if !current.principal.can_admin(repo.id) {
        return Err(app::Error::Forbidden.into());
    }
    current_placement(server, repo).await?;
    let actor = app::actor(&current.principal)?;
    Ok(IdentityKey {
        issuer: actor.issuer,
        subject: actor.subject,
    })
}

async fn activate(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Json(change): Json<Change>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &address)?;
    let actor = admin(&server, &principal, &repo).await?;
    let action = match change.action {
        Action::Rollback { release } => ledger::Action::Rollback(release),
        Action::Promote {
            commit,
            config,
            split,
            spec,
            run,
        } => {
            exact_revision(&commit)?;
            let selector = index::Selector {
                rev: commit.clone(),
                config: config.clone(),
                split: split.clone(),
            };
            let (table_version, manifest_sha256) =
                tokio::time::timeout(DEADLINE, pin(&server, &principal, &repo, &selector))
                    .await
                    .map_err(|_| Problem::Timeout)??;
            ledger::Action::Promote(ledger::Candidate {
                commit,
                config,
                split,
                spec,
                run,
                table_version,
                manifest_sha256,
            })
        }
    };
    if actor != admin(&server, &principal, &repo).await? {
        return Err(app::Error::Forbidden.into());
    }
    let cell = app::repository_cell(&server, &repo)?;
    let command = ledger::Request {
        scope: index::scope(&repo),
        actor,
        action,
        request_id: change.request_id,
        expected_generation: change.expected_generation,
    };
    let release = cell
        .client
        .command::<ledger::Activate>(cell.target, app::mutation_identity()?, command)
        .await
        .map_err(app::Error::Cell)?
        .output
        .ok_or(Problem::LanceConflict)?;
    Ok(no_store(Json(release)))
}

async fn pin(
    server: &Server,
    principal: &Principal,
    repo: &Repository,
    selector: &index::Selector,
) -> Result<(u64, String), Problem> {
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let _permit = server
        .dataset_requests
        .try_acquire()
        .map_err(|_| Problem::Capacity("request"))?;
    let (key, data) = index::resolve_open(server, repo, selector, &cancel).await?;
    let result = async {
        let table = data.lance(&key).ok_or(Problem::Capability)?;
        let version = table
            .table_version
            .parse::<u64>()
            .map_err(|_| Error::Invalid)?;
        let timing = ReadTiming::default();
        let page = rows::PageAdmission::new(&timing);
        page.acquire(server).await?;
        let reader = sharded::Reader::new(
            server,
            principal,
            repo,
            &data,
            &cancel,
            &server.dataset_indexes.projections,
            Some(&page),
        );
        let digest = managed::manifest_hash(&reader, table, version).await?;
        Ok((version, digest))
    }
    .await;
    data.operation.finish(Ok(())).await?;
    result
}
