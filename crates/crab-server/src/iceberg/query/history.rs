use super::*;
use crate::cells::repository::iceberg_history::{
    BLOCK, Completion, History, IcebergRun, MAX_BACKGROUND_BYTES, ResultBlocks, State as RunState,
    WINDOW,
};
use crate::cells::repository::iceberg_results::Stream;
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

pub(super) async fn stage(
    catalog: &Catalog,
    lease: Attempt,
    bytes: &[u8],
    cancel: &CancellationToken,
    comparison: bool,
) -> Result<Vec<Stream>, CatalogError> {
    if !comparison && bytes.len() > MAX_BACKGROUND_BYTES {
        return Ok(Vec::new());
    }
    let mut encoded = if comparison {
        Vec::new()
    } else {
        result_pages::pages(bytes.to_vec(), None).await?.0
    };
    let export = (bytes.len() > BLOCK).then_some(bytes);
    let export_blocks = export.map_or(0, |b| b.len().div_ceil(BLOCK));
    let page_blocks = encoded
        .iter()
        .map(|p| p.len().div_ceil(BLOCK))
        .sum::<usize>();
    // Repeated dictionaries can expand the pages beyond the staging budget.
    // Keep the export and use the same on-demand reader as unindexed results.
    if export_blocks + page_blocks > super::super::scan_plan::DIFF_BYTES.div_ceil(BLOCK) {
        encoded.clear();
    }
    let mut blocks = export
        .into_iter()
        .chain(encoded.iter().map(Vec::as_slice))
        .flat_map(|stream| stream.chunks(BLOCK));
    let mut start = 0;
    loop {
        let window: Vec<_> = blocks
            .by_ref()
            .take(WINDOW)
            .map(|b| STANDARD.encode(b))
            .collect();
        if window.is_empty() {
            break;
        }
        if cancel.is_cancelled() {
            return Err(busy());
        }
        let count = window.len();
        change(
            &catalog.server,
            &catalog.repository,
            lease,
            Action::StageResult {
                start,
                blocks: window,
            },
        )
        .await?;
        start += count;
    }
    let streams = encoded
        .iter()
        .map(|page| Stream {
            bytes: page.len(),
            digest: blake3::hash(page).to_hex().to_string(),
        })
        .collect();
    if start > 0 {
        authorize(catalog).await?;
    }
    Ok(streams)
}

pub(super) fn check_result(run: &IcebergRun) -> Result<(), CatalogError> {
    if run.result_expired(crate::cells::unix_now_ms().map_err(|_| busy())?) {
        return Err(CatalogError::ResultExpired);
    }
    Ok(())
}

pub(super) async fn load(
    server: &Server,
    repo: &Repository,
    key: &str,
    run: &IcebergRun,
    ipc: Option<String>,
) -> Result<Vec<u8>, CatalogError> {
    let missing = || CatalogError::NotFound("This result is no longer retained.".into());
    if run.state != RunState::Completed || !run.background {
        return Err(missing());
    }
    let mut bytes = Vec::with_capacity(run.result_bytes);
    if run.result_bytes <= BLOCK {
        STANDARD
            .decode_vec(ipc.ok_or_else(missing)?, &mut bytes)
            .map_err(|_| busy())?;
    } else {
        for start in (0..run.result_bytes.div_ceil(BLOCK)).step_by(WINDOW) {
            let blocks =
                super::read::<ResultBlocks>(server, repo, (key.to_owned(), run.id, start)).await?;
            if blocks.is_empty() {
                check_result(run)?;
                return Err(missing());
            }
            for block in blocks {
                STANDARD.decode_vec(block, &mut bytes).map_err(|_| busy())?;
            }
        }
    }
    if bytes.len() != run.result_bytes {
        return Err(busy());
    }
    Ok(bytes)
}

