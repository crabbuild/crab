//! Xet uploads waiting for the commit that adds their files.
//!
//! `hf_xet` uploads a file's xorbs and a shard naming its recipe before the
//! commit that adds it. Staging keeps both in object storage, apart from every
//! repository layout, and a commit rebuilds each file it adds from them and
//! checks its SHA-256 before anything publishes.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    routing::post,
};
use crab_coordination::read_retention_runtime::RetainedRead;
use crab_metadata::capsule_protocol::{MAX_CATALOG_BYTES, PointerCatalogLookup, XorbCatalogEntry};
use crab_remote::prepare::{HydratedSource, NativeSource, PreparedContent};
use crab_storage::{
    StorageError, StorageObservation, StorageObserver, StorageOperation, Store, StoreLayout,
};
use crab_xet::{
    hash::{MerkleHash, compute_data_hash},
    shard::MDBFileInfo,
    shard_parse,
    xorb::{frames, parser::XorbParser},
};
use object_store::path::Path as ObjectPath;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::io::AsyncWriteExt as _;
use uuid::Uuid;

use super::{
    Hub, HubError, copies, hub,
    xet::{Scope, authorize, file_hash, now},
};
use crate::{
    api::artifact_content::Capture, local_disk, repository::Repository, server::Server,
    storage_root::StorageRoot,
};

mod quota;
mod sweep;

#[derive(Default)]
struct RebuildReads {
    requests: AtomicU64,
    lists: AtomicU64,
    bytes: AtomicU64,
}

