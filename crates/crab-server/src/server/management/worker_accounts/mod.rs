use crate::server::identity_source::{self, Source};
use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    app,
    auth::{AccountAuthority, Principal},
    cells::{
        Address,
        directory::{AccountsExist, LookupAccounts},
        repository::worker_accounts as native,
    },
    server::Server,
};

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/internal/identities/repositories/{repository}/workers",
            post(inspect).put(prepare),
        )
        .route(
            "/internal/identities/repositories/{repository}/workers/audit",
            get(audit),
        )
        .layer(axum::extract::DefaultBodyLimit::max(8 * 1024))
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum IssueKind {
    MissingAccount,
    MissingBoundAccount,
    IssuerOutsideSource,
    UnsupportedLocalActor,
}

#[derive(Serialize)]
struct Issue {
    pull: u64,
    kind: IssueKind,
}

#[derive(Serialize)]
struct Report {
    source: Source,
    page: native::Page,
    mappings: Vec<native::Mapping>,
    issues: Vec<Issue>,
}

async fn report(server: &Server, repository: Uuid, query: native::Query) -> app::Result<Report> {
    let source = identity_source::configured(server, "crab worker preparation source v1")?;
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    let page = app::query_output(
        cells
            .query::<native::Inspect>(Address::Repository(repository), None, query)
            .await,
    )?;
    if page.repository != repository {
        return Err(app::Error::CellContract(
            "Worker preparation returned a different repository",
        ));
    }
    let keys: Vec<_> = page
        .entries
        .iter()
        .filter_map(|entry| match (&source, &entry.authority) {
            (Source::Provider { issuer, .. }, native::Authority::Unbound { identity })
                if &identity.issuer == issuer =>
            {
                Some(identity.clone())
            }
            _ => None,
        })
        .collect();
    let resolved = if keys.is_empty() {
        Vec::new()
    } else {
        let values = app::query_output(
            cells
                .query::<LookupAccounts>(Address::Directory, None, keys.clone())
                .await,
        )?;
        if values.len() != keys.len() {
            return Err(app::Error::CellContract(
                "Worker account lookup count is invalid",
            ));
        }
        keys.into_iter().zip(values).collect::<Vec<_>>()
    };
    let bound: Vec<_> = page
        .entries
        .iter()
        .filter_map(|entry| match entry.authority {
            native::Authority::Account { account } => Some(account),
            _ => None,
        })
        .collect();
    let present = if bound.is_empty() {
        Vec::new()
    } else {
        let present = app::query_output(
            cells
                .query::<AccountsExist>(Address::Directory, None, bound.clone())
                .await,
        )?;
        if present.len() != bound.len() {
            return Err(app::Error::CellContract(
                "Bound worker lookup count is invalid",
            ));
        }
        bound.into_iter().zip(present).collect::<Vec<_>>()
    };
    let local = app::account(&Principal::local())?;
    let mut mappings = Vec::new();
    let mut issues = Vec::new();
    for entry in &page.entries {
        let identity = match &entry.authority {
            native::Authority::Account { account } => {
                if !present.iter().any(|(id, exists)| id == account && *exists) {
                    issues.push(Issue {
                        pull: entry.pull,
                        kind: IssueKind::MissingBoundAccount,
                    });
                }
                continue;
            }
            native::Authority::Local => continue,
            native::Authority::Unbound { identity } => identity,
        };
        let authority = match &source {
            Source::Local { .. } if page.query.kind.is_cleanup() && identity == &local => {
                Some(AccountAuthority::Local)
            }
            Source::Local { .. } => {
                issues.push(Issue {
                    pull: entry.pull,
                    kind: IssueKind::UnsupportedLocalActor,
                });
                None
            }
            Source::Provider { issuer, .. } if &identity.issuer != issuer => {
                issues.push(Issue {
                    pull: entry.pull,
                    kind: IssueKind::IssuerOutsideSource,
                });
                None
            }
            Source::Provider { .. } => match resolved
                .iter()
                .find(|(key, _)| key == identity)
                .and_then(|(_, account)| *account)
            {
                Some(account) => Some(AccountAuthority::Account { account }),
                None => {
                    issues.push(Issue {
                        pull: entry.pull,
                        kind: IssueKind::MissingAccount,
                    });
                    None
                }
            },
        };
        if let Some(authority) = authority {
            mappings.push(native::Mapping {
                pull: entry.pull,
                identity: identity.clone(),
                authority,
            });
        }
    }
    Ok(Report {
        source,
        page,
        mappings,
        issues,
    })
}

async fn inspect(
    State(server): State<Arc<Server>>,
    Path(repository): Path<Uuid>,
    Json(query): Json<native::Query>,
) -> app::Result<Json<Report>> {
    let _permit = super::admit(&server)?;
    Ok(Json(report(&server, repository, query).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Prepare {
    query: native::Query,
    expected: String,
    expected_source: String,
    actor: Uuid,
    reason: String,
}

async fn prepare(
    State(server): State<Arc<Server>>,
    Path(repository): Path<Uuid>,
    Json(input): Json<Prepare>,
) -> app::Result<Json<native::Page>> {
    let _permit = super::admit(&server)?;
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    let actor = app::query_output(
        cells
            .query::<AccountsExist>(Address::Directory, None, vec![input.actor])
            .await,
    )?;
    if actor.as_slice() != [true] {
        return Err(app::Error::NotFound);
    }
    let report = report(&server, repository, input.query.clone()).await?;
    if report.page.digest != input.expected || report.source.fingerprint() != input.expected_source
    {
        return Err(app::Error::Conflict);
    }
    if !report.issues.is_empty() {
        return Err(app::Error::Invalid(
            "Resolve the reported worker account issues before preparation",
        ));
    }
    // Private operator admission owns this write. The actor UUID is attribution,
    // never an administrator grant; mappings come only from Directory origins.
    let result = app::command_output(
        cells
            .command::<native::Prepare>(
                Address::Repository(repository),
                app::mutation_identity()?,
                native::Input {
                    query: input.query,
                    expected: input.expected,
                    source: report.source.fingerprint().into(),
                    actor: input.actor,
                    reason: input.reason,
                    mappings: report.mappings,
                },
            )
            .await,
    )?;
    match result {
        native::Outcome::Applied(page) => Ok(Json(*page)),
        native::Outcome::Conflict | native::Outcome::SourceConflict => Err(app::Error::Conflict),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AuditQuery {
    after: Option<u64>,
}

async fn audit(
    State(server): State<Arc<Server>>,
    Path(repository): Path<Uuid>,
    Query(input): Query<AuditQuery>,
) -> app::Result<Json<native::AuditPage>> {
    let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
    Ok(Json(app::query_output(
        cells
            .query::<native::Audit>(Address::Repository(repository), None, input.after)
            .await,
    )?))
}

#[cfg(test)]
mod tests;
