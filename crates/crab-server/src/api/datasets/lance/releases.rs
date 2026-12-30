//! Promotion takes a successful retrieval run. Rollback takes a saved release ID.
use super::*;
use crate::cells::{directory::IdentityKey, repository::lance_releases as ledger};
use axum::extract::DefaultBodyLimit;
use uuid::Uuid;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/datasets/lance/releases",
            get(current)
                .post(activate)
                .layer(DefaultBodyLimit::max(16384)),
        )
        .route_layer(axum::middleware::from_fn(
            crate::metrics::DatasetMetrics::measure_query,
        ))
}

async fn current(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &address)?;
    app::membership(&server, &principal, &repo).await?;
    let result = resolve(&server, &repo, &principal, None).await?;
    app::membership(&server, &principal, &repo).await?;
    current_placement(&server, &repo).await?;
    Ok(no_store(Json(result)))
}

pub(in crate::api::datasets) async fn resolve(
    server: &Server,
    repo: &Repository,
    principal: &Principal,
    id: Option<Uuid>,
) -> Result<Option<ledger::Release>, Problem> {
    let cell = app::repository_cell(server, repo)?;
    current_placement(server, repo).await?;
    let viewer = principal.identity().map_or([0; 32], |user| {
        ledger::cohort(repo.id, &user.issuer, &user.subject)
    });
    let result = cell
        .client
        .query::<ledger::Serving>(cell.target, None, (index::scope(repo), id, viewer))
        .await
        .map_err(app::Error::Cell)?
        .output;
    Ok(result)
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
    Stage {
        tables: Vec<Table>,
        basis_points: u16,
    },
    Advance {
        basis_points: u16,
        recall_at_10_bps: u16,
        p99_ms: u64,
    },
    Rollback {
        release: Uuid,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    commit: String,
    config: String,
    split: String,
    spec: String,
    run: Uuid,
}

impl Table {
    async fn candidate(
        self,
        server: &Server,
        principal: &Principal,
        repo: &Repository,
    ) -> Result<ledger::Candidate, Problem> {
        let Self {
            commit,
            config,
            split,
            spec,
            run,
        } = self;
        exact_revision(&commit)?;
        let selector = index::Selector {
            rev: commit.clone(),
            config: config.clone(),
            split: split.clone(),
        };
        let (table_version, manifest_sha256) = pin(server, principal, repo, &selector).await?;
        Ok(ledger::Candidate {
            commit,
            config,
            split,
            spec,
            run,
            table_version,
            manifest_sha256,
        })
    }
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
    let action = tokio::time::timeout(DEADLINE, async {
        Ok::<_, Problem>(match change.action {
            Action::Rollback { release } => ledger::Action::Rollback(release),
            Action::Promote {
                commit,
                config,
                split,
                spec,
                run,
            } => ledger::Action::Promote(
                Table {
                    commit,
                    config,
                    split,
                    spec,
                    run,
                }
                .candidate(&server, &principal, &repo)
                .await?,
            ),
            Action::Advance {
                basis_points,
                recall_at_10_bps,
                p99_ms,
            } => ledger::Action::Advance {
                basis_points,
                recall_at_10_bps,
                p99_ms,
            },
            Action::Stage {
                tables,
                basis_points,
            } => {
                if !(1..=8).contains(&tables.len()) {
                    return Err(input("Expected 1 to 8 tables"));
                }
                let mut candidates = Vec::new();
                for table in tables {
                    candidates.push(table.candidate(&server, &principal, &repo).await?);
                }
                ledger::Action::Stage {
                    tables: candidates,
                    basis_points,
                }
            }
        })
    })
    .await
    .map_err(|_| Problem::Timeout)??;
    let cell = app::repository_cell(&server, &repo)?;
    let command = ledger::Request {
        scope: index::scope(&repo),
        actor,
        action,
        request_id: change.request_id,
        expected_generation: change.expected_generation,
    };
    let plan = cell
        .client
        .query::<ledger::Preflight>(cell.target, None, command.clone())
        .await
        .map_err(app::Error::Cell)?
        .output
        .ok_or(Problem::LanceConflict)?;
    if let ledger::Plan::Verify(release, roots) = &plan {
        tokio::time::timeout(DEADLINE, async {
            for (item, root) in release.members().zip(roots) {
                search::verify(&server, &repo, item, root).await?;
            }
            Ok::<_, Problem>(())
        })
        .await
        .map_err(|_| Problem::Timeout)??;
    }
    if command.actor != admin(&server, &principal, &repo).await? {
        return Err(app::Error::Forbidden.into());
    }
    let roots = match plan {
        ledger::Plan::Replay(receipt) => return Ok(no_store(Json(receipt))),
        ledger::Plan::Verify(_, roots) => roots,
    };
    let release = cell
        .client
        .command::<ledger::Activate>(cell.target, app::mutation_identity()?, (command, roots))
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
