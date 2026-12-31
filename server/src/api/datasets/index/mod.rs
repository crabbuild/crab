use std::{
    collections::VecDeque,
    io::{self, Read},
    path::{Path as FsPath, PathBuf},
};

use axum::{
    body::Body,
    http::{HeaderMap, Method},
};
use crab_storage::StorageError;
use futures_util::TryStreamExt;
use sha2::{Digest, Sha256};
use tokio::{
    io::AsyncWriteExt,
    sync::{Mutex, Notify},
};

use super::*;
use crate::{
    api::{
        artifact_content::{self, Kind},
        dataset_timing::Phase,
    },
    cells::repository::dataset_jobs::{self, NativeFile, Receipt, Status},
    local_disk::StagingDirectory,
};

mod columnar;
mod convert;
pub(super) use columnar::{SCAN_FILES, sql};
pub(super) use convert::{export_csv, export_parquet};
mod db;
pub(super) use db::{ordered_float, scalar};
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "Viewer types and cardData adopt the remaining feature conversions next"
    )
)]
mod features;
use features::ClassNames;
pub(crate) use features::{Feature, FeatureError, Features};
mod options;
pub(super) use options::{OptionError, Options};
mod profile;
mod stats;
mod worker;
pub(super) use stats::Stats;
const MAX_COLUMN_COUNT: usize = 128;
pub(super) use profile::{export_schema, monitor_classes, read as read_profile, statistics};
pub(super) use worker::PreparationLease;
#[cfg(test)]
pub(crate) use worker::prepare_due;
pub(crate) use worker::run;

