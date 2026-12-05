use std::{
    collections::{HashSet, VecDeque},
    io::{self, Read},
    path::{Path as FsPath, PathBuf},
};

use axum::{
    body::Body,
    http::{HeaderMap, Method},
};
use bytes::Bytes;
use crab_storage::StorageError;
use futures_util::TryStreamExt;
use tokio::{
    io::AsyncWriteExt,
    sync::{Mutex, Notify},
    time::Instant,
};
use uuid::Uuid;

use super::*;
use crate::{
    api::artifact_content::{self, Kind},
    local_disk::StagingDirectory,
};

mod convert;
mod db;
mod profile;
pub(super) use profile::read as read_profile;

const SOURCE_BYTES: u64 = 384 * 1024 * 1024;
const INDEX_BYTES: u64 = 512 * 1024 * 1024;
const PARQUET_BYTES: u64 = 384 * 1024 * 1024;
const PROFILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_QUEUE: usize = 128;
const PART_BYTES: usize = 8 * 1024 * 1024;
const RECEIPT_BYTES: u64 = 4096;
const PREFIX: &str = "v2/derived/dataset-index-v2";

#[derive(Clone, Copy)]
pub(super) enum Format {
    Parquet,
    Delimited(u8),
    Json,
    JsonLines,
}

