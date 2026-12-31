//! A native Iceberg REST catalog for catalog repositories.
//!
//! A catalog binds to one repository and one ref through its prefix
//! ([`names::prefix`]). Namespaces and table pointers live in the ref's Git
//! tree below [`tree::ROOT`], and every catalog change publishes one Git
//! commit through native publication, so branch protection, rulesets, and
//! archive state apply as they do to a push. Table data and metadata files
//! live in the repository's table storage, which engines reach through the S3
//! listener as `s3://<repository id>--tables/` (`src/s3/tables.rs`). Requests
//! sign with an account's S3 access key, so the catalog serves only with
//! `[s3]`. `docs/architecture/iceberg-tables.md` records the design.
//!
//! Keyed mutations recover through the Repository Cell and Git publication
//! receipt. Table storage accepts create-only writes, including multipart.
//! Snapshot expiration retains immutable files for earlier Git revisions.

mod append;
pub(crate) mod browser;
mod commit;
mod dependencies;
mod error;
mod handlers;
pub(crate) mod maintenance;
mod manifest_cache;
mod names;
mod pagination;
mod pressure;
mod preview;
pub(crate) mod query;
mod replay;
pub(crate) mod scan_plan;
pub(crate) mod scheduler;
mod search;
mod snapshot;
pub(crate) mod tree;
mod views;

use std::{
    collections::HashMap,
    sync::{Arc, PoisonError},
    time::{Duration, SystemTime},
};

use axum::{
    Router,
    extract::Request,
    http::Uri,
    routing::{delete, get, post},
};
use bytes::Bytes;
use crab_remote_git::{
    EntryKind, Error as ReadError, GitPath, OperationContext, OperationKind, Page, PageCursor,
    RemoteGitRepository, RemoteGitSnapshot, Revision, TreeEntry,
};
use crab_server_iceberg_metadata::{self as metadata, primitive};
use crab_storage::{Store, StoreLayout};
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::{
    auth::{
        Principal,
        s3_keys::{SignatureError, SignedRequest},
    },
    repository::Repository,
    server::Server,
};
pub(crate) use error::CatalogError;
use metadata::TableMetadata;
use names::{Namespace, TableName};
use tree::{Marker, Pointer};

const PATH: &str = "/api/iceberg/";
/// Requests the catalog serves at once; more answer 503 and retry.
const REQUEST_CAPACITY: usize = 32;
/// Table file transfers at once. Table traffic has its own pools because a
/// scan issues many range reads and a table write publishes nothing.
const TABLE_READ_CAPACITY: usize = 64;
const TABLE_WRITE_CAPACITY: usize = 8;
/// How long a commit waits for its branch's turn before it fails.
const TURN_WAIT: Duration = Duration::from_secs(30);
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
const BODY_TIMEOUT: Duration = Duration::from_secs(30);
/// The largest metadata file the catalog reads.
const MAX_METADATA_BYTES: u64 = 50 * 1024 * 1024;
/// The most namespaces or tables one listing reads.
const MAX_LISTED: usize = 10_000;
const LIST_PAGE: usize = 1_000;

/// Each branch's commit turn, by repository and branch.
type Turns = HashMap<(Uuid, String), Arc<tokio::sync::Mutex<Option<commit::Published>>>>;

/// Catalog state shared by every request.
pub(crate) struct State {
    cache: Option<std::path::PathBuf>,
    /// One catalog commit at a time per branch, so commits to one branch
    /// queue here instead of racing publication.
    turns: std::sync::Mutex<Turns>,
    append_turns: append::Turns,
    catalogs: search::Catalogs,
    batches: Arc<query::batch::Batches>,
    coordinators: Arc<query::admission::Queue>,
    comparisons: query::compare::Registry,
    jobs: query::jobs::Registry,
    #[cfg(test)]
    stop_after_sql_acceptance: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    group_splits: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    interrupt_merge: std::sync::atomic::AtomicBool,
    pressure: Arc<pressure::Pressure>,
    retained: snapshot::Claims,
    requests: Arc<Semaphore>,
    previews: Arc<Semaphore>,
    pub(crate) queries: Arc<Semaphore>,
    background: Arc<Semaphore>,
    exports: Arc<Semaphore>,
    pub(crate) fleet: Option<scheduler::Fleet>,
    pub(crate) table_reads: Arc<Semaphore>,
    pub(crate) table_writes: Arc<Semaphore>,
}

