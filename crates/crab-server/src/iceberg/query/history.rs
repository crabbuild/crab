use super::*;
use crate::cells::repository::iceberg_history::{
    Completion, History, MAX_BACKGROUND_BYTES, State as RunState,
};
use axum::extract::Query;
use base64::{Engine as _, engine::general_purpose::STANDARD};

pub(super) fn owner(
    repo: &Repository,
    actor: &crate::auth::Identity,
) -> Result<String, CatalogError> {
    let scope = (
        repo.id,
        repo.ownership_epoch,
        repo.identity.placement_generation(),
        &actor.issuer,
        &actor.subject,
    );
    Ok(blake3::hash(&super::super::tree::canonical(&scope)?)
        .to_hex()
        .to_string())
}

pub(super) fn completion(
    result: &Result<(String, String, Vec<u8>), CatalogError>,
    background: bool,
    cancelled: bool,
) -> Completion {
    if let Ok((_, inputs, bytes)) = result
        && !cancelled
    {
        let large = background && bytes.len() > MAX_BACKGROUND_BYTES;
        return Completion {
            state: if large {
                RunState::ResultTooLarge
            } else {
                RunState::Completed
            },
            inputs: Some(inputs.clone()),
            result_bytes: bytes.len(),
            ipc: (background && !large).then(|| STANDARD.encode(bytes)),
        };
    }
    Completion {
        state: if cancelled {
            RunState::Cancelled
        } else {
            RunState::Failed
        },
        inputs: None,
        result_bytes: 0,
        ipc: None,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::iceberg) struct Selection {
    #[serde(default)]
    statements: bool,
    result: Option<Uuid>,
}

pub(in crate::iceberg) async fn read(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Query(selection): Query<Selection>,
) -> Result<Response, CatalogError> {
    let started = std::time::Instant::now();
    let repo = app::repository(&server, &principal, &address).map_err(super::super::app_failure)?;
    // Bound waiting polls before any Cell lookups, independently of workers.
    let _ticket = server.iceberg.admit()?;
    let permit = read_admission::acquire_history(&server)
        .await
        .map_err(|reason| {
            tracing::warn!(repository=%repo.id, %reason, "SQL history admission failed");
            CatalogError::Unavailable("SQL history read capacity is busy. Retry shortly.".into())
        })?;
    let admitted = std::time::Instant::now();
    let principal = access::require(&server, &repo, &principal).await?;
    let actor = app::actor(&principal).map_err(super::super::app_failure)?;
    let key = owner(&repo, &actor)?;
    let checked = std::time::Instant::now();
    let (runs, ipc) = super::read::<History>(
        &server,
        &repo,
        (key, selection.result, selection.statements),
    )
    .await?;
    let loaded = std::time::Instant::now();
    authorize(&Catalog {
        server,
        repository: repo,
        principal,
        reference: String::new(),
    })
    .await?;
    let finished = std::time::Instant::now();
    let timing = format!(
        "admit;dur={:.3},access;dur={:.3},history;dur={:.3},authorize;dur={:.3}",
        (admitted - started).as_secs_f64() * 1000.0,
        (checked - admitted).as_secs_f64() * 1000.0,
        (loaded - checked).as_secs_f64() * 1000.0,
        (finished - loaded).as_secs_f64() * 1000.0,
    );
    let deliver = |response| {
        let response = (
            Extension(crate::server::http::HandlerTiming { started, finished }),
            [("server-timing", timing)],
            response,
        )
            .into_response();
        read_admission::retain(response, permit)
    };
    let no_store = (header::CACHE_CONTROL, "no-store");
    if selection.result.is_none() {
        return Ok(deliver(([no_store], Json(runs)).into_response()));
    }
    let missing = || {
        CatalogError::NotFound("No completed background result is retained for this account".into())
    };
    let bytes = STANDARD
        .decode(ipc.ok_or_else(missing)?)
        .map_err(|_| busy())?;
    let run = runs.first().ok_or_else(missing)?;
    if bytes.len() != run.result_bytes {
        return Err(busy());
    }
    Ok(deliver(
        (
            [
                (header::CACHE_CONTROL.as_str(), "no-store"),
                (
                    header::CONTENT_TYPE.as_str(),
                    "application/vnd.apache.arrow.stream",
                ),
                ("x-crab-commit", run.commit.as_deref().ok_or_else(busy)?),
                (
                    "x-crab-table-inputs",
                    run.inputs.as_deref().ok_or_else(busy)?,
                ),
            ],
            bytes,
        )
            .into_response(),
    ))
}
