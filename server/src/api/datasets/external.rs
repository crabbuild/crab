use axum::http::{HeaderMap, Method};
use futures_util::TryStreamExt as _;

use super::*;
use crate::{
    api::{Action, Parameters, artifact_content, decode_hex, encode_hex},
    cells::repository::dataset_jobs::{DatasetJobState, Receipt, Status},
};

const FILES_PER_PAGE: usize = 32;

pub(super) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/api/repos/{owner}/{name}/datasets/source", get(source))
        .route(
            "/api/repos/{owner}/{name}/datasets/content/{rev}/{kind}/{file}",
            get(content),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    rev: Option<String>,
    config: Option<String>,
    split: String,
    #[serde(default)]
    page: usize,
    #[serde(default)]
    offset: usize,
}

#[derive(Serialize)]
struct Position {
    page: usize,
    offset: usize,
}

#[derive(Serialize)]
struct FilePage {
    commit: String,
    files: Vec<String>,
    next: Option<Position>,
}

async fn source(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Query(params): Query<Selection>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &address)?;
    let revision = if params.page > 0 || params.offset > 0 {
        Some(exact_revision(params.rev.as_deref().unwrap_or_default())?)
    } else {
        params.rev.as_deref().map(Revision::parse).transpose()?
    };
    let Ok(admission) = read_admission::acquire_metadata(&server) else {
        return Ok(read_admission::busy());
    };
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let page = tokio::time::timeout(DEADLINE, async {
        let data = open(&server, &repo, revision, &cancel).await?;
        let page = file_page(&server, &repo, &data, &params).await;
        data.operation.finish(Ok(())).await?;
        app::membership(&server, &principal, &repo).await?;
        page
    })
    .await
    .map_err(|_| Problem::Timeout)??;
    Ok(read_admission::retain(no_store(Json(page)), admission))
}

async fn file_page(
    server: &Server,
    repo: &Repository,
    data: &Dataset,
    params: &Selection,
) -> Result<FilePage, Problem> {
    let config = params.config.as_deref().or_else(|| {
        data.manifest
            .configurations
            .first()
            .map(|config| config.name.as_str())
    });
    let split = data
        .manifest
        .splits()
        .find(|split| Some(split.config) == config && split.split == params.split)
        .ok_or(app::Error::NotFound)?;
    let commit = data.snapshot.commit_oid();
    let mut result = FilePage {
        commit: commit.to_string(),
        files: Vec::new(),
        next: None,
    };
    let (paths, more_pages) = if let Some(inventory) = split.inventory {
        sharded::inventory_page(data, inventory, params.page).await?
    } else {
        if params.page != 0 {
            return Err(input("Invalid dataset inventory page"));
        }
        match index::format(split.files) {
            Ok((index::Format::Parquet, index::Compression::None)) => (split.files.to_vec(), false),
            Ok(_) if params.offset == 0 => {
                let key = index::Key::new(repo, commit, &split);
                match index::observe(server, repo, &key).await? {
                    Some(Status::Complete(Receipt::Ready {
                        parquet: Some(_), ..
                    })) => {}
                    Some(Status::Complete(Receipt::Failed { message })) => {
                        return Err(Problem::Conversion(message));
                    }
                    Some(Status::Job(job)) if job.state == DatasetJobState::Failed => {
                        return Err(Problem::Conversion(
                            job.message
                                .unwrap_or_else(|| "Dataset Parquet conversion failed".to_owned()),
                        ));
                    }
                    _ => return Err(Problem::ParquetPending),
                }
                let config = encode_hex(split.config.as_bytes());
                let split = encode_hex(split.split.as_bytes());
                result
                    .files
                    .push(format!("{commit}/converted/{config}.{split}.parquet"));
                return Ok(result);
            }
            _ => return Err(Problem::Unsupported),
        }
    };
    if params.offset >= paths.len() {
        return Err(input("Invalid dataset inventory offset"));
    }
    let end = (params.offset + FILES_PER_PAGE).min(paths.len());
    // Cap metadata fan-out while retaining the manifest's shard order.
    result.files = stream::iter(paths[params.offset..end].iter().map(|path| async move {
        let git_path = dataset_path(path)?;
        let metadata = data
            .snapshot
            .blob_metadata(&git_path, &data.operation)
            .await?;
        let kind = match metadata.classification {
            ContentClassification::OrdinaryGit
                if metadata.git_size <= crate::server::MAX_BLOB_BYTES =>
            {
                "git"
            }
            ContentClassification::LfsPointer => "lfs",
            ContentClassification::CrabPointer => "crab",
            _ => return Err(Problem::Unsupported),
        };
        if metadata.kind != EntryKind::Blob {
            return Err(Problem::Unsupported);
        }
        let hex = encode_hex(git_path.as_bytes());
        Ok::<_, Problem>(format!("{commit}/{kind}/{hex}.parquet"))
    }))
    .buffered(4)
    .boxed()
    .try_collect()
    .await?;
    result.next = if end < paths.len() {
        Some(Position {
            page: params.page,
            offset: end,
        })
    } else if more_pages {
        Some(Position {
            page: params.page + 1,
            offset: 0,
        })
    } else {
        None
    };
    Ok(result)
}

async fn content(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, rev, kind, file)): Path<(String, String, String, String, String)>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response, Problem> {
    exact_revision(&rev)?;
    let file = file.strip_suffix(".parquet").ok_or(Problem::Unsupported)?;
    let address = Path((owner, name));
    if kind == "converted" {
        let (config, split) = file
            .split_once('.')
            .ok_or_else(|| input("Invalid dataset split"))?;
        let name = |hex: &str| {
            String::from_utf8(decode_hex(hex)?).map_err(|_| input("Invalid dataset split"))
        };
        let selection = index::Selector {
            rev,
            config: name(config)?,
            split: name(split)?,
        };
        return index::download(
            State(server),
            Extension(principal),
            address,
            Query(selection),
            method,
            headers,
        )
        .await;
    }
    let path = decode_hex(file)?;
    let path = std::str::from_utf8(&path).map_err(|_| input("Invalid dataset file path"))?;
    if !parquet_path(path) {
        return Err(Problem::Unsupported);
    }
    dataset_path(path)?;
    let kind = match kind.as_str() {
        "git" => {
            let Path((owner, name)) = address;
            let query = Parameters {
                rev: Some(rev),
                path_hex: Some(file.to_owned()),
                ..Parameters::default()
            };
            return Ok(no_store(
                crate::api::read(
                    State(server),
                    Extension(principal),
                    Path((owner, name, Action::Blob)),
                    Query(query),
                    headers,
                )
                .await,
            ));
        }
        "lfs" => artifact_content::Kind::Lfs,
        "crab" => artifact_content::Kind::Crab,
        _ => return Err(Problem::Unsupported),
    };
    let query = artifact_content::Parameters {
        rev,
        path_hex: file.to_owned(),
        download: false,
    };
    Ok(artifact_content::download(
        State(server),
        Extension(principal),
        Extension(kind),
        address,
        Query(query),
        method,
        headers,
    )
    .await?)
}