impl State {
    pub(crate) fn new(
        root: &std::path::Path,
        _capacity: &crate::server::capacity::CellCapacityReport,
    ) -> Self {
        Self {
            cache: Some(root.join("iceberg-manifests.sqlite")),
            turns: std::sync::Mutex::default(),
            append_turns: append::Turns::default(),
            catalogs: Default::default(),
            batches: Default::default(),
            coordinators: Default::default(),
            comparisons: Default::default(),
            jobs: Default::default(),
            #[cfg(test)]
            stop_after_sql_acceptance: Default::default(),
            #[cfg(test)]
            group_splits: Default::default(),
            #[cfg(test)]
            interrupt_merge: Default::default(),
            pressure: Default::default(),
            retained: Default::default(),
            requests: Arc::new(Semaphore::new(REQUEST_CAPACITY)),
            previews: Arc::new(Semaphore::new(4)),
            exports: Arc::new(Semaphore::new(2)),
            queries: Arc::new(Semaphore::new(_capacity.iceberg_slots())),
            // Leave one slot for interactive work on multi-slot hosts.
            background: Arc::new(Semaphore::new(
                _capacity.iceberg_slots().saturating_sub(1).max(1),
            )),
            fleet: None,
            table_reads: Arc::new(Semaphore::new(TABLE_READ_CAPACITY)),
            table_writes: Arc::new(Semaphore::new(TABLE_WRITE_CAPACITY)),
        }
    }

    fn admit(&self) -> Result<tokio::sync::OwnedSemaphorePermit, CatalogError> {
        Arc::clone(&self.requests)
            .try_acquire_owned()
            .map_err(|_| CatalogError::Unavailable("The catalog is busy; retry shortly".to_owned()))
    }

    /// Waits for the branch's turn to commit.
    async fn turn(
        &self,
        repository: Uuid,
        branch: &str,
        keyed: bool,
    ) -> Result<tokio::sync::OwnedMutexGuard<Option<commit::Published>>, CatalogError> {
        let turn = {
            let mut turns = self.turns.lock().unwrap_or_else(PoisonError::into_inner);
            // An entry only this map holds has no commit running or waiting.
            turns.retain(|_, turn| Arc::strong_count(turn) > 1);
            Arc::clone(turns.entry((repository, branch.to_owned())).or_default())
        };
        tokio::time::timeout(TURN_WAIT, turn.lock_owned())
            .await
            .map_err(|_| {
                // A timeout says nothing about a previous attempt with this key.
                // A 409 would invite a new write before checking its receipt.
                if keyed {
                    return CatalogError::Unavailable(
                        "Branch busy. Retry without changing the request or its ID".into(),
                    );
                }
                CatalogError::CommitFailed(
                    "Other commits kept this branch busy; reload the table and retry".to_owned(),
                )
            })
    }
}