impl StorageObserver for RebuildReads {
    fn started(&self, operation: StorageOperation) {
        self.requests.fetch_add(1, Ordering::Relaxed);
        if operation == StorageOperation::List {
            self.lists.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn finished(&self, observation: StorageObservation) {
        self.bytes
            .fetch_add(observation.bytes_read, Ordering::Relaxed);
    }
}

impl RebuildReads {
    fn report(&self, logical_bytes: u64) {
        tracing::debug!(
            logical_bytes,
            requests = self.requests.load(Ordering::Relaxed),
            listings = self.lists.load(Ordering::Relaxed),
            origin_bytes = self.bytes.load(Ordering::Relaxed),
            "Hub Xet reconstruction storage reads"
        );
    }
}

pub(crate) use sweep::sweep;

/// Queue uploads on this process before competing for the durable lease.
#[derive(Default)]
pub(super) struct Queues(Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<()>>>>);

impl Queues {
    fn repository(&self, id: Uuid) -> Result<Arc<tokio::sync::Mutex<()>>, HubError> {
        let mut queues = self.0.lock().map_err(|_| HubError::unavailable())?;
        Ok(Arc::clone(queues.entry(id).or_default()))
    }
}

/// The largest xorb upload, in Xet frames.
pub(super) const MAX_XORB_UPLOAD: usize = 128 * 1024 * 1024;
/// The largest shard upload.
const MAX_SHARD_UPLOAD: usize = 64 * 1024 * 1024;
/// Where uploads wait for their commit, under the server's storage root.
const STAGING: &str = ".crab/http-server/v1/hugging-face-uploads";
const STAGING_LOCKS: &str = ".crab/http-server/v1/hugging-face-upload-locks";
/// Local staging for Xet framing, shards, and the chunker's recipes.
const XET_OVERHEAD_BYTES: u64 = 16 * 1024 * 1024;

pub(super) fn routes() -> Router<Hub> {
    Router::new()
        .route(
            "/xet/{repository}/v1/xorbs/{prefix}/{hash}",
            post(upload_xorb),
        )
        .route("/xet/{repository}/v1/shards", post(upload_shard))
}

#[cfg(all(test, unix))]
pub(crate) async fn has_staged_xorb(
    root: &crate::storage_root::StorageRoot,
    repository: Uuid,
) -> bool {
    use futures_util::StreamExt as _;
    let prefix = root.path(&format!("{STAGING}/{repository}/xorbs"));
    root.store
        .list_stream(&prefix)
        .next()
        .await
        .transpose()
        .unwrap()
        .is_some()
}

#[cfg(all(test, unix))]
pub(crate) async fn staged_xorb_bytes(root: &StorageRoot, repository: Uuid) -> u64 {
    use futures_util::TryStreamExt as _;
    root.store
        .list_stream(&root.path(&format!("{STAGING}/{repository}/xorbs")))
        .try_fold(0, |total, object| async move { Ok(total + object.size) })
        .await
        .unwrap()
}

/// Uploads waiting in object storage for the commit that names them. Each
/// staged shard's files are indexed by SHA-256, the name a commit uses.
struct Staging {
    store: Store,
    prefix: String,
    lock_prefix: String,
}

type RecipeBatch = Option<(MerkleHash, BTreeMap<String, MDBFileInfo>)>;

impl Staging {
    fn open(server: &Server, repository: Uuid) -> Result<Self, HubError> {
        let root = server
            .catalog()
            .ok_or_else(HubError::unavailable)?
            .root()
            .clone();
        Ok(Self::for_repository(&root, repository))
    }

    fn for_repository(root: &StorageRoot, repository: Uuid) -> Self {
        Self {
            prefix: root.path(&format!("{STAGING}/{repository}")).to_string(),
            lock_prefix: root
                .path(&format!("{STAGING_LOCKS}/{repository}"))
                .to_string(),
            store: root.store.clone(),
        }
    }

    fn path(&self, kind: &str, name: &str) -> ObjectPath {
        ObjectPath::from(format!("{}/{kind}/{name}", self.prefix))
    }

    fn retention(&self, path: &ObjectPath) -> Option<i64> {
        let prefix = ObjectPath::from(self.prefix.as_str());
        sweep::retention(path.prefix_match(&prefix)?.next()?.as_ref())
    }

    /// The recipe of the most recently staged file with this SHA-256.
    async fn recipe(
        &self,
        sha256: &str,
        last: &mut RecipeBatch,
    ) -> Result<Option<MDBFileInfo>, HubError> {
        let mut records = self
            .store
            .list_prefix(&self.path("files", sha256))
            .await
            .map_err(HubError::storage)?;
        records.sort_by_key(|record| std::cmp::Reverse(record.last_modified));
        for record in records {
            let Some(hash) = record
                .location
                .filename()
                .and_then(|name| MerkleHash::from_hex(name).ok())
            else {
                continue;
            };
            if let Some((cached, recipes)) = last
                && *cached == hash
            {
                if let Some(recipe) = recipes.remove(sha256) {
                    return Ok(Some(recipe));
                }
                continue;
            }
            // A shard can register many files in the same commit. Keep one
            // parsed shard at a time and release it before decoding xorbs.
            *last = None;
            let bytes = match self
                .store
                .get_with_etag_bounded(&self.path("shards", &hash.hex()), MAX_SHARD_UPLOAD as u64)
                .await
            {
                Ok((bytes, _)) => bytes,
                // The sweep removed the shard before its index entry.
                Err(StorageError::NotFound { .. }) => continue,
                Err(error) => return Err(HubError::storage(error)),
            };
            let mut recipes = tokio::task::spawn_blocking(move || {
                let mut recipes = BTreeMap::new();
                for file in shard_parse::extract_file_infos(&bytes).unwrap_or_default() {
                    if let Some(extension) = &file.metadata_ext {
                        recipes.entry(extension.sha256.hex()).or_insert(file);
                    }
                }
                recipes
            })
            .await
            .map_err(|_| HubError::internal("Reading a shard failed"))?;
            let recipe = recipes.remove(sha256);
            *last = Some((hash, recipes));
            if recipe.is_some() {
                return Ok(recipe);
            }
        }
        Ok(None)
    }

    /// A staged xorb in Crab's format, if this repository's uploads hold it.
    async fn xorb(&self, hash: &MerkleHash) -> Result<Option<Bytes>, HubError> {
        match self
            .store
            .get_with_etag_bounded(&self.path("xorbs", &hash.hex()), MAX_XORB_UPLOAD as u64)
            .await
        {
            Ok((bytes, _)) => Ok(Some(bytes)),
            Err(StorageError::NotFound { .. }) => Ok(None),
            Err(error) => Err(HubError::storage(error)),
        }
    }
}

/// Stages an uploaded xorb after checking that its chunks hash to its name.
async fn upload_xorb(
    State(hub): State<Hub>,
    Path((id, _prefix, hash)): Path<(Uuid, String, String)>,
    headers: HeaderMap,
    request: Request,
) -> Result<Json<Value>, HubError> {
    let owner = request
        .extensions()
        .get::<Arc<crate::server::http::owner::Admission>>()
        .cloned();
    let (repository, _) = authorize(&hub, &headers, id, owner.clone(), Scope::Write).await?;
    let hash = file_hash(&hash)?;
    let staging = Staging::open(&hub.server, repository.id)?;
    let (permit, body) = hub
        .server
        .hub_writes
        .read(&hub.server, "xorb", request, MAX_XORB_UPLOAD)
        .await?;
    let request_bytes = body.len();
    let parsing = Arc::clone(&permit);
    let xorb = tokio::task::spawn_blocking(move || {
        let _permit = parsing;
        frames::crab_xorb_from_frames(&body, &hash)
    })
    .await
    .map_err(|_| HubError::internal("Reading the xorb failed"))?
    .map_err(|error| HubError::bad_request(format!("The xorb is invalid: {error}")))?;
    let path = staging.path("xorbs", &hash.hex());
    let cancel = hub.server.cancellation.clone();
    let authority = hub.clone();
    let queue = hub.staging.repository(id)?;
    let inserted = hub
        .server
        .receives
        .spawn(async move {
            let _permit = permit;
            let _turn = tokio::select! {
                () = cancel.cancelled() => return Err(HubError::unavailable()),
                turn = queue.lock() => turn,
            };
            staging
                .put_staged(vec![(path, Bytes::from(xorb))], &cancel, async move {
                    authorize(&authority, &headers, id, owner, Scope::Write)
                        .await
                        .map(|_| ())
                })
                .await
        })
        .await
        .map_err(|_| HubError::unavailable())??;
    tracing::debug!(request_bytes, inserted, "Hub Xet upload body verified");
    Ok(Json(json!({"was_inserted": inserted})))
}

/// Stages an uploaded shard and indexes its files by SHA-256, so a commit
/// finds the recipe of every file it adds. A commit rebuilds and verifies
/// each file, so the shard itself is not trusted.
async fn upload_shard(
    State(hub): State<Hub>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    request: Request,
) -> Result<Json<Value>, HubError> {
    let owner = request
        .extensions()
        .get::<Arc<crate::server::http::owner::Admission>>()
        .cloned();
    let (repository, _) = authorize(&hub, &headers, id, owner.clone(), Scope::Write).await?;
    let staging = Staging::open(&hub.server, repository.id)?;
    let (permit, body) = hub
        .server
        .hub_writes
        .read(&hub.server, "shard", request, MAX_SHARD_UPLOAD)
        .await?;
    let parsing = Arc::clone(&permit);
    let parsed = body.clone();
    let (hash, files) = tokio::task::spawn_blocking(move || {
        let _permit = parsing;
        let files = shard_parse::extract_file_infos(&parsed)?;
        Ok::<_, crab_xet::error::XetError>((compute_data_hash(&parsed), files))
    })
    .await
    .map_err(|_| HubError::internal("Reading the shard failed"))?
    .map_err(|error| HubError::bad_request(format!("The shard is invalid: {error}")))?;
    let name = hash.hex();
    // Only files the client hashed with SHA-256 can be committed.
    let index: BTreeSet<_> = files
        .into_iter()
        .filter_map(|file| {
            let extension = file.metadata_ext?;
            Some(staging.path("files", &format!("{}/{name}", extension.sha256.hex())))
        })
        .collect();
    let mut objects = vec![(staging.path("shards", &name), body)];
    objects.extend(index.into_iter().map(|path| (path, Bytes::new())));
    let cancel = hub.server.cancellation.clone();
    let authority = hub.clone();
    let queue = hub.staging.repository(id)?;
    hub.server
        .receives
        .spawn(async move {
            let _permit = permit;
            let _turn = tokio::select! {
                () = cancel.cancelled() => return Err(HubError::unavailable()),
                turn = queue.lock() => turn,
            };
            staging
                .put_staged(objects, &cancel, async move {
                    authorize(&authority, &headers, id, owner, Scope::Write)
                        .await
                        .map(|_| ())
                })
                .await
        })
        .await
        .map_err(|_| HubError::unavailable())??;
    Ok(Json(json!({"result": 1})))
}

/// The files a commit adds from Xet uploads, rebuilt in local staging.
pub(super) struct Uploads {
    files: BTreeMap<[u8; 32], Upload>,
    staging: Option<local_disk::StagingDirectory>,
    pub(super) copies: copies::Resolved,
}

pub(super) struct Rebuilt {
    pub(super) path: PathBuf,
    pub(super) size: u64,
    expected_hash: Option<[u8; 32]>,
}

pub(super) enum Upload {
    Xet(Rebuilt),
    Lfs(u64),
    Published(crab_types::pointer::Pointer),
}

impl Uploads {
    pub(super) fn has_native_content(&self) -> bool {
        self.files
            .values()
            .any(|file| matches!(file, Upload::Xet(_) | Upload::Published(_)))
    }

    /// Rebuilds and hashes Xet files, or verifies the native LFS payload of
    /// files transferred through the LFS batch protocol.
    pub(super) async fn rebuild(
        hub: &Hub,
        principal: &crate::auth::Principal,
        repository: &Repository,
        wanted: BTreeMap<[u8; 32], Option<u64>>,
    ) -> Result<Self, HubError> {
        if wanted.is_empty() {
            return Ok(Self {
                files: BTreeMap::new(),
                staging: None,
                copies: copies::Resolved::default(),
            });
        }
        let server = &hub.server;
        let mut copies = copies::resolve(
            hub,
            principal,
            repository,
            wanted
                .iter()
                .filter_map(|(sha256, size)| size.is_none().then_some(*sha256))
                .collect(),
        )
        .await?;
        let reads = Arc::new(RebuildReads::default());
        let mut staged = Staging::open(server, repository.id)?;
        staged.store = staged.store.with_storage_observer(reads.clone());
        let lfs =
            crab_lfs::LfsObjectStore::new(repository.store.clone(), &repository.config.prefix);
        let mut recipes = Vec::new();
        let mut last_shard = None;
        let mut files = BTreeMap::new();
        for (sha256, size) in wanted {
            if let Some(pointer) = copies.pointers.get(&sha256) {
                files.insert(sha256, Upload::Published(pointer.clone()));
                continue;
            }
            if copies.mixed.contains_key(&sha256) {
                continue;
            }
            let hex = hub::hex(&sha256);
            let missing = || {
                HubError::bad_request(format!(
                    "No verified upload holds the file with SHA-256 {hex}; upload it again"
                ))
            };
            // The stock copy operation sends only the object's SHA-256.
            // Prefer a verified destination object over an older Xet recipe.
            let copied_size = if size.is_none() {
                match lfs.head(&sha256).await {
                    Ok(object) => Some(object.size),
                    Err(crab_lfs::LfsError::Storage {
                        source: StorageError::NotFound { .. },
                    }) => None,
                    Err(error) => {
                        tracing::error!(%error, "Hugging Face LFS lookup failed");
                        return Err(HubError::internal(
                            "The uploaded file could not be verified",
                        ));
                    }
                }
            } else {
                None
            };
            if copied_size.is_none()
                && let Some(recipe) = staged.recipe(&hex, &mut last_shard).await?
            {
                if size.is_some_and(|size| size != recipe.file_size()) {
                    return Err(HubError::bad_request(
                        "A large file's size does not match its upload",
                    ));
                }
                recipes.push((sha256, recipe));
                continue;
            }
            let size = copied_size.or(size).ok_or_else(missing)?;
            match lfs.verify_size(&sha256, size).await {
                Ok(()) => {
                    files.insert(sha256, Upload::Lfs(size));
                }
                Err(
                    crab_lfs::LfsError::ObjectMissing { .. }
                    | crab_lfs::LfsError::ObjectCorrupt { .. },
                ) => return Err(missing()),
                Err(error) => {
                    tracing::error!(%error, "Hugging Face LFS validation failed");
                    return Err(HubError::internal(
                        "The uploaded file could not be verified",
                    ));
                }
            }
        }
        drop(last_shard);
        if recipes.is_empty() && copies.mixed.is_empty() {
            reads.report(0);
            return Ok(Self {
                files,
                staging: None,
                copies,
            });
        }
        // Rebuilt content, then the Crab artifacts that hold it again at most.
        let total = recipes
            .iter()
            .map(|(_, recipe)| recipe.file_size())
            .chain(copies.mixed.values().map(|copy| copy.recipe.file_size()))
            .fold(0_u64, u64::saturating_add);
        let budget = total.saturating_mul(3).saturating_add(XET_OVERHEAD_BYTES);
        let staging = server
            .local_staging
            .create(budget, &server.cancellation)
            .await
            .map_err(staging_error)?;
        let mut xorb = None;
        let mut origin = None;
        let mut foreign = HashMap::new();
        for (index, (sha256, recipe)) in recipes.into_iter().enumerate() {
            let path = staging.path().join(format!("upload-{index}"));
            rebuild(
                ReconstructionSource::Upload {
                    staged: &staged,
                    reads: &reads,
                    origin: &mut origin,
                    foreign: &mut foreign,
                    hub,
                    principal,
                    repository,
                },
                &recipe,
                &path,
                &sha256,
                &mut xorb,
            )
            .await?;
            files.insert(
                sha256,
                Upload::Xet(Rebuilt {
                    path,
                    size: recipe.file_size(),
                    expected_hash: None,
                }),
            );
        }
        for (index, (sha256, copy)) in std::mem::take(&mut copies.mixed).into_iter().enumerate() {
            let path = staging.path().join(format!("copy-{index}"));
            rebuild(
                ReconstructionSource::Copy(&copy, &reads),
                &copy.recipe,
                &path,
                &sha256,
                &mut None,
            )
            .await?;
            files.insert(
                sha256,
                Upload::Xet(Rebuilt {
                    path,
                    size: copy.recipe.file_size(),
                    expected_hash: Some(copy.file_hash),
                }),
            );
        }
        reads.report(total);
        Ok(Self {
            files,
            staging: Some(staging),
            copies,
        })
    }

    pub(super) fn file(&self, sha256: &[u8; 32]) -> Result<&Upload, HubError> {
        self.files
            .get(sha256)
            .ok_or_else(|| HubError::internal("An upload was not rebuilt"))
    }

    /// Chunks the files a commit stores as Crab files into native artifacts,
    /// replacing any earlier preparation.
    pub(super) async fn prepare(
        &self,
        server: &Server,
        wanted: &BTreeSet<[u8; 32]>,
    ) -> Result<Prepared, HubError> {
        let staging = self
            .staging
            .as_ref()
            .ok_or_else(|| HubError::internal("An upload was not rebuilt"))?;
        let mut sources = Vec::with_capacity(wanted.len());
        let mut total = 0_u64;
        for sha256 in wanted {
            let Upload::Xet(file) = self.file(sha256)? else {
                return Err(HubError::internal("An Xet upload was not rebuilt"));
            };
            total = total.saturating_add(file.size);
            sources.push(NativeSource::Hydrated(HydratedSource {
                path: file.path.clone(),
                descriptor: None,
                size: file.size,
                expected_hash: file.expected_hash,
            }));
        }
        let directory = staging.path().join("prepared");
        match tokio::fs::remove_dir_all(&directory).await {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(io_error(error));
            }
            _ => {}
        }
        tokio::fs::create_dir(&directory).await.map_err(io_error)?;
        let cancel = server.cancellation.child_token();
        let budget = total.saturating_mul(2).saturating_add(XET_OVERHEAD_BYTES);
        let (content, pointers) =
            crab_remote::prepare::prepare_native_content(&sources, &directory, budget, &cancel)
                .await
                .map_err(|error| {
                    tracing::error!(error = ?error, "Hugging Face Crab content preparation failed");
                    HubError::internal("The content could not be prepared as a Crab file")
                })?;
        Ok(Prepared {
            files: wanted.clone(),
            content,
            pointers: wanted.iter().copied().zip(pointers).collect(),
        })
    }
}

/// The repository's current committed recipes, held through reconstruction.
struct PublishedXorbs {
    lookup: PointerCatalogLookup,
    retained: RetainedRead,
}

impl PublishedXorbs {
    async fn capture(server: &Server, repository: &Repository) -> Result<Self, HubError> {
        let capture = Capture::observe(server, &repository.layout)
            .await
            .map_err(HubError::content)?;
        let view = repository
            .open_git_view(server)
            .await
            .map_err(HubError::service)?;
        let lookup = view
            .pointer_catalog_lookup(&repository.layout, MAX_CATALOG_BYTES)
            .map_err(HubError::content)?;
        let retained = capture
            .retain(&repository.layout, &view, &lookup)
            .await
            .map_err(HubError::content)?;
        Ok(Self { lookup, retained })
    }