const SOURCE_BYTES: u64 = 384 * 1024 * 1024;
const SOURCE_LIMIT: &str = "Split exceeds the background source size limit";
const INDEX_BYTES: u64 = 512 * 1024 * 1024;
const PARQUET_BYTES: u64 = 384 * 1024 * 1024;
const PROFILE_BYTES: u64 = 4 * 1024 * 1024;
const PART_BYTES: usize = 8 * 1024 * 1024;
const RECEIPT_BYTES: u64 = 4096;
const PREFIX: &str = "v2/derived/dataset-index-v2";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Format {
    Parquet,
    Delimited(u8),
    Json,
    JsonLines,
    Text,
    Arrow,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Compression {
    None,
    Gzip,
    Zstd,
    Bzip2,
}

/// Returns the one format and compression shared by up to 128 Data_Files.
/// Mixed or unknown formats return `Problem::Unsupported`, so the Split stays
/// listed and reports `unsupported_dataset_format`.
pub(super) fn format(files: &[String]) -> Result<(Format, Compression), Problem> {
    let (first, rest) = files
        .split_first()
        .filter(|_| files.len() <= 128)
        .ok_or(Problem::Unsupported)?;
    let kind = file_format(first).ok_or(Problem::Unsupported)?;
    // Native Parquet splits are read by range and served as their own
    // conversion, so a compressed Parquet file has no path through either.
    if matches!(kind, (Format::Parquet, compression) if compression != Compression::None) {
        return Err(Problem::Unsupported);
    }
    rest.iter()
        .all(|file| file_format(file) == Some(kind))
        .then_some(kind)
        .ok_or(Problem::Unsupported)
}

// fsspec `infer_compression` reads the lowercased last suffix, and the format
// comes from the suffix before it.
fn file_format(file: &str) -> Option<(Format, Compression)> {
    let (stem, extension) = file.rsplit_once('.')?;
    let compression = match extension.to_ascii_lowercase().as_str() {
        "gz" => Compression::Gzip,
        "zst" => Compression::Zstd,
        "bz2" => Compression::Bzip2,
        _ => return Some((data_format(extension)?, Compression::None)),
    };
    Some((data_format(stem.rsplit_once('.')?.1)?, compression))
}

fn data_format(extension: &str) -> Option<Format> {
    match extension.to_ascii_lowercase().as_str() {
        "parquet" => Some(Format::Parquet),
        "csv" => Some(Format::Delimited(b',')),
        "tsv" => Some(Format::Delimited(b'\t')),
        "json" => Some(Format::Json),
        "jsonl" | "ndjson" => Some(Format::JsonLines),
        "txt" => Some(Format::Text),
        "arrow" => Some(Format::Arrow),
        _ => None,
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("{0}")]
    Input(&'static str),
    #[error("Dataset artifact is invalid")]
    Invalid,
    #[error("Dataset build was cancelled")]
    Cancelled,
    #[error("Unable to verify the Git publication")]
    Publication(#[source] Box<crate::git::receive::ReceiveError>),
    #[error("Dataset storage operation failed")]
    Storage(#[from] StorageError),
    #[error("Dataset LFS range is unavailable")]
    Lfs(#[from] crab_lfs::LfsError),
    #[error("Invalid dataset LFS pointer")]
    Pointer(#[from] crate::git::lfs::Error),
    #[error("Dataset staging operation failed")]
    Staging(#[from] crate::local_disk::Error),
    #[error("Dataset file operation failed")]
    Io(#[from] io::Error),
    #[error("Dataset SQLite operation failed")]
    Sql(#[from] rusqlite::Error),
    #[error("Dataset column operation failed")]
    Arrow(#[from] arrow_schema::ArrowError),
    #[error("Dataset Parquet operation failed")]
    Parquet(#[from] parquet::errors::ParquetError),
    #[error("Dataset JSON operation failed")]
    Json(#[from] serde_json::Error),
    #[error("Dataset CSV operation failed")]
    Csv(#[from] csv::Error),
    #[error("Dataset worker stopped")]
    Worker(#[from] tokio::task::JoinError),
    #[error("Dataset content read failed")]
    Content(#[from] axum::Error),
    /// A conversion column has no Hugging Face feature type.
    #[error(transparent)]
    Features(#[from] FeatureError),
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct Key {
    scope: dataset_jobs::Scope,
    pub(super) commit: gix_hash::ObjectId,
    pub(super) config: String,
    pub(super) split: String,
}

impl Key {
    pub(super) fn new(
        repo: &Repository,
        commit: gix_hash::ObjectId,
        split: &SplitView<'_>,
    ) -> Self {
        Self {
            scope: scope(repo),
            commit,
            config: split.config.to_owned(),
            split: split.split.to_owned(),
        }
    }

    fn prefix(&self) -> String {
        let mut hash = blake3::Hasher::new();
        hash.update(self.config.as_bytes());
        hash.update(b"\0");
        hash.update(self.split.as_bytes());
        format!(
            "{PREFIX}/{}/{}/{}",
            self.scope.repository,
            self.commit,
            hash.finalize()
        )
    }

    pub(super) fn target(&self) -> dataset_jobs::Target {
        dataset_jobs::Target {
            scope: self.scope,
            split: dataset_jobs::Split {
                search: None,
                commit: self.commit.to_string(),
                config: self.config.clone(),
                split: self.split.clone(),
            },
        }
    }
}

impl Artifact {
    pub(super) fn path(&self, key: &Key) -> String {
        format!("{}/{}", key.prefix(), blake3::Hash::from_bytes(self.digest))
    }
}

pub(crate) struct IndexService {
    pub(super) distributed: bool,
    pub(crate) compute: Arc<tokio::sync::Semaphore>,
    pub(super) lance_workers: lance::worker::Workers,
    #[cfg(test)]
    pub(super) interrupt_lance_receipt: std::sync::atomic::AtomicBool,
    worker: uuid::Uuid,
    wake: Notify,
    cache: Mutex<VecDeque<(Key, Arc<StagingDirectory>)>>,
    downloads: Mutex<()>,
    pub(super) sharded: sharded::MetadataCache,
    pub(super) projections: artifact_content::ProjectionReuse,
}

impl IndexService {
    pub(crate) fn new(metrics: crate::metrics::Metrics, distributed: bool, slots: usize) -> Self {
        Self {
            distributed,
            compute: Arc::new(tokio::sync::Semaphore::new(slots)),
            lance_workers: lance::worker::Workers::new(),
            #[cfg(test)]
            interrupt_lance_receipt: Default::default(),
            worker: uuid::Uuid::now_v7(),
            wake: Notify::new(),
            cache: Default::default(),
            downloads: Default::default(),
            sharded: sharded::MetadataCache::new(metrics),
            projections: Default::default(),
        }
    }

    #[cfg(test)]
    pub(crate) async fn evict_for_qualification(&self) {
        self.sharded.evict_for_qualification().await;
    }

    pub(super) fn wake(&self) {
        self.wake.notify_one();
    }

    async fn cached(&self, key: &Key) -> Option<Arc<StagingDirectory>> {
        let mut cache = self.cache.lock().await;
        let position = cache.iter().position(|(candidate, _)| key == candidate)?;
        let entry = cache.remove(position)?;
        let result = Arc::clone(&entry.1);
        cache.push_front(entry);
        Some(result)
    }

    async fn load(
        &self,
        server: &Server,
        repo: &Repository,
        key: &Key,
        artifact: &Artifact,
        cancel: &CancellationToken,
    ) -> Result<Arc<StagingDirectory>, Error> {
        let _one_download = self.downloads.lock().await;
        if let Some(entry) = self.cached(key).await {
            return Ok(entry);
        }
        if artifact.bytes == 0 || artifact.bytes > INDEX_BYTES {
            return Err(Error::Invalid);
        }
        // Evict before reserving space. Readers holding an Arc keep the old
        // immutable database and its reservation until they finish.
        self.cache.lock().await.truncate(1);
        let staging = Arc::new(server.local_staging.create(artifact.bytes, cancel).await?);
        let path = repo.layout.repo_path(&artifact.path(key));
        let (meta, _, mut body) = repo.store.get_stream(&path, None).await?;
        if meta.size != artifact.bytes {
            return Err(Error::Invalid);
        }
        let mut file = tokio::fs::File::create(staging.path().join("rows.sqlite")).await?;
        let mut hash = blake3::Hasher::new();
        while let Some(part) = body.try_next().await? {
            hash.update(&part);
            file.write_all(&part).await?;
        }
        file.flush().await?;
        if hash.finalize().as_bytes() != &artifact.digest {
            return Err(Error::Invalid);
        }
        self.cache
            .lock()
            .await
            .push_front((key.clone(), Arc::clone(&staging)));
        Ok(staging)
    }
}

pub(super) async fn observe(
    server: &Server,
    repo: &Repository,
    key: &Key,
) -> Result<Option<Status>, Problem> {
    let cell = app::repository_cell(server, repo)?;
    let seen = cell
        .client
        .query::<dataset_jobs::Get>(cell.target, None, key.target())
        .await
        .map_err(app::Error::Cell)?;
    if seen.output.is_some() {
        return Ok(seen.output);
    }
    // Older verified receipts remain readable. Every new result is published
    // in the Repository Cell transaction that verifies its current lease.
    let path = repo
        .layout
        .repo_path(&format!("{}/ready.json", key.prefix()));
    match repo.store.get_with_etag_bounded(&path, RECEIPT_BYTES).await {
        Ok((body, _)) => Ok(
            Receipt::decode(serde_json::from_slice(&body).map_err(Error::from)?)
                .map_err(Error::from)?
                .map(Status::Complete),
        ),
        Err(StorageError::NotFound { .. }) => Ok(None),
        Err(error) => Err(Error::from(error).into()),
    }
}

pub(super) fn scope(repo: &Repository) -> dataset_jobs::Scope {
    dataset_jobs::Scope {
        repository: repo.id,
        ownership_epoch: repo.ownership_epoch,
        placement_generation: repo.identity.placement_generation(),
    }
}

/// Queues preparation of `key`. Returns `false` when admission is full and
/// `true` when the job was queued now or already existed.
pub(super) async fn admit(server: &Server, repo: &Repository, key: &Key) -> Result<bool, Problem> {
    let cell = app::repository_cell(server, repo)?;
    let queued = cell
        .client
        .command::<dataset_jobs::Admit>(cell.target, app::mutation_identity()?, key.target())
        .await
        .map_err(app::Error::Cell)?;
    if queued.output {
        server.dataset_indexes.wake();
    }
    Ok(queued.output)
}

// Hash staged bytes in the preparation worker. Listings and HEADs must
// never hydrate Xet files or probe other shards to discover their ETags.
fn native_file(path: &FsPath, cancel: &CancellationToken) -> Result<NativeFile, Error> {
    let mut file = std::fs::File::open(path)?;
    let bytes = file.metadata()?.len();
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 128 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    // Compare the logical Viewer columns at preparation time. Row requests
    // must not fetch every shard footer or lose a column on later pages.
    let reader = parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder::try_new(file)?;
    let viewer_schema = Features::from_arrow(reader.schema())
        .ok()
        .map(|features| *blake3::hash(features.to_json().as_bytes()).as_bytes());
    Ok(NativeFile {
        viewer_schema,
        bytes,
        sha256: hash.finalize().into(),
    })
}

async fn upload(
    repo: &Repository,
    key: &Key,
    staging: &Arc<StagingDirectory>,
    filename: &str,
    maximum: u64,
    cancel: &CancellationToken,
) -> Result<(Artifact, [u8; 32]), Error> {
    let path = staging.path().join(filename);
    let hash_path = path.clone();
    let owner = Arc::clone(staging);
    let cancel_hash = cancel.clone();
    let (artifact, sha256) = tokio::task::spawn_blocking(move || {
        let _owner = owner;
        let mut file = std::fs::File::open(hash_path)?;
        let bytes = file.metadata()?.len();
        if bytes == 0 || bytes > maximum {
            return Err(Error::Input(
                "A derived dataset artifact exceeds its size limit",
            ));
        }
        let mut hash = blake3::Hasher::new();
        // The same local pass yields the SHA-256 that Hub ETags need, so
        // serving them never reads the object back from storage.
        let mut sha256 = Sha256::new();
        let mut buffer = vec![0; 128 * 1024];
        loop {
            if cancel_hash.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            hash.update(&buffer[..read]);
            sha256.update(&buffer[..read]);
        }
        let artifact = Artifact {
            bytes,
            digest: *hash.finalize().as_bytes(),
        };
        Ok((artifact, sha256.finalize().into()))
    })
    .await??;
    let object = repo.layout.repo_path(&artifact.path(key));
    repo.store
        .put_multipart_file_retry(
            &object,
            &path,
            artifact.bytes,
            artifact.digest,
            PART_BYTES,
            cancel,
            None,
        )
        .await?;
    Ok((artifact, sha256))
}

pub(super) async fn resolve(
    server: &Server,
    repo: &Repository,
    params: &Selector,
    cancel: &CancellationToken,
) -> Result<Key, Problem> {
    let (key, data) = resolve_open(server, repo, params, cancel).await?;
    let native = data.lance(&key).is_some();
    data.operation.finish(Ok(())).await?;
    // Receipt-based jobs and converted downloads do not own a native Lance split.
    if native {
        return Err(Problem::Capability);
    }
    Ok(key)
}

pub(super) async fn resolve_open(
    server: &Server,
    repo: &Repository,
    params: &Selector,
    cancel: &CancellationToken,
) -> Result<(Key, Dataset), Problem> {
    let data = open(server, repo, Some(exact_revision(&params.rev)?), cancel).await?;
    let key = match data
        .manifest
        .splits()
        .find(|split| split.config == params.config && split.split == params.split)
    {
        Some(split) => match split.options() {
            Err(problem) => Err(problem),
            Ok(_) if split.viewer => Ok(Key::new(repo, data.snapshot.commit_oid(), &split)),
            Ok(_) => Err(Problem::Unsupported),
        },
        None => Err(app::Error::NotFound.into()),
    };
    match key {
        Ok(key) => Ok((key, data)),
        Err(error) => {
            data.operation.finish(Ok(())).await?;
            Err(error)
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selector {
    pub(super) rev: String,
    pub(super) config: String,
    pub(super) split: String,
}

fn failed(message: String) -> Response {
    no_store((
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "error": { "code": "dataset_conversion_failed", "message": message }
        })),
    ))
}

fn pending(observed: Option<Status>) -> Response {
    let job = match observed {
        Some(Status::Job(job)) => Some(job),
        _ => None,
    };
    let status = if job.as_ref().is_some_and(|job| {
        matches!(
            job.state,
            dataset_jobs::DatasetJobState::Cancelled | dataset_jobs::DatasetJobState::Failed
        )
    }) {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    };
    let mut response = no_store((status, Json(json!({"state":"pending", "job":job}))));
    if status == StatusCode::ACCEPTED {
        response.headers_mut().insert(
            header::RETRY_AFTER,
            axum::http::HeaderValue::from_static("5"),
        );
    }
    response
}

pub(super) async fn status(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Query(params): Query<Selector>,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &address)?;
    let Ok(admission) = read_admission::acquire_metadata(&server) else {
        return Ok(read_admission::busy());
    };
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let (key, data) = resolve_open(&server, &repo, &params, &cancel).await?;
    if let Some(table) = data.lance(&key) {
        let result = tokio::time::timeout(
            DEADLINE,
            lance::status(&server, &principal, &repo, &data, table, &cancel),
        )
        .await;
        data.operation.finish(Ok(())).await?;
        let response = result.map_err(|_| Problem::Timeout)??;
        app::membership(&server, &principal, &repo).await?;
        return Ok(read_admission::retain(response, admission));
    }
    data.operation.finish(Ok(())).await?;
    let state = observe(&server, &repo, &key).await?;
    app::membership(&server, &principal, &repo).await?;
    let response = match state {
        Some(Status::Complete(Receipt::Ready { rows, parquet, .. })) => {
            let mut result = json!({
                "state": "ready", "commit": key.commit.to_string(), "rows": rows,
                "converted_parquet": parquet.is_some(),
            });
            if let Some(file) = parquet {
                result["converted_bytes"] = json!(file.artifact.bytes);
            }
            no_store(Json(result))
        }
        Some(Status::Complete(Receipt::Columnar { rows, .. })) => no_store(Json(json!({
            "state":"ready", "commit":key.commit.to_string(), "rows":rows,
            "converted_parquet":false, "columnar":true,
        }))),
        Some(Status::Complete(Receipt::Sharded {
            rows,
            root,
            equality,
        })) => {
            let columns = sharded::columns(&server.dataset_indexes.sharded, &repo, &root).await?;
            app::membership(&server, &principal, &repo).await?;
            no_store(Json(json!({
                "state": "ready", "commit": key.commit.to_string(), "rows": rows,
                "converted_parquet": false, "sharded": true, "equality_field": equality,
                "columns": columns,
            })))
        }
        Some(Status::Complete(Receipt::Failed { message })) => failed(message),
        waiting => pending(waiting),
    };
    Ok(read_admission::retain(response, admission))
}

pub(super) async fn download(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(address): Path<(String, String)>,
    Query(params): Query<Selector>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response, Problem> {
    let repo = app::repository(&server, &principal, &address)?;
    let Ok(admission) = read_admission::acquire_bulk(&server) else {
        return Ok(read_admission::busy());
    };
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let key = resolve(&server, &repo, &params, &cancel).await?;
    let state = observe(&server, &repo, &key).await?;
    app::membership(&server, &principal, &repo).await?;
    let file = match state {
        Some(Status::Complete(Receipt::Ready {
            parquet: Some(file),
            ..
        })) => file.artifact,
        Some(Status::Complete(
            Receipt::Ready { .. } | Receipt::Sharded { .. } | Receipt::Columnar { .. },
        )) => {
            return Err(app::Error::NotFound.into());
        }
        Some(Status::Complete(Receipt::Failed { message })) => return Ok(failed(message)),
        waiting => return Ok(pending(waiting)),
    };
    let etag = format!("\"blake3-{}\"", blake3::Hash::from_bytes(file.digest));
    let range = match crate::git::lfs::requested_range(&headers, file.bytes, &etag) {
        Ok(range) => range,
        Err(_) => {
            return Ok(no_store((
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{}", file.bytes))],
            )));
        }
    };
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        let path = repo.layout.repo_path(&file.path(&key));
        let (meta, _, body) = repo
            .store
            .get_stream(&path, range.clone())
            .await
            .map_err(Error::from)?;
        if meta.size != file.bytes {
            return Err(Error::Invalid.into());
        }
        Body::from_stream(body)
    };
    let size = range
        .as_ref()
        .map_or(file.bytes, |range| range.end - range.start);
    let mut response = no_store((
        [
            (header::ETAG, etag),
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=dataset.parquet".to_owned(),
            ),
            (header::ACCEPT_RANGES, "bytes".to_owned()),
            (header::CONTENT_LENGTH, size.to_string()),
        ],
        body,
    ));
    if let Some(range) = range {
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
        let value = format!("bytes {}-{}/{}", range.start, range.end - 1, file.bytes);
        if let Ok(value) = value.parse() {
            response.headers_mut().insert(header::CONTENT_RANGE, value);
        }
    }
    Ok(read_admission::retain(response, admission))
}

pub(super) async fn page(
    reader: &sharded::Reader<'_>,
    key: &Key,
    selection: rows::Selection,
    query: sharded::Query,
) -> Result<rows::Page, Problem> {
    let sharded::Reader {
        server,
        repo,
        cancel,
        ..
    } = *reader;
    if let Some(table) = reader.data.lance(key) {
        return lance::page(reader, table, selection, query).await;
    }
    let index_timing = Phase::Index.start(reader.timing);
    let staging = if let Some(staging) = server.dataset_indexes.cached(key).await {
        staging
    } else {
        match observe(server, repo, key).await? {
            Some(Status::Complete(Receipt::Ready { index, .. })) => {
                server
                    .dataset_indexes
                    .load(server, repo, key, &index, cancel)
                    .await?
            }
            Some(Status::Complete(Receipt::Columnar { root, .. })) => {
                drop(index_timing);
                return columnar::page(reader, &root, selection, query).await;
            }
            Some(Status::Complete(Receipt::Sharded { root, .. })) => {
                drop(index_timing);
                return sharded::read(reader, key, &root, selection, query).await;
            }
            Some(Status::Complete(Receipt::Failed { message })) => {
                return Ok(rows::Page::Pending(failed(message)));
            }
            waiting => return Ok(rows::Page::Pending(pending(waiting))),
        }
    };
    drop(index_timing);
    if query.columns.is_some() || query.cursor.is_some() {
        return Err(Problem::Capability);
    }
    let query_cancel = cancel.clone();
    let (rows, next_offset) = Phase::Decode
        .measure(reader.timing, async {
            tokio::task::spawn_blocking(move || {
                db::page(
                    &staging.path().join("rows.sqlite"),
                    selection,
                    query.offset.unwrap_or(0),
                    query.length,
                    query_cancel,
                )
            })
            .await
        })
        .await
        .map_err(Error::from)??;
    Ok(rows::Page::Ready {
        rows,
        next_offset,
        next_cursor: None,
    })
}

/// Returns matches `[skip, skip + length)` of `selection` in a prepared Split
/// and the number of matches. A window may stop short at the page byte limit.
/// Sharded inventories and sorted columnar `Filter`s return
/// `Problem::Capability`.
pub(super) async fn window(
    reader: &sharded::Reader<'_>,
    key: &Key,
    receipt: &Receipt,
    selection: rows::Selection,
    skip: u64,
    length: usize,
) -> Result<(Vec<rows::Row>, u64), Problem> {
    let sharded::Reader {
        server,
        repo,
        cancel,
        ..
    } = *reader;
    match (receipt, selection) {
        (Receipt::Ready { index, .. }, selection) => {
            let staging = match server.dataset_indexes.cached(key).await {
                Some(staging) => staging,
                None => {
                    server
                        .dataset_indexes
                        .load(server, repo, key, index, cancel)
                        .await?
                }
            };
            let cancel = cancel.clone();
            Ok(tokio::task::spawn_blocking(move || {
                db::window(
                    &staging.path().join("rows.sqlite"),
                    selection,
                    skip,
                    length,
                    cancel,
                )
            })
            .await
            .map_err(Error::from)??)
        }
        // Plain rows need no counting scan, since the receipt records the total.
        (Receipt::Columnar { root, rows, .. }, selection @ rows::Selection::Rows) => {
            let query = sharded::Query {
                offset: Some(skip),
                columns: None,
                cursor: None,
                length,
            };
            match columnar::page(reader, root, selection, query).await? {
                rows::Page::Ready { rows: page, .. } => Ok((page, *rows)),
                rows::Page::Pending(_) => Err(Error::Invalid.into()),
            }
        }
        (Receipt::Columnar { root, .. }, selection) => {
            columnar::window(reader, root, selection, skip, length).await
        }
        (Receipt::Search { .. } | Receipt::Sharded { .. } | Receipt::Failed { .. }, _) => {
            Err(Problem::Capability)
        }
    }
}

async fn copy_source(
    server: &Server,
    repo: &Repository,
    key: &Key,
    data: &Dataset,
    path: &GitPath,
    metadata: crab_remote_git::BlobMetadata,
    size: u64,
    output: &FsPath,
) -> Result<(), Problem> {
    let mut destination = tokio::fs::File::create(output).await.map_err(Error::from)?;
    let kind = match metadata.classification {
        ContentClassification::OrdinaryGit => {
            let blob = data.operation.read_object(metadata.oid).await?;
            if blob.data.len() as u64 != size {
                return Err(Error::Invalid.into());
            }
            destination
                .write_all(&blob.data)
                .await
                .map_err(Error::from)?;
            destination.flush().await.map_err(Error::from)?;
            return Ok(());
        }
        ContentClassification::CrabPointer => Kind::Crab,
        ContentClassification::LfsPointer => Kind::Lfs,
    };
    let internal = Principal::local().scoped_to_repository(Some(repo.id));
    let response = artifact_content::stored_content(
        server,
        &internal,
        repo,
        kind,
        &Revision::Commit(key.commit),
        path,
        artifact_content::ContentRequest::immediate(Method::GET, &HeaderMap::new()),
    )
    .await?;
    if !response.status().is_success() {
        return Err(Problem::Content(response.status()));
    }
    let mut body = response.into_body().into_data_stream();
    let mut received = 0u64;
    while let Some(part) = body.try_next().await.map_err(Error::from)? {
        received = received.saturating_add(part.len() as u64);
        if received > size {
            return Err(Error::Invalid.into());
        }
        destination.write_all(&part).await.map_err(Error::from)?;
    }
    if received != size {
        return Err(Error::Invalid.into());
    }
    destination.flush().await.map_err(Error::from)?;
    Ok(())
}

async fn stage(
    server: &Server,
    repo: &Repository,
    key: &Key,
    data: &Dataset,
    files: &[String],
    options: Options,
    lease: &PreparationLease<'_>,
    cancel: &CancellationToken,
) -> Result<Prepared, Problem> {
    let (format, compression) = format(files)?;
    let mut sources = Vec::new();
    let mut size = 0u64;
    for file in files {
        let path = dataset_path(file)?;
        let metadata = data.snapshot.blob_metadata(&path, &data.operation).await?;
        let logical = metadata
            .logical_size
            .filter(|_| metadata.kind == EntryKind::Blob)
            .ok_or(Error::Input("Dataset sources must be regular files"))?;
        // Large Parquet splits never reserve space for the entire revision.
        if matches!(format, Format::Parquet)
            && (lease.progress().is_some() || size.saturating_add(logical) > columnar::SMALL_BYTES)
        {
            return columnar::build(server, repo, key, data, files, lease, cancel, None)
                .await
                .map(Prepared::Sharded);
        }
        size = size
            .checked_add(logical)
            .filter(|value| *value <= SOURCE_BYTES)
            .ok_or(Error::Input(SOURCE_LIMIT))?;
        sources.push((path, metadata, logical));
    }
    let generated = if matches!(format, Format::Parquet) {
        0
    } else {
        PARQUET_BYTES
    };
    let staging = Arc::new(
        server
            .local_staging
            .create(size + INDEX_BYTES + PROFILE_BYTES + generated, cancel)
            .await
            .map_err(Error::from)?,
    );
    let mut paths = Vec::with_capacity(sources.len());
    for (index, (file, metadata, size)) in sources.into_iter().enumerate() {
        let output = staging.path().join(format!("source-{index}"));
        copy_source(server, repo, key, data, &file, metadata, size, &output).await?;
        paths.push(output);
    }
    if matches!(format, Format::Parquet) {
        let inputs = paths.clone();
        let reservation = staging.clone();
        if tokio::task::spawn_blocking(move || {
            let _reservation = reservation;
            columnar::needs_index(&inputs)
        })
        .await
        .map_err(Error::from)??
        {
            return columnar::build(server, repo, key, data, files, lease, cancel, Some(staging))
                .await
                .map(Prepared::Sharded);
        }
    }
    Ok(Prepared::Staged(
        staging,
        paths,
        format,
        compression,
        options,
    ))
}

enum Prepared {
    Staged(
        Arc<StagingDirectory>,
        Vec<PathBuf>,
        Format,
        Compression,
        Options,
    ),
    Sharded(dataset_jobs::Update),
}

async fn prepare(
    server: &Server,
    repo: &Repository,
    key: &Key,
    lease: &PreparationLease<'_>,
    cancel: &CancellationToken,
) -> Result<dataset_jobs::Update, Problem> {
    let data = open(server, repo, Some(Revision::Commit(key.commit)), cancel).await?;
    let result = async {
        let split = data
            .manifest
            .splits()
            .find(|split| split.config == key.config && split.split == key.split)
            .ok_or(app::Error::NotFound)?;
        let options = split.options()?;
        if let Some(spec) = &lease.target.split.search {
            let update = search::build(server, repo, &data, &split, spec, lease, cancel).await?;
            Ok(Prepared::Sharded(update))
        } else if let Some(declaration) = split.inventory {
            let update = sharded::build(server, repo, &data, declaration, lease, cancel).await?;
            Ok::<_, Problem>(Prepared::Sharded(update))
        } else {
            stage(
                server,
                repo,
                key,
                &data,
                split.files,
                options,
                lease,
                cancel,
            )
            .await
        }
    }
    .await;
    data.operation.finish(Ok(())).await?;
    let result = match result {
        Ok(Prepared::Sharded(update)) => Ok(update),
        Ok(Prepared::Staged(staging, paths, format, compression, options)) => {
            let directory = Arc::clone(&staging);
            let worker_cancel = cancel.clone();
            match tokio::task::spawn_blocking(move || {
                let rows = db::build(
                    directory.path(),
                    &paths,
                    format,
                    compression,
                    &options,
                    &worker_cancel,
                )?;
                let native = if format == Format::Parquet {
                    paths
                        .iter()
                        .map(|path| native_file(path, &worker_cancel))
                        .collect::<Result<_, _>>()?
                } else {
                    Vec::new()
                };
                Ok::<_, Error>((rows, native))
            })
            .await
            .map_err(Error::from)?
            {
                Ok((rows, native)) => {
                    let (index, _) =
                        upload(repo, key, &staging, "rows.sqlite", INDEX_BYTES, cancel).await?;
                    let (profile, _) =
                        upload(repo, key, &staging, "profile.json", PROFILE_BYTES, cancel).await?;
                    let parquet = if matches!(format, Format::Parquet) {
                        None
                    } else {
                        let (artifact, sha256) = upload(
                            repo,
                            key,
                            &staging,
                            "converted.parquet",
                            PARQUET_BYTES,
                            cancel,
                        )
                        .await?;
                        Some(dataset_jobs::Converted { artifact, sha256 })
                    };
                    Ok(dataset_jobs::Update::Publish(Receipt::Ready {
                        native,
                        rows,
                        index,
                        profile,
                        parquet,
                    }))
                }
                Err(error) => Err(error.into()),
            }
        }
        Err(error) => Err(error),
    };
    if cancel.is_cancelled() {
        return Err(Error::Cancelled.into());
    }
    let message = match result {
        Ok(update) => return Ok(update),
        Err(Problem::Index(Error::Input(message))) => message,
        Err(Problem::Manifest(_)) => "Dataset schema or shard inventory is invalid",
        Err(Problem::Budget) if lease.target.split.search.is_some() => {
            "The selected vectors exceed the exact search budget"
        }
        Err(Problem::Capability) if lease.target.split.search.is_some() => {
            "Unsupported vector source or unavailable Lance worker"
        }
        Err(Problem::Budget) => "A Parquet shard exceeds the dataset preparation limits",
        Err(Problem::Index(Error::Json(_))) => {
            "Invalid JSON. Use an array of objects or one object per line in JSON Lines."
        }
        Err(Problem::Index(Error::Csv(_))) => {
            "Could not read delimited rows. Check the header, delimiters and field counts."
        }
        Err(Problem::Index(Error::Parquet(_))) => {
            "Could not decode Parquet. Check the shard format and schema at this commit."
        }
        Err(Problem::Index(Error::Arrow(_))) => {
            "Could not convert the columns. Check field types and use consistent scalar values across shards."
        }
        Err(problem) if missing_manifest(&problem) => "A file in this dataset split is missing",
        Err(error) => return Err(error),
    };
    Ok(dataset_jobs::Update::Publish(Receipt::Failed {
        message: message.into(),
    }))
}
