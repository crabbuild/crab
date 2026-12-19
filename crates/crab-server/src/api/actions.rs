use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
    response::{IntoResponse, Response},
};
use crab_remote_git::{OperationKind, RepositoryOptions, Revision};
use serde::Serialize;

use super::read_admission;
use crate::{
    actions,
    app::{self, Result},
    auth::Principal,
    server::Server,
};

#[derive(Serialize)]
struct Listing {
    commit: Option<String>,
    execution_enabled: bool,
    #[serde(flatten)]
    discovery: actions::Discovery,
}

pub(super) async fn workflows(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(key): Path<(String, String)>,
) -> Result<Response> {
    let repo = app::repository(&server, &principal, &key)?;
    let Ok(admission) = read_admission::acquire_bulk(&server) else {
        return Ok(read_admission::busy());
    };
    let cancel = server.cancellation.child_token();
    let _cancel_on_drop = cancel.clone().drop_guard();
    let git = repo
        .open_current(&server, RepositoryOptions::default(), &cancel)
        .await?;
    let (commit, discovery) = if let Some(head) = git.refs().head.as_ref() {
        let revision = Revision::Reference(head.name.clone());
        let operation = git
            .operation(OperationKind::Tree, &cancel)
            .await
            .map_err(crate::Error::from)?;
        let outcome = async {
            let snapshot = git.snapshot(&revision, &operation).await?;
            let discovery = actions::discover(&snapshot, &operation).await?;
            Ok((Some(snapshot.commit_oid().to_string()), discovery))
        }
        .await;
        operation
            .finish(outcome)
            .await
            .map_err(crate::Error::from)?
    } else {
        (None, actions::Discovery::default())
    };
    let response = Json(Listing {
        commit,
        discovery,
        execution_enabled: false,
    })
    .into_response();
    Ok(read_admission::retain(response, admission))
}

#[cfg(test)]
#[path = "actions_tests.rs"]
mod tests;