    async fn xorb(
        &self,
        repository: &Repository,
        hash: MerkleHash,
        reads: &Arc<RebuildReads>,
    ) -> Result<Option<Bytes>, HubError> {
        let hash = hash.hex();
        let store = repository.layout.store();
        let _pin = self.retained.pin().map_err(|_| HubError::unavailable())?;
        let catalog = self
            .lookup
            .xorbs(store, std::slice::from_ref(&hash))
            .await
            .map_err(|error| {
                tracing::debug!(%error, "Hugging Face published xorb lookup failed");
                HubError::unavailable()
            })?;
        let Some(entry) = catalog.xorbs().get(&hash) else {
            return Ok(None);
        };
        read_published_xorb(&repository.layout, &hash, entry, reads)
            .await
            .map(Some)
    }
}

async fn read_published_xorb(
    layout: &StoreLayout<Store>,
    hash: &str,
    entry: &XorbCatalogEntry,
    reads: &Arc<RebuildReads>,
) -> Result<Bytes, HubError> {
    let (bytes, _) = layout
        .store()
        .clone()
        .with_storage_observer(reads.clone())
        .get_with_etag_bounded(
            &layout.xorb_path(hash),
            entry.encoded_size().min(MAX_XORB_UPLOAD as u64),
        )
        .await
        .map_err(HubError::storage)?;
    let expected_size = entry.encoded_size();
    let expected_digest = entry.body_digest().to_owned();
    tokio::task::spawn_blocking(move || {
        if bytes.len() as u64 != expected_size
            || blake3::hash(&bytes).to_hex().as_str() != expected_digest
        {
            return Err(HubError::internal(
                "A published xorb failed integrity verification",
            ));
        }
        Ok(bytes)
    })
    .await
    .map_err(|_| HubError::internal("Verifying a published xorb failed"))?
}

enum ReconstructionSource<'a> {
    Upload {
        staged: &'a Staging,
        reads: &'a Arc<RebuildReads>,
        origin: &'a mut Option<PublishedXorbs>,
        foreign: &'a mut HashMap<Uuid, PublishedXorbs>,
        hub: &'a Hub,
        principal: &'a crate::auth::Principal,
        repository: &'a Repository,
    },
    Copy(&'a copies::MixedCopy, &'a Arc<RebuildReads>),
}