pub(super) fn completion(
    result: &Result<(String, String, Vec<u8>), CatalogError>,
    background: bool,
    cancelled: bool,
    comparison: bool,
    pages: Vec<Stream>,
) -> Completion {
    if let Ok((_, inputs, bytes)) = result
        && !cancelled
    {
        let large = background
            && bytes.len()
                > if comparison {
                    super::super::scan_plan::DIFF_BYTES
                } else {
                    MAX_BACKGROUND_BYTES
                };
        return Completion {
            pages: if large { Vec::new() } else { pages },
            state: if large {
                RunState::ResultTooLarge
            } else {
                RunState::Completed
            },
            inputs: Some(inputs.clone()),
            result_bytes: bytes.len(),
            ipc: (background && !large && bytes.len() <= BLOCK).then(|| STANDARD.encode(bytes)),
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
        pages: Vec::new(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::iceberg) struct Selection {
    #[serde(default)]
    statements: bool,
    result: Option<Uuid>,
    favorite: Option<bool>,
    page: Option<String>,
}

pub(in crate::iceberg) async fn read(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    method: axum::http::Method,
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
    if selection.page.is_some() && (method != axum::http::Method::GET || selection.result.is_none())
    {
        return Err(result_pages::invalid_page());
    }
    if method != axum::http::Method::GET {
        let id = selection
            .result
            .ok_or_else(|| CatalogError::BadRequest("Select a run.".into()))?;
        if (method == axum::http::Method::PUT) != selection.favorite.is_some() {
            return Err(CatalogError::BadRequest("Invalid history action.".into()));
        }
        let action = Action::EditHistory {
            owner: key,
            favorite: selection.favorite,
        };
        match change(
            &server,
            &repo,
            Attempt {
                request: Uuid::now_v7(),
                lease: id,
            },
            action,
        )
        .await
        {
            Ok(Outcome::Accepted) => return Ok(axum::http::StatusCode::NO_CONTENT.into_response()),
            Err(CatalogError::CommitFailed(_)) => {
                return Err(CatalogError::CommitFailed(
                    "Only retained, finished runs can be changed. Keep up to six favorites.".into(),
                ));
            }
            Err(error) => return Err(error),
            _ => return Err(busy()),
        }
    }
    let checked = std::time::Instant::now();
    let (runs, ipc) = super::read::<History>(
        &server,
        &repo,
        (key.clone(), selection.result, selection.statements),
    )
    .await?;
    let mut next = None;
    let payload = if selection.result.is_some() {
        let run = runs
            .first()
            .filter(|r| r.comparison.is_none())
            .ok_or_else(|| {
                CatalogError::NotFound(
                    "No background SQL result is retained for this account.".into(),
                )
            })?;
        check_result(run)?;
        let data = if let Some(token) = &selection.page {
            let (data, cursor) =
                result_pages::load_page(&server, &repo, &key, run, ipc, token).await?;
            next = cursor;
            data
        } else {
            load(&server, &repo, &key, run, ipc).await?
        };
        Some((run, data))
    } else {
        None
    };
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
    let Some((run, bytes)) = payload else {
        return Ok(deliver(([no_store], Json(runs)).into_response()));
    };
    // Expiry can race a multi-window read or the final access check.
    check_result(run)?;
    let size = bytes.len().to_string();
    let mut response = deliver(
        (
            [
                (header::CACHE_CONTROL.as_str(), "no-store"),
                (
                    header::CONTENT_TYPE.as_str(),
                    "application/vnd.apache.arrow.stream",
                ),
                ("x-crab-result-bytes", size.as_str()),
                ("x-crab-commit", run.commit.as_deref().ok_or_else(busy)?),
                (
                    "x-crab-table-inputs",
                    run.inputs.as_deref().ok_or_else(busy)?,
                ),
            ],
            bytes,
        )
            .into_response(),
    );
    if let Some(token) = next {
        response
            .headers_mut()
            .insert("x-crab-next-page", token.parse().map_err(|_| busy())?);
    }
    Ok(response)
}