pub(crate) fn routes() -> Router<Arc<Server>> {
    use handlers::*;
    Router::new()
        .route("/api/iceberg/v1/config", get(config))
        .route(
            "/api/iceberg/v1/{prefix}/namespaces",
            get(list_namespaces).post(create_namespace),
        )
        .route(
            "/api/iceberg/v1/{prefix}/namespaces/{namespace}",
            get(load_namespace)
                .head(namespace_exists)
                .delete(drop_namespace),
        )
        .route(
            "/api/iceberg/v1/{prefix}/namespaces/{namespace}/properties",
            post(update_namespace),
        )
        .route(
            "/api/iceberg/v1/{prefix}/namespaces/{namespace}/tables",
            get(list_tables).post(create_table),
        )
        .route(
            "/api/iceberg/v1/{prefix}/namespaces/{namespace}/register",
            post(register_table),
        )
        .route(
            "/api/iceberg/v1/{prefix}/namespaces/{namespace}/tables/{table}",
            get(load_table)
                .head(table_exists)
                .post(commit_table)
                .delete(drop_table),
        )
        .route(
            "/api/iceberg/v1/{prefix}/namespaces/{namespace}/tables/{table}/credentials",
            get(load_credentials),
        )
        .route(
            "/api/iceberg/v1/{prefix}/namespaces/{namespace}/tables/{table}/append-turns",
            post(append::acquire),
        )
        .route(
            "/api/iceberg/v1/{prefix}/namespaces/{namespace}/tables/{table}/append-turns/{id}",
            delete(append::release),
        )
        .route("/api/iceberg/v1/{prefix}/tables/rename", post(rename_table))
        .route(
            "/api/iceberg/v1/{prefix}/namespaces/{namespace}/views",
            get(views::list).post(views::create),
        )
        .route(
            "/api/iceberg/v1/{prefix}/namespaces/{namespace}/views/{view}",
            get(views::load)
                .head(views::exists)
                .post(views::update)
                .delete(views::drop_view),
        )
        .route(
            "/api/iceberg/v1/{prefix}/namespaces/{namespace}/register-view",
            post(views::register),
        )
        .route("/api/iceberg/v1/{prefix}/views/rename", post(views::rename))
        .route(
            "/api/iceberg/v1/{prefix}/transactions/commit",
            post(commit_transaction),
        )
        // `authenticate` already bounded the signed body to this size.
        .layer(axum::extract::DefaultBodyLimit::max(MAX_BODY_BYTES))
}

/// Whether a request belongs to the catalog, which authenticates its own
/// requests with [`authenticate`].
pub(crate) fn is_catalog_path(path: &str) -> bool {
    path.starts_with(PATH)
}

/// Verifies a catalog request's SigV4 signature and returns its S3 key's
/// principal. The signature covers the body, so the body is read, within
/// [`MAX_BODY_BYTES`], and put back for the handler.
pub(crate) async fn authenticate(
    server: &Server,
    request: &mut Request,
) -> Result<Principal, CatalogError> {
    if server.s3.is_none() {
        return Err(CatalogError::NotFound(
            "This server has no Iceberg catalog; it serves one with [s3]".to_owned(),
        ));
    }
    let auth = server.auth.as_ref().ok_or_else(|| {
        CatalogError::NotAuthorized("This server has no accounts to sign requests".to_owned())
    })?;
    let body = std::mem::take(request.body_mut());
    let bytes = tokio::time::timeout(BODY_TIMEOUT, axum::body::to_bytes(body, MAX_BODY_BYTES))
        .await
        .map_err(|_| CatalogError::BadRequest("The request body arrived too slowly".to_owned()))?
        .map_err(|_| {
            CatalogError::BadRequest(format!(
                "Catalog requests are limited to {MAX_BODY_BYTES} bytes"
            ))
        })?;
    let signed = SignedRequest {
        method: request.method(),
        uri: request.uri(),
        headers: request.headers(),
        body: &bytes,
    };
    let principal = auth
        .signed_principal(&signed, SystemTime::now())
        .await
        .map_err(|error| match error {
            SignatureError::Unavailable(source) => {
                tracing::warn!(error = %source, "Iceberg catalog key lookup failed");
                CatalogError::Unavailable("Access keys are temporarily unavailable".to_owned())
            }
            error => CatalogError::NotAuthorized(error.to_string()),
        })?;
    if let Some(key) = replay::Key::read(request, &bytes)? {
        request.extensions_mut().insert(key);
    }
    *request.body_mut() = axum::body::Body::from(bytes);
    Ok(principal)
}

/// The repository a catalog request's prefix names, so the request runs on
/// the replica that owns it.
pub(crate) fn routed_repository(server: &Server, uri: &Uri) -> Option<Uuid> {
    let prefix = uri
        .path()
        .strip_prefix("/api/iceberg/v1/")?
        .split('/')
        .next()?;
    let (repository, _) = names::parse_prefix(prefix)?;
    server
        .repositories
        .by_id(repository)
        .map(|repository| repository.id)
}