impl ReconstructionSource<'_> {
    async fn xorb(&mut self, hash: MerkleHash) -> Result<Bytes, HubError> {
        match self {
            Self::Upload {
                staged,
                reads,
                origin,
                foreign,
                hub,
                principal,
                repository,
            } => {
                // hf_xet can reuse an uploaded xorb for three weeks.
                if let Some(bytes) = staged.xorb(&hash).await? {
                    return Ok(bytes);
                }
                if origin.is_none() {
                    **origin = Some(PublishedXorbs::capture(&hub.server, repository).await?);
                }
                if let Some(bytes) = origin
                    .as_ref()
                    .ok_or_else(HubError::unavailable)?
                    .xorb(repository, hash, reads)
                    .await?
                {
                    return Ok(bytes);
                }
                let missing = || {
                    HubError::bad_request(
                        "An upload references a xorb without current repository access; upload it again",
                    )
                };
                let source = super::dedup::source_for_offer(hub, principal, repository, hash)
                    .await?
                    .ok_or_else(missing)?;
                let capture = match foreign.entry(source.id) {
                    std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(PublishedXorbs::capture(&hub.server, &source).await?)
                    }
                };
                capture
                    .xorb(&source, hash, reads)
                    .await?
                    .ok_or_else(missing)
            }
            Self::Copy(copy, reads) => {
                let hash = hash.hex();
                copy.pin.ensure_valid().map_err(super::dedup::index_error)?;
                let entry = copy
                    .catalog
                    .xorbs()
                    .get(&hash)
                    .ok_or_else(|| HubError::internal("The copy recipe's xorb is missing"))?;
                let bytes = read_published_xorb(&copy.layout, &hash, entry, reads).await?;
                copy.pin.ensure_valid().map_err(super::dedup::index_error)?;
                Ok(bytes)
            }
        }
    }
}