pub(super) fn format(files: &[String]) -> Option<Format> {
    if !files.is_empty() && files.iter().all(|file| parquet_path(file)) {
        return Some(Format::Parquet);
    }
    let [file] = files else { return None };
    match file.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
        "csv" => Some(Format::Delimited(b',')),
        "tsv" => Some(Format::Delimited(b'\t')),
        "json" => Some(Format::Json),
        "jsonl" | "ndjson" => Some(Format::JsonLines),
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
    #[error("Dataset storage operation failed")]
    Storage(#[from] StorageError),
    #[error("Dataset staging operation failed")]
    Staging(#[from] crate::local_disk::Error),
    #[error("Dataset file operation failed")]
    Io(#[from] io::Error),
    #[error("Dataset SQLite operation failed")]
    Sql(#[from] rusqlite::Error),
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
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct Key {
    repo: Uuid,
    commit: gix_hash::ObjectId,
    config: String,
    split: String,
}

impl Key {
    fn new(repo: &Repository, commit: gix_hash::ObjectId, split: &SplitView<'_>) -> Self {
        Self {
            repo: repo.id,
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
        format!("{PREFIX}/{}/{}/{}", self.repo, self.commit, hash.finalize())
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct Artifact {
    digest: [u8; 32],
    bytes: u64,
}

impl Artifact {
    fn path(&self, key: &Key) -> String {
        format!("{}/{}", key.prefix(), blake3::Hash::from_bytes(self.digest))
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum Receipt {
    Ready {
        rows: u64,
        index: Artifact,
        profile: Artifact,
        parquet: Option<Artifact>,
    },
    Failed {
        message: String,
    },
}

#[derive(Default)]
struct Queue {
    items: VecDeque<Key>,
    pending: HashSet<Key>,
    retry: VecDeque<(Key, Instant)>,
}

#[derive(Default)]
pub(crate) struct IndexService {
    queue: Mutex<Queue>,
    wake: Notify,
    cache: Mutex<VecDeque<(Key, Arc<StagingDirectory>)>>,
    downloads: Mutex<()>,
}

impl IndexService {
    async fn enqueue(&self, key: Key) -> bool {
        let mut queue = self.queue.lock().await;
        if queue.pending.contains(&key) {
            return true;
        }
        queue
            .retry
            .retain(|(_, expiration)| *expiration > Instant::now());
        if queue.pending.len() >= MAX_QUEUE || queue.retry.iter().any(|(failed, _)| failed == &key)
        {
            return false;
        }
        queue.items.push_back(key.clone());
        queue.pending.insert(key);
        self.wake.notify_one();
        true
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

async fn receipt(repo: &Repository, key: &Key) -> Result<Option<Receipt>, Error> {
    let path = repo
        .layout
        .repo_path(&format!("{}/ready.json", key.prefix()));
    match repo.store.get_with_etag_bounded(&path, RECEIPT_BYTES).await {
        Ok((body, _)) => Ok(Some(serde_json::from_slice(&body)?)),
        Err(StorageError::NotFound { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

async fn publish(repo: &Repository, key: &Key, result: &Receipt) -> Result<(), Error> {
    let path = repo
        .layout
        .repo_path(&format!("{}/ready.json", key.prefix()));
    match repo
        .store
        .create_strict(&path, Bytes::from(serde_json::to_vec(result)?))
        .await
    {
        Err(StorageError::StateConflict { .. }) | Ok(()) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

async fn upload(
    repo: &Repository,
    key: &Key,
    staging: &Arc<StagingDirectory>,
    filename: &str,
    maximum: u64,
    cancel: &CancellationToken,
) -> Result<Artifact, Error> {
    let path = staging.path().join(filename);
    let hash_path = path.clone();
    let owner = Arc::clone(staging);
    let cancel_hash = cancel.clone();
    let artifact = tokio::task::spawn_blocking(move || {
        let _owner = owner;
        let mut file = std::fs::File::open(hash_path)?;
        let bytes = file.metadata()?.len();
        if bytes == 0 || bytes > maximum {
            return Err(Error::Input(
                "A derived dataset artifact exceeds its size limit",
            ));
        }
        let mut hash = blake3::Hasher::new();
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
        }
        Ok(Artifact {
            bytes,
            digest: *hash.finalize().as_bytes(),
        })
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
    Ok(artifact)
}

pub(super) async fn resolve(
    server: &Server,
    repo: &Repository,
    params: &Selector,
    cancel: &CancellationToken,
) -> Result<Key, Problem> {
    let data = open(server, repo, Some(exact_revision(&params.rev)?), cancel).await?;
    let selected = data
        .manifest
        .splits()
        .find(|split| split.config == params.config && split.split == params.split);
    data.operation.finish(Ok(())).await?;
    let split = selected.ok_or(app::Error::NotFound)?;
    if !split.viewer {
        return Err(Problem::Unsupported);
    }
    Ok(Key::new(repo, data.snapshot.commit_oid(), &split))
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

async fn pending(server: &Server, principal: &Principal, key: Key) -> Response {
    // Public reads can observe work for the current head. Only an
    // authenticated reader can schedule work for another reachable revision.
    if !principal.is_anonymous() && !server.dataset_indexes.enqueue(key).await {
        return read_admission::busy();
    }
    no_store((
        StatusCode::ACCEPTED,
        [(header::RETRY_AFTER, "5")],
        Json(json!({"state":"pending"})),
    ))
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
    let key = resolve(&server, &repo, &params, &cancel).await?;
    let state = receipt(&repo, &key).await?;
    app::membership(&server, &principal, &repo).await?;
    let response = match state {
        Some(Receipt::Ready { rows, parquet, .. }) => no_store(Json(json!({
            "state": "ready", "commit": key.commit.to_string(), "rows": rows,
            "converted_parquet": parquet.is_some(),
        }))),
        Some(Receipt::Failed { message }) => failed(message),
        None => pending(&server, &principal, key).await,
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
    let state = receipt(&repo, &key).await?;
    app::membership(&server, &principal, &repo).await?;
    let file = match state {
        Some(Receipt::Ready {
            parquet: Some(file),
            ..
        }) => file,
        Some(Receipt::Ready { .. }) => return Err(app::Error::NotFound.into()),
        Some(Receipt::Failed { message }) => return Ok(failed(message)),
        None => return Ok(pending(&server, &principal, key).await),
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
    server: &Server,
    principal: &Principal,
    repo: &Repository,
    key: Key,
    selection: rows::Selection,
    offset: u64,
    length: usize,
    cancel: &CancellationToken,
) -> Result<Response, Problem> {
    let staging = if let Some(staging) = server.dataset_indexes.cached(&key).await {
        staging
    } else {
        match receipt(repo, &key).await? {
            Some(Receipt::Ready { index, .. }) => {
                server
                    .dataset_indexes
                    .load(server, repo, &key, &index, cancel)
                    .await?
            }
            Some(Receipt::Failed { message }) => return Ok(failed(message)),
            None => return Ok(pending(server, principal, key).await),
        }
    };
    let query_cancel = cancel.clone();
    let (rows, next_offset) = tokio::task::spawn_blocking(move || {
        db::page(
            &staging.path().join("rows.sqlite"),
            selection,
            offset,
            length,
            query_cancel,
        )
    })
    .await
    .map_err(Error::from)??;
    app::membership(server, principal, repo).await?;
    Ok(no_store(Json(json!({
        "commit": key.commit.to_string(), "config": key.config, "split": key.split,
        "rows": rows, "next_offset": next_offset,
    }))))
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
        Method::GET,
        &HeaderMap::new(),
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
    cancel: &CancellationToken,
) -> Result<(Arc<StagingDirectory>, Vec<PathBuf>, Format), Problem> {
    let split = data
        .manifest
        .splits()
        .find(|split| split.config == key.config && split.split == key.split)
        .ok_or(app::Error::NotFound)?;
    let format = format(split.files).ok_or(Problem::Unsupported)?;
    let mut sources = Vec::new();
    let mut size = 0u64;
    for file in split.files {
        let path = dataset_path(file)?;
        let metadata = data.snapshot.blob_metadata(&path, &data.operation).await?;
        let logical = metadata
            .logical_size
            .filter(|_| metadata.kind == EntryKind::Blob)
            .ok_or(Error::Input("Dataset sources must be regular files"))?;
        size = size
            .checked_add(logical)
            .filter(|value| *value <= SOURCE_BYTES)
            .ok_or(Error::Input(
                "Split exceeds the background source size limit",
            ))?;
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
    Ok((staging, paths, format))
}

async fn build(
    server: &Server,
    repo: &Repository,
    key: &Key,
    cancel: &CancellationToken,
) -> Result<(), Problem> {
    if receipt(repo, key).await?.is_some() {
        return Ok(());
    }
    let data = open(server, repo, Some(Revision::Commit(key.commit)), cancel).await?;
    let result = stage(server, repo, key, &data, cancel).await;
    data.operation.finish(Ok(())).await?;
    let result = match result {
        Ok((staging, paths, format)) => {
            let directory = Arc::clone(&staging);
            let worker_cancel = cancel.clone();
            match tokio::task::spawn_blocking(move || {
                db::build(directory.path(), &paths, format, &worker_cancel)
            })
            .await
            .map_err(Error::from)?
            {
                Ok(rows) => {
                    let index =
                        upload(repo, key, &staging, "rows.sqlite", INDEX_BYTES, cancel).await?;
                    let profile =
                        upload(repo, key, &staging, "profile.json", PROFILE_BYTES, cancel).await?;
                    let parquet = if matches!(format, Format::Parquet) {
                        None
                    } else {
                        Some(
                            upload(
                                repo,
                                key,
                                &staging,
                                "converted.parquet",
                                PARQUET_BYTES,
                                cancel,
                            )
                            .await?,
                        )
                    };
                    Ok(Receipt::Ready {
                        rows,
                        index,
                        profile,
                        parquet,
                    })
                }
                Err(error) => Err(error.into()),
            }
        }
        Err(error) => Err(error),
    };
    let receipt = match result {
        Ok(receipt) => receipt,
        Err(Problem::Index(Error::Input(message))) => Receipt::Failed {
            message: message.into(),
        },
        Err(Problem::Index(Error::Json(_) | Error::Csv(_) | Error::Parquet(_))) => {
            Receipt::Failed {
                message: "Dataset source could not be read or converted".into(),
            }
        }
        Err(problem) if missing_manifest(&problem) => Receipt::Failed {
            message: "A file in this dataset split is missing".into(),
        },
        Err(error) => return Err(error),
    };
    if cancel.is_cancelled() {
        return Err(Error::Cancelled.into());
    }
    // The descriptor is the visibility boundary. A reader can only open a
    // digest-addressed artifacts after the entire split has finished uploading.
    publish(repo, key, &receipt).await?;
    Ok(())
}

async fn discover_heads(server: &Server) {
    for repo in server.repositories.values() {
        let cancel = server.cancellation.child_token();
        let _guard = cancel.clone().drop_guard();
        let window = async {
            let data = open(server, &repo, None, &cancel).await?;
            data.operation.finish(Ok(())).await?;
            for split in data.manifest.splits().filter(|split| split.viewer) {
                let key = Key::new(&repo, data.snapshot.commit_oid(), &split);
                if receipt(&repo, &key).await?.is_none()
                    && !server.dataset_indexes.enqueue(key).await
                {
                    break;
                }
            }
            Ok::<_, Problem>(())
        };
        tokio::select! {
            () = cancel.cancelled() => return,
            _ = tokio::time::timeout(DEADLINE, window) => {},
        }
    }
}

pub(crate) async fn run(server: Arc<Server>) -> crate::Result<()> {
    let mut refresh = tokio::time::interval(Duration::from_secs(15));
    refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = server.cancellation.cancelled() => return Ok(()),
            _ = refresh.tick() => discover_heads(&server).await,
            _ = server.dataset_indexes.wake.notified() => {},
        }
        for _ in 0..8 {
            let Some(key) = server.dataset_indexes.queue.lock().await.items.pop_front() else {
                break;
            };
            let cancel = server.cancellation.child_token();
            let _guard = cancel.clone().drop_guard();
            let work = async {
                let _permit = server
                    .maintenance_admission
                    .clone()
                    .acquire_owned()
                    .await
                    .map_err(|_| Error::Cancelled)?;
                if let Some(repo) = server
                    .repositories
                    .values()
                    .into_iter()
                    .find(|repo| repo.id == key.repo)
                {
                    build(&server, &repo, &key, &cancel).await?;
                }
                Ok::<_, Problem>(())
            };
            let result = tokio::select! {
                () = cancel.cancelled() => return Ok(()),
                result = tokio::time::timeout(Duration::from_secs(300), work) => result,
            };
            let mut state = server.dataset_indexes.queue.lock().await;
            state.pending.remove(&key);
            if !matches!(&result, Ok(Ok(()))) {
                tracing::debug!(repository_id = %key.repo, commit = %key.commit, ?result, "Dataset indexing deferred");
                state
                    .retry
                    .retain(|(_, expiration)| *expiration > Instant::now());
                if state.retry.len() == MAX_QUEUE {
                    state.retry.pop_front();
                }
                state
                    .retry
                    .push_back((key, Instant::now() + Duration::from_secs(30)));
            }
        }
        if !server.dataset_indexes.queue.lock().await.items.is_empty() {
            server.dataset_indexes.wake.notify_one();
        }
    }
}