fn require_write_grant(principal: &Principal, repository: Uuid) -> Result<(), CatalogError> {
    if !principal.can_write(repository) {
        return Err(CatalogError::Forbidden(
            "This key or account cannot write to this repository".to_owned(),
        ));
    }
    Ok(())
}

/// Write admission for table files and catalog commits: repository write
/// access, and a repository that is neither archived nor a read-only mirror.
/// Publication rechecks both for catalog commits; table file writes reach no
/// publication, so this is their only check.
pub(crate) async fn writable(
    server: &Server,
    principal: &Principal,
    repository: &Repository,
) -> Result<(), CatalogError> {
    require_write_grant(principal, repository.id)?;
    if repository.mirror.is_some() {
        return Err(CatalogError::Forbidden(
            "This repository is a read-only mirror".to_owned(),
        ));
    }
    let lifecycle = crate::repository::settings::load_lifecycle(server, repository)
        .await
        .map_err(app_failure)?;
    if lifecycle.archived {
        return Err(CatalogError::Forbidden(
            "This repository is archived and read-only".to_owned(),
        ));
    }
    Ok(())
}

/// Admits `principal` to a repository with its current grant, as S3 object
/// requests are admitted. A repository it cannot read is not found.
pub(crate) async fn admit(
    server: &Server,
    principal: &Principal,
    repository: &Repository,
) -> Result<Principal, CatalogError> {
    let mut reader = principal.clone();
    reader.allow_public_reads();
    let membership = crate::app::membership(server, &reader, repository)
        .await
        .map_err(app_failure)?;
    if !membership.principal.can_read(repository.id) {
        return Err(missing_repository());
    }
    if !membership.s3_access {
        return Err(CatalogError::Forbidden(
            "This organization has turned off S3 access, which its tables use".to_owned(),
        ));
    }
    Ok(membership.principal)
}

fn missing_repository() -> CatalogError {
    CatalogError::NotFound("No readable repository has this catalog".to_owned())
}

fn app_failure(error: crate::app::Error) -> CatalogError {
    match error {
        crate::app::Error::NotFound => missing_repository(),
        error => {
            tracing::warn!(error = %error, "Iceberg catalog admission failed");
            CatalogError::Unavailable("Repository access is temporarily unavailable".to_owned())
        }
    }
}

/// A failed repository service call.
fn service_failure(error: crate::Error) -> CatalogError {
    api_failure(crate::api::ApiError::from(error))
}

/// A failed Git read.
fn read_failure(error: ReadError) -> CatalogError {
    api_failure(crate::api::ApiError::from(error))
}

/// A repository failure, classified as the browser API classifies it.
fn api_failure(error: crate::api::ApiError) -> CatalogError {
    use axum::{http::StatusCode, response::IntoResponse};
    match error.into_response().status() {
        StatusCode::NOT_FOUND => {
            CatalogError::NotFound("The catalog's ref does not exist".to_owned())
        }
        StatusCode::SERVICE_UNAVAILABLE | StatusCode::TOO_MANY_REQUESTS => {
            CatalogError::Unavailable("The repository is busy; retry shortly".to_owned())
        }
        status if status.is_client_error() => {
            CatalogError::BadRequest("The repository cannot serve this catalog request".to_owned())
        }
        _ => CatalogError::Internal("The repository could not be read".to_owned()),
    }
}

fn storage_failure(error: crab_storage::StorageError) -> CatalogError {
    use crab_storage::StorageError;
    match error {
        StorageError::Throttled { .. } | StorageError::NetworkTransient { .. } => {
            CatalogError::Unavailable("Table storage is busy; retry shortly".to_owned())
        }
        error => {
            tracing::error!(error = ?error, "Iceberg table storage failed");
            CatalogError::Internal("Table storage failed".to_owned())
        }
    }
}

/// A catalog request's repository, its admitted principal, and the ref its
/// prefix binds.
pub(super) struct Catalog {
    server: Arc<Server>,
    repository: Arc<Repository>,
    principal: Principal,
    /// A full ref name or a commit ID.
    reference: String,
}