/// Writes one uploaded file from its recipe's xorb chunks and verifies it.
async fn rebuild(
    mut source: ReconstructionSource<'_>,
    recipe: &MDBFileInfo,
    path: &std::path::Path,
    sha256: &[u8; 32],
    last: &mut Option<(MerkleHash, Arc<XorbParser>)>,
) -> Result<(), HubError> {
    let mismatch = || HubError::bad_request("An uploaded file does not match its recipe");
    let mut file =
        tokio::io::BufWriter::new(tokio::fs::File::create(path).await.map_err(io_error)?);
    let mut digest = Sha256::new();
    let mut remaining = recipe.file_size();
    for segment in &recipe.segments {
        let xorb = match last.as_ref() {
            Some((hash, xorb)) if *hash == segment.xorb_hash => Arc::clone(xorb),
            _ => {
                *last = None;
                let bytes = source.xorb(segment.xorb_hash).await?;
                let xorb = tokio::task::spawn_blocking(move || XorbParser::parse(bytes))
                    .await
                    .map_err(|_| HubError::internal("Reading a xorb failed"))?
                    .map_err(|_| HubError::internal("A staged xorb is malformed"))?;
                let xorb = Arc::new(xorb);
                *last = Some((segment.xorb_hash, Arc::clone(&xorb)));
                xorb
            }
        };
        const DECODE_BATCH: u64 = 8 * 1024 * 1024;
        let (mut start, end) = (segment.chunk_index_start, segment.chunk_index_end);
        if start > end || end > xorb.num_chunks() {
            return Err(mismatch());
        }
        let mut segment_remaining = u64::from(segment.unpacked_segment_bytes);
        while start < end {
            let mut batch_end = start;
            let mut declared = 0;
            while batch_end < end {
                let chunk = xorb.chunk_meta(batch_end).map_err(|_| mismatch())?;
                let next = declared + u64::from(chunk.uncompressed_len);
                if next > DECODE_BATCH && batch_end != start {
                    break;
                }
                declared = next;
                batch_end += 1;
            }
            segment_remaining = segment_remaining
                .checked_sub(declared)
                .ok_or_else(mismatch)?;
            remaining = remaining.checked_sub(declared).ok_or_else(mismatch)?;
            let parser = Arc::clone(&xorb);
            let (bytes, _) =
                tokio::task::spawn_blocking(move || parser.get_chunk_range_bytes(start, batch_end))
                    .await
                    .map_err(|_| HubError::internal("Reading a xorb failed"))?
                    .map_err(|_| mismatch())?;
            digest.update(&bytes);
            file.write_all(&bytes).await.map_err(io_error)?;
            start = batch_end;
        }
        if segment_remaining != 0 {
            return Err(mismatch());
        }
    }
    if remaining != 0 {
        return Err(mismatch());
    }
    file.flush().await.map_err(io_error)?;
    if digest.finalize().as_slice() != sha256 {
        return Err(HubError::bad_request(
            "An uploaded file does not match its SHA-256",
        ));
    }
    Ok(())
}

/// Native Crab artifacts for a set of uploaded files.
pub(super) struct Prepared {
    pub(super) files: BTreeSet<[u8; 32]>,
    pub(super) content: PreparedContent,
    pub(super) pointers: BTreeMap<[u8; 32], Vec<u8>>,
}

fn staging_error(error: local_disk::Error) -> HubError {
    match error {
        local_disk::Error::TooLarge => HubError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "The upload exceeds this server's staging capacity",
        ),
        local_disk::Error::Busy(_) => HubError::unavailable(),
        error => {
            tracing::error!(error = ?error, "Hugging Face upload staging failed");
            HubError::internal("Upload staging is unavailable")
        }
    }
}

fn io_error(error: std::io::Error) -> HubError {
    tracing::error!(%error, "Hugging Face upload staging failed");
    HubError::internal("Upload staging failed")
}