impl Catalog {
    // Correlate admitted requests without exposing credentials, account names,
    // ref names or table paths in operator logs. Scope the actor to one repository.
    fn audit(&self, operation: &'static str, table: Option<Uuid>, success: bool) {
        let actor = self.principal.identity().map(|identity| {
            let mut id = blake3::Hasher::new_derive_key("Crab Iceberg audit actor v1");
            id.update(self.repository.id.as_bytes());
            id.update(&(identity.issuer.len() as u64).to_be_bytes());
            id.update(identity.issuer.as_bytes());
            id.update(identity.subject.as_bytes());
            id.finalize().to_hex().to_string()
        });
        tracing::info!(target: "crab_server::iceberg::audit",
            repository = %self.repository.id, actor = actor.as_deref(), table = ?table,
            operation, success, "Iceberg request");
    }

    async fn open(
        server: Arc<Server>,
        principal: &Principal,
        prefix: &str,
    ) -> Result<Self, CatalogError> {
        let (id, reference) = names::parse_prefix(prefix).ok_or_else(|| {
            CatalogError::NotFound(
                "This catalog prefix is not valid; load the catalog configuration again".to_owned(),
            )
        })?;
        let repository = server
            .repositories
            .by_id(id)
            .ok_or_else(missing_repository)?;
        let principal = admit(&server, principal, &repository).await?;
        Ok(Self {
            server,
            repository,
            principal,
            reference,
        })
    }

    // A queued writer or a recovered receipt can outlive the original grant.
    // Never carry that grant over to a moved repository or a new owner.
    async fn current_access(&self) -> Result<(Arc<Repository>, Principal), CatalogError> {
        let repo = self
            .server
            .repositories
            .by_id(self.repository.id)
            .ok_or_else(missing_repository)?;
        if repo.ownership_epoch != self.repository.ownership_epoch
            || repo.identity != self.repository.identity
            || repo.config.prefix != self.repository.config.prefix
        {
            return Err(missing_repository());
        }
        let principal = admit(&self.server, &self.principal, &repo).await?;
        Ok((repo, principal))
    }

    async fn current_writer(&self) -> Result<Principal, CatalogError> {
        let (repo, principal) = self.current_access().await?;
        writable(&self.server, &principal, &repo).await?;
        Ok(principal)
    }

    /// The branch catalog changes commit to; tags and commits are read-only.
    fn branch(&self) -> Result<&str, CatalogError> {
        if self.reference.starts_with("refs/heads/") {
            return Ok(&self.reference);
        }
        Err(CatalogError::Forbidden(
            "Tags and commits are read-only; configure a branch as the warehouse".to_owned(),
        ))
    }

    /// Pins the catalog's ref for reading.
    async fn read(&self) -> Result<Reader, CatalogError> {
        let revision = Revision::parse(&self.reference).map_err(read_failure)?;
        self.read_revision(&revision).await
    }

    async fn read_revision(&self, revision: &Revision) -> Result<Reader, CatalogError> {
        let cancellation = self.server.cancellation.child_token();
        // Revalidation observes the latest publication, so a read follows
        // every commit that completed before it.
        let git = self
            .repository
            .revalidate(&self.server, &cancellation)
            .await
            .map_err(service_failure)?
            .git;
        Reader::open(
            git,
            OperationKind::Content,
            revision,
            self.repository.id,
            cancellation,
        )
        .await
    }

    async fn metadata(&self, pointer: &Pointer) -> Result<TableMetadata, CatalogError> {
        read_metadata(
            self.repository.id,
            &self.repository.layout,
            pointer,
            &manifest_cache::Index::default(),
        )
        .await
    }
}

/// A failure while a Git read operation is open.
enum Failure {
    Read(ReadError),
    Catalog(CatalogError),
}

impl From<ReadError> for Failure {
    fn from(error: ReadError) -> Self {
        Self::Read(error)
    }
}

impl From<metadata::MetadataError> for Failure {
    fn from(error: metadata::MetadataError) -> Self {
        Self::Catalog(error.into())
    }
}

impl From<CatalogError> for Failure {
    fn from(error: CatalogError) -> Self {
        Self::Catalog(error)
    }
}

impl From<crab_remote::objects::Error> for Failure {
    fn from(error: crab_remote::objects::Error) -> Self {
        match error {
            crab_remote::objects::Error::Remote(error) => Self::Read(error),
            error => {
                tracing::error!(error = ?error, "Iceberg catalog commit could not be built");
                Self::Catalog(CatalogError::Internal(
                    "The catalog commit could not be built".to_owned(),
                ))
            }
        }
    }
}

/// One pinned commit, read within one bounded repository operation.
struct Reader {
    operation: OperationContext,
    snapshot: RemoteGitSnapshot,
    repository: Uuid,
    _git: RemoteGitRepository,
    _cancel: tokio_util::sync::DropGuard,
}

impl Reader {
    async fn open(
        git: RemoteGitRepository,
        kind: OperationKind,
        revision: &Revision,
        repository: Uuid,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> Result<Self, CatalogError> {
        let operation = git
            .operation(kind, &cancellation)
            .await
            .map_err(read_failure)?;
        let snapshot = match git.snapshot(revision, &operation).await {
            Ok(snapshot) => snapshot,
            Err(error) => {
                let error = operation.finish::<()>(Err(error)).await.err();
                return Err(error.map_or_else(
                    || CatalogError::Internal("The catalog's ref could not be read".to_owned()),
                    read_failure,
                ));
            }
        };
        Ok(Self {
            operation,
            snapshot,
            repository,
            _git: git,
            _cancel: cancellation.drop_guard(),
        })
    }

    /// Ends the operation with `result`.
    async fn finish<T>(self, result: Result<T, Failure>) -> Result<T, CatalogError> {
        match result {
            Ok(value) => self.operation.finish(Ok(value)).await.map_err(read_failure),
            Err(Failure::Read(error)) => Err(self
                .operation
                .finish::<()>(Err(error))
                .await
                .err()
                .map_or_else(
                    || CatalogError::Internal("The catalog could not be read".to_owned()),
                    read_failure,
                )),
            Err(Failure::Catalog(error)) => {
                self.operation.finish(Ok(())).await.map_err(read_failure)?;
                Err(error)
            }
        }
    }

    /// The file at `path`, or `None` when no file is there.
    async fn file(&self, path: &str) -> Result<Option<Bytes>, Failure> {
        let path = git_path(path)?;
        match self.snapshot.entry(&path, &self.operation).await {
            Ok(Some(entry)) if entry.kind == EntryKind::Blob => {}
            Ok(_) | Err(ReadError::PathComponentNotTree { .. }) => return Ok(None),
            Err(error) => return Err(error.into()),
        }
        Ok(Some(
            self.snapshot.read_blob(&path, &self.operation).await?.bytes,
        ))
    }

    async fn marker(&self, namespace: &Namespace) -> Result<Option<Marker>, Failure> {
        let path = tree::marker_path(namespace);
        let Some(bytes) = self.file(&path).await? else {
            return Ok(None);
        };
        Ok(Some(Marker::parse(&path, &bytes)?))
    }

    async fn namespace(&self, namespace: &Namespace) -> Result<Marker, Failure> {
        self.marker(namespace).await?.ok_or_else(|| {
            CatalogError::NoSuchNamespace(format!("Namespace does not exist: {namespace}")).into()
        })
    }

    async fn pointer(&self, table: &TableName) -> Result<Option<Pointer>, Failure> {
        let path = tree::pointer_path(table);
        let Some(bytes) = self.file(&path).await? else {
            return Ok(None);
        };
        Ok(Some(Pointer::parse(self.repository, &path, &bytes)?))
    }

    async fn table(&self, table: &TableName) -> Result<Pointer, Failure> {
        self.pointer(table).await?.ok_or_else(|| {
            CatalogError::NoSuchTable(format!("Table does not exist: {table}")).into()
        })
    }

    /// The entries of a folder, empty when it does not exist.
    async fn entries(&self, folder: &str) -> Result<Vec<TreeEntry>, Failure> {
        let path = git_path(folder)?;
        let mut entries = Vec::new();
        let mut after = None;
        loop {
            let page = self.entry_page(&path, after).await?;
            entries.extend(page.items);
            if entries.len() > MAX_LISTED {
                return Err(CatalogError::BadRequest(format!(
                    "This folder holds more than {MAX_LISTED} entries"
                ))
                .into());
            }
            match page.next {
                Some(next) => after = Some(next),
                None => return Ok(entries),
            }
        }
    }

    async fn namespaces(&self, parent: Option<&Namespace>) -> Result<Vec<Namespace>, Failure> {
        let folder = parent.map_or_else(|| tree::ROOT.to_owned(), tree::namespace_folder);
        let mut namespaces = Vec::new();
        for entry in self.entries(&folder).await? {
            namespaces.extend(self.namespace_child(parent, &entry).await?);
        }
        Ok(namespaces)
    }

    async fn namespace_child(
        &self,
        parent: Option<&Namespace>,
        entry: &TreeEntry,
    ) -> Result<Option<Namespace>, Failure> {
        if entry.kind != EntryKind::Tree {
            return Ok(None);
        }
        let name = file_name(entry);
        let namespace = match parent {
            Some(parent) => parent.child(name),
            None => Namespace::top(name),
        };
        // A directory becomes a namespace only when its marker exists.
        if let Some(namespace) = namespace
            && self.marker(&namespace).await?.is_some()
        {
            return Ok(Some(namespace));
        }
        Ok(None)
    }

    async fn tables(&self, namespace: &Namespace) -> Result<Vec<TableName>, Failure> {
        Ok(self
            .entries(&tree::namespace_folder(namespace))
            .await?
            .iter()
            .filter_map(|entry| table_entry(namespace, entry))
            .collect())
    }

    async fn entry_page(
        &self,
        path: &GitPath,
        after: Option<PageCursor>,
    ) -> Result<Page<TreeEntry>, Failure> {
        let page = crab_remote_git::PageRequest::new(LIST_PAGE, after)?;
        match self
            .snapshot
            .list_directory(path, &page, &self.operation)
            .await
        {
            Ok(page) => Ok(page),
            Err(ReadError::PathNotFound | ReadError::PathComponentNotTree { .. }) => Ok(Page {
                items: Vec::new(),
                next: None,
            }),
            Err(error) => Err(error.into()),
        }
    }
}

fn git_path(path: &str) -> Result<GitPath, Failure> {
    Ok(GitPath::new(path.to_owned())?)
}

fn table_entry(namespace: &Namespace, entry: &TreeEntry) -> Option<TableName> {
    if entry.kind != EntryKind::Blob {
        return None;
    }
    TableName::new(namespace.clone(), tree::table_file_name(file_name(entry))?).ok()
}

fn file_name(entry: &TreeEntry) -> &str {
    let path = std::str::from_utf8(entry.path.as_bytes()).unwrap_or_default();
    path.rsplit('/').next().unwrap_or_default()
}

/// Reads and checks the metadata file a pointer names.
async fn read_metadata(
    repository: Uuid,
    layout: &StoreLayout<Store>,
    pointer: &Pointer,
    index: &manifest_cache::Index,
) -> Result<TableMetadata, CatalogError> {
    let unavailable = |reason: &str| {
        CatalogError::NoSuchTable(format!(
            "The table's metadata file {} is unavailable: {reason}",
            pointer.metadata_location
        ))
    };
    let key = pointer
        .metadata_key(repository)
        .ok_or_else(|| unavailable("it is outside this repository's table storage"))?;
    let (metadata, _, _, _) = index
        .load(
            layout.store(),
            &layout.table_path(&key),
            MAX_METADATA_BYTES,
            ("table-metadata-v2", repository, pointer.table_uuid),
            |error| match error {
                crab_storage::StorageError::NotFound { .. } => unavailable("it does not exist"),
                error => storage_failure(error),
            },
            |bytes| TableMetadata::parse(bytes).map_err(CatalogError::from),
        )
        .await?;
    if metadata.table_uuid != pointer.table_uuid {
        return Err(unavailable("it belongs to another table"));
    }
    metadata.validate_managed_storage(repository)?;
    Ok(metadata)
}

/// Verifies the reserved catalog tree before a native ref mutation becomes visible.
pub(crate) fn publication_observer(
    server: &Server,
    repository: &Repository,
) -> crab_git::receive_plan::SubtreeObserver {
    let runtime = tokio::runtime::Handle::current();
    let layout = repository.layout.clone();
    let repository_id = repository.id;
    let cache = server.iceberg.cache.clone();
    let mut verified = std::collections::HashSet::new();
    crab_git::receive_plan::SubtreeObserver {
        root: tree::ROOT.as_bytes(),
        max_file_bytes: MAX_BODY_BYTES,
        visit_directory: |files| {
            let files: std::collections::HashSet<_> = files
                .iter()
                .map(|file| std::str::from_utf8(file))
                .collect::<Result<_, _>>()?;
            for view in files.iter().filter_map(|file| tree::view_file_name(file)) {
                if files.contains(format!("{view}.json").as_str()) {
                    return Err(CatalogError::AlreadyExists(format!(
                        "A table and a view share the name {view}"
                    ))
                    .into());
                }
            }
            Ok(())
        },
        visit: Box::new(move |path, oid, data| {
            let path = std::str::from_utf8(path)?;
            let (namespace, file) = path
                .strip_prefix(".iceberg/")
                .and_then(|path| path.rsplit_once('/'))
                .ok_or_else(|| CatalogError::BadRequest("Missing Iceberg namespace".into()))?;
            let namespace = Namespace::new(namespace.split('/').map(str::to_owned).collect())?;
            if file == tree::MARKER {
                Marker::parse(path, data)?;
                return Ok(());
            }
            if let Some(view) = tree::view_file_name(file) {
                TableName::new(namespace, view)?;
                if verified.insert((oid, true)) {
                    let pointer = views::Pointer::parse(repository_id, data)?;
                    runtime.block_on(views::read_metadata(repository_id, &layout, &pointer))?;
                }
                return Ok(());
            }
            let table = tree::table_file_name(file)
                .ok_or_else(|| CatalogError::BadRequest("Invalid Iceberg pointer file".into()))?;
            TableName::new(namespace, table)?;
            if verified.insert((oid, false)) {
                let pointer = Pointer::parse(repository_id, path, data)?;
                runtime.block_on(async {
                    let metadata = read_metadata(
                        repository_id,
                        &layout,
                        &pointer,
                        &manifest_cache::Index::default(),
                    )
                    .await?;
                    let verify =
                        dependencies::verify(repository_id, &layout, &metadata, cache.as_deref());
                    commit::timed(repository_id, "verify_dependencies", verify).await
                })?;
            }
            Ok(())
        }),
    }
}

/// Writes a new metadata file. Its name is new to every commit, so the write
/// is create-only; a retry of the same bytes succeeds.
async fn write_metadata(
    repository: &Repository,
    location: &str,
    metadata: &TableMetadata,
) -> Result<(), CatalogError> {
    write_metadata_bytes(repository, location, metadata.to_bytes()?).await
}

async fn write_metadata_bytes(
    repository: &Repository,
    location: &str,
    bytes: Vec<u8>,
) -> Result<(), CatalogError> {
    let key = tree::storage_key(repository.id, location).ok_or_else(|| {
        CatalogError::Internal("A metadata location is outside table storage".to_owned())
    })?;
    if bytes.len() as u64 > MAX_METADATA_BYTES {
        return Err(CatalogError::BadRequest(
            "Iceberg metadata exceeds 50 MiB".into(),
        ));
    }
    let (table, _) = key
        .split_once('/')
        .ok_or_else(|| CatalogError::Internal("A metadata key is missing its table UUID".into()))?;
    repository
        .mark_iceberg_write(table)
        .await
        .map_err(storage_failure)?;
    let path = repository.layout.table_path(&key);
    let write = repository.store.put_if_absent(&path, Bytes::from(bytes));
    commit::timed(repository.id, "metadata_write", write)
        .await
        .map_err(storage_failure)?;
    Ok(())
}

#[cfg(test)]
mod tests;
