#[cfg(feature = "results")]
mod results;
use std::sync::Arc;
use std::time::Duration;

#[cfg(feature = "publish")]
pub(crate) mod mutation;

use bytes::Bytes;
#[cfg(all(feature = "files", feature = "service"))]
use crab_coordination::read_retention_runtime::{ReadRetentionSession, RetainedRead};
use crab_remote_git::{
    NoopMetrics, OperationKind, RemoteGitRepository, RemoteGitRuntime, RepositoryIdentity,
    RepositoryOptions, RuntimeOptions,
};
#[cfg(feature = "service")]
use crab_storage::cdn::CdnConsumer;
use crab_storage::{Store, StoreLayout};

use crate::remote_error::{consumer_error, remote_error};
use crate::runtime::Operations;
use crate::{
    Blame, ClientBuilder, Commit, Diff, Error, ErrorKind, GitPath, HistoryTraversal, ObjectId,
    OperationOptions, Page, PageRequest, RepositoryLocator, Result, Revision, TreeEntry,
};

impl ClientBuilder {
    /// Build the selected storage, managed service or local tools without opening a repository.
    pub fn build(self) -> Result<Client> {
        let direct_store_configured = self.store.is_some();
        #[cfg(feature = "local")]
        let local_store = self.store.clone();
        let (store, namespace) = match self.store {
            Some(options) => options.build()?,
            #[cfg(feature = "service")]
            None if self.managed.is_some() => (
                Store::new(Arc::new(object_store::memory::InMemory::new())),
                "managed-only".to_owned(),
            ),
            // Local Git setup needs no backend. As with managed-only clients,
            // direct_store_configured stays false so remote access is rejected.
            #[cfg(feature = "local")]
            None if self.local_tools.is_some() => (
                Store::new(Arc::new(object_store::memory::InMemory::new())),
                "local-only".to_owned(),
            ),
            None => {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    "direct storage, managed service or local tools are required",
                ));
            }
        };
        #[cfg(feature = "service")]
        let cdn_consumer = if self.desktop_browsing {
            CdnConsumer::Desktop
        } else {
            CdnConsumer::Sdk
        };
        #[cfg(feature = "service")]
        let managed = self
            .managed
            .map(|options| crate::managed_impl::ManagedState::new(options, cdn_consumer))
            .transpose()?;
        #[cfg(feature = "service")]
        if let Some(options) = &self.direct_cdn {
            options.validate_origin(&store)?;
        }
        let git = RemoteGitRuntime::new(RuntimeOptions::default(), Arc::new(NoopMetrics))
            .map_err(remote_error)?;
        Ok(Client(Arc::new(ClientState {
            store,
            namespace,
            #[cfg(feature = "files")]
            cache: self.cache,
            #[cfg(all(feature = "files", feature = "service"))]
            retention: ReadRetentionSession::default(),
            operations: Operations::default(),
            git: Arc::new(git),
            direct_store_configured,
            #[cfg(feature = "local")]
            local_tools: self
                .local_tools
                .map(|tools| match local_store.as_ref() {
                    Some(store) => tools.with_store(store),
                    None => Ok(tools),
                })
                .transpose()?,
            #[cfg(feature = "local")]
            local_store,
            #[cfg(feature = "local")]
            local_execution_policy: self.local_execution_policy,
            #[cfg(feature = "service")]
            managed,
            #[cfg(feature = "service")]
            direct_cdn: self.direct_cdn,
            #[cfg(feature = "service")]
            cdn_consumer,
        })))
    }
}

pub(crate) struct ClientState {
    #[cfg(feature = "files")]
    cache: Option<crate::ContentCache>,
    #[cfg(all(feature = "files", feature = "service"))]
    retention: ReadRetentionSession,
    pub(crate) store: Store,
    pub(crate) direct_store_configured: bool,
    namespace: String,
    pub(crate) operations: Operations,
    git: Arc<RemoteGitRuntime>,
    #[cfg(feature = "local")]
    pub(crate) local_store: Option<crate::DirectStoreOptions>,
    #[cfg(feature = "local")]
    pub(crate) local_tools: Option<crate::LocalTools>,
    #[cfg(feature = "local")]
    pub(crate) local_execution_policy: crate::LocalExecutionPolicy,
    #[cfg(feature = "service")]
    pub(crate) managed: Option<crate::managed_impl::ManagedState>,
    #[cfg(feature = "service")]
    pub(crate) direct_cdn: Option<crate::storage::DirectCdnOptions>,
    #[cfg(feature = "service")]
    pub(crate) cdn_consumer: CdnConsumer,
}

pub(crate) struct ResolvedRepository {
    pub(crate) store: Store,
    pub(crate) prefix: String,
    pub(crate) namespace: String,
    pub(crate) placement: u64,
    pub(crate) managed: bool,
    #[cfg(all(feature = "files", feature = "service"))]
    pub(crate) view_issuer: Option<(Arc<crab_auth::CrabAuthProvider>, String)>,
    #[cfg(all(feature = "local", feature = "service"))]
    pub(crate) checkout_principal: Option<[u8; 32]>,
}

pub(crate) struct CapturedRepository {
    pub(crate) repository: RemoteGitRepository,
    pub(crate) resolved: ResolvedRepository,
    pub(crate) capsule: crab_read::capsule_protocol::CapsuleRepositoryView,
    #[cfg(all(feature = "files", feature = "service"))]
    retention: Option<RetainedRead>,
    // Local preparation shares construction admission. Long-lived repository
    // handles keep the plain resolved store, so an expired scope cannot poison them.
    #[cfg(feature = "local")]
    pub(crate) read_store: Store,
}

impl ClientState {
    #[cfg(feature = "publish")]
    pub(crate) async fn capture_repository(
        &self,
        locator: &RepositoryLocator,
        options: &OperationOptions,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<CapturedRepository> {
        let mut resolved = self.resolve_repository(locator, cancel).await?;
        resolved.store = resolved.store.without_cdn_route();
        self.capture_resolved(resolved, options, cancel).await
    }

    async fn capture_resolved(
        &self,
        resolved: ResolvedRepository,
        options: &OperationOptions,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<CapturedRepository> {
        if cancel.is_cancelled() {
            return Err(Error::new(
                ErrorKind::Cancelled,
                "repository opening cancelled",
            ));
        }
        #[cfg(all(feature = "files", feature = "service"))]
        let retained = self.retain_projected_view(&resolved).await?;
        #[cfg(all(feature = "files", feature = "service"))]
        let pin = retained
            .as_ref()
            .map(|(_, retention)| retention.pin())
            .transpose()
            .map_err(retention_error)?;
        let layout = StoreLayout::new(resolved.store.clone(), resolved.prefix.clone());
        let identity = RepositoryIdentity::new(
            resolved.namespace.clone(),
            resolved.prefix.clone(),
            resolved.placement,
        )
        .map_err(remote_error)?;
        let limits = options.owner_limits();
        let admission = self
            .git
            .read_admission(limits, cancel.clone())
            .map_err(remote_error)?;
        let admission = options.observe_admission(admission);
        let captured_layout = StoreLayout::new(
            resolved
                .store
                .clone()
                .with_read_admission(admission.clone()),
            resolved.prefix.clone(),
        );
        let capture = async {
            let root = crab_metadata::capsule_protocol::load_root(&captured_layout).await?;
            let view = crab_read::capsule_protocol::open_git_view_from_root(
                &captured_layout,
                root,
                crab_read::capsule_protocol::CapsuleReadLimits {
                    max_capsule_bytes: limits.max_fetched_bytes,
                    max_frontier_bytes: limits.max_fetched_bytes,
                },
            );
            let indexes = async {
                crab_metadata::capsule_protocol::load_browse_indexes(&captured_layout)
                    .await
                    .map_err(crab_read::ReadError::from)
            };
            let (view, indexes) = tokio::try_join!(view, indexes)?;
            Ok::<_, crab_read::ReadError>(view.with_browse_indexes(indexes))
        };
        let capsule = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(Error::new(ErrorKind::Cancelled, "repository opening cancelled")),
            result = capture => result.map_err(crate::remote_error::read_error)?,
        };
        #[cfg(all(feature = "files", feature = "service"))]
        if let Some((digest, _)) = &retained
            && &capsule.state_digest() != digest
        {
            return Err(Error::new(
                ErrorKind::Corruption,
                "SDK capture differs from the issuer's retained view",
            ));
        }
        let owner = capsule
            .git_repository_from_store(
                layout,
                identity,
                self.git.clone(),
                RepositoryOptions::new(Default::default(), limits).map_err(remote_error)?,
                limits.max_fetched_bytes,
                cancel,
                Some(admission),
            )
            .await
            .map_err(crate::remote_error::read_error)?;
        #[cfg(all(feature = "files", feature = "service"))]
        if let Some(pin) = pin {
            pin.ensure_valid().map_err(retention_error)?;
        }
        Ok(CapturedRepository {
            repository: owner,
            resolved,
            capsule,
            #[cfg(all(feature = "files", feature = "service"))]
            retention: retained.map(|(_, retention)| retention),
            #[cfg(feature = "local")]
            read_store: captured_layout.store().clone(),
        })
    }

    #[cfg(all(feature = "files", feature = "service"))]
    async fn retain_projected_view(
        &self,
        resolved: &ResolvedRepository,
    ) -> Result<Option<(String, RetainedRead)>> {
        use crab_auth::crab_auth_client::{ViewReadOperation, ViewRetention};

        let (Some((issuer, source)), Some(scope)) =
            (&resolved.view_issuer, resolved.store.storage_scope())
        else {
            return Ok(None);
        };
        let target = resolved.store.target_identity().ok_or_else(|| {
            Error::new(
                ErrorKind::Authentication,
                "projected SDK view requires a native target",
            )
        })?;
        let authority = ViewRetention::new(
            Arc::clone(issuer),
            source.clone(),
            scope.repo_prefix.clone(),
            blake3::Hash::from_bytes(*target).to_hex().to_string(),
            ViewReadOperation::Fetch,
        )
        .map_err(|source| {
            Error::with_source(
                ErrorKind::Authentication,
                "cannot bind the SDK projected view",
                source,
            )
        })?;
        crab_auth_store::view_retention::acquire(&authority, &self.retention)
            .await
            .map(Some)
            .map_err(retention_error)
    }

    #[cfg(any(feature = "local", feature = "results"))]
    pub(crate) fn admitted_store(
        &self,
        store: &Store,
        options: &OperationOptions,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<Store> {
        Ok(store.clone().with_read_admission(
            options.observe_admission(
                self.git
                    .read_admission(options.owner_limits(), cancel.clone())
                    .map_err(remote_error)?,
            ),
        ))
    }

    pub(crate) async fn resolve_repository(
        &self,
        locator: &crate::RepositoryLocator,
        _cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<ResolvedRepository> {
        #[cfg(feature = "service")]
        if let Some(repository) = locator.managed_owner() {
            let managed = self.managed.as_ref().ok_or_else(|| {
                Error::new(
                    ErrorKind::InvalidInput,
                    "managed service options are required",
                )
            })?;
            let resolved = managed
                .resolver
                .resolve(
                    &repository,
                    crab_auth::managed::TransferOperation::Fetch,
                    _cancel,
                )
                .await
                .map_err(crate::managed_impl::managed_repository_error)?;
            let identity = resolved.store.target_identity().ok_or_else(|| {
                Error::new(
                    ErrorKind::Corruption,
                    "managed transfer grant has no placement identity",
                )
            })?;
            let placement = u64::from_le_bytes(identity[..8].try_into().map_err(|source| {
                Error::with_source(
                    ErrorKind::Corruption,
                    "managed placement identity is invalid",
                    source,
                )
            })?);
            return Ok(ResolvedRepository {
                store: resolved.store,
                prefix: resolved.repository_prefix,
                namespace: format!(
                    "managed:{}:{}",
                    managed.cache_scope,
                    repository.canonical_url()
                ),
                placement,
                managed: true,
                #[cfg(all(feature = "files", feature = "service"))]
                view_issuer: None,
                #[cfg(feature = "local")]
                checkout_principal: None,
            });
        }
        if !self.direct_store_configured {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "direct storage is required for remote repository access",
            ));
        }
        Ok(ResolvedRepository {
            store: self.store.clone(),
            prefix: locator.direct_prefix()?.to_owned(),
            namespace: self.namespace.clone(),
            placement: 1,
            managed: false,
            #[cfg(all(feature = "files", feature = "service"))]
            view_issuer: None,
            #[cfg(all(feature = "local", feature = "service"))]
            checkout_principal: None,
        })
    }

    pub(crate) async fn resolve_read_repository(
        &self,
        locator: &crate::RepositoryLocator,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<ResolvedRepository> {
        let selected = self.resolve_repository(locator, cancel).await?;
        #[cfg(feature = "service")]
        if let Some(options) = &self.direct_cdn {
            let resolved = options
                .resolve(selected, self.cdn_consumer, "fetch", cancel)
                .await?;
            if let Some(origin) = resolved.store.native_cdn_origin() {
                use sha2::{Digest as _, Sha256};

                // Private authorization can replace the prefix and the store.
                // Both snapshot and local transfer must report the resolved target.
                tracing::debug!(
                    target: "crab_sdk::cdn::read_target",
                    parent: None,
                    origin_sha256 = %format_args!("{:x}", Sha256::digest(origin)),
                    prefix_sha256 = %format_args!("{:x}", Sha256::digest(format!("{}/", resolved.prefix))),
                    binding_sha256 = resolved.store.cdn_binding_sha256().as_deref().unwrap_or_default(),
                    public_export_sha256 = resolved.store.cdn_public_export_sha256().as_deref().unwrap_or_default(),
                    "SDK captured CDN read target"
                );
            }
            return Ok(resolved);
        }
        Ok(selected)
    }
}

#[cfg(all(test, feature = "local"))]
pub(crate) fn memory_local_client(local_tools: crate::LocalTools) -> Client {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()))
        .with_target_identity([43; 32])
        .with_bucket_identity(crab_storage::BucketIdentity::new(
            crab_storage::StorageProviderKind::S3,
            "memory-local-test",
            "bucket",
        ));
    Client(Arc::new(ClientState {
        store,
        namespace: "memory-local-test".to_owned(),
        #[cfg(feature = "files")]
        cache: None,
        #[cfg(all(feature = "files", feature = "service"))]
        retention: ReadRetentionSession::default(),
        operations: Operations::default(),
        git: Arc::new(RemoteGitRuntime::default()),
        direct_store_configured: true,
        local_store: Some(crate::DirectStoreOptions::s3_from_env("bucket").unwrap()),
        local_tools: Some(local_tools),
        local_execution_policy: crate::LocalExecutionPolicy::Untrusted,
        #[cfg(feature = "service")]
        managed: None,
        #[cfg(feature = "service")]
        direct_cdn: None,
        #[cfg(feature = "service")]
        cdn_consumer: CdnConsumer::Sdk,
    }))
}

#[cfg(all(test, feature = "local", feature = "files"))]
pub(crate) fn memory_local_client_with_cache(
    local_tools: crate::LocalTools,
    cache: crate::ContentCache,
) -> Client {
    let mut client = memory_local_client(local_tools);
    if let Some(state) = Arc::get_mut(&mut client.0) {
        state.cache = Some(cache);
    }
    client
}

#[cfg(feature = "local")]
impl ClientState {
    pub(crate) fn local_store(&self) -> Result<&crate::DirectStoreOptions> {
        self.local_store.as_ref().ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidInput,
                "direct storage is required for Crab local transport",
            )
        })
    }
}

/// Shared repository client whose operations must be drained before runtime shutdown.
#[derive(Clone)]
pub struct Client(pub(crate) Arc<ClientState>);

impl Client {
    /// Start explicit client configuration.
    #[must_use]
    pub fn builder() -> ClientBuilder {
        ClientBuilder::default()
    }

    pub(crate) async fn open_remote_with_options(
        &self,
        locator: RepositoryLocator,
        options: OperationOptions,
    ) -> Result<RemoteRepository> {
        let options = options.with_owner_deadline()?;
        #[cfg(feature = "files")]
        let maximum_catalog_bytes = options.read_limits().max_fetched_bytes;
        let state = self.0.clone();
        let worker_locator = locator.clone();
        let CapturedRepository {
            repository: owner,
            resolved,
            capsule,
            #[cfg(all(feature = "files", feature = "service"))]
            retention,
            #[cfg(feature = "local")]
                read_store: _,
        } = self
            .0
            .operations
            .run(options.clone(), move |cancel| async move {
                let resolved = state
                    .resolve_read_repository(&worker_locator, &cancel)
                    .await?;
                state.capture_resolved(resolved, &options, &cancel).await
            })
            .await?;
        #[cfg(feature = "files")]
        let content = Arc::new(crate::content::crab::ContentRuntime::new(
            self.0.cache.clone(),
            StoreLayout::new(resolved.store.clone(), resolved.prefix.clone()),
            &resolved.namespace,
            capsule
                .pointer_catalog_lookup(
                    &StoreLayout::new(resolved.store.clone(), resolved.prefix.clone()),
                    maximum_catalog_bytes,
                )
                .map_err(crate::remote_error::read_error)?,
            #[cfg(feature = "service")]
            retention,
        ));
        #[cfg(not(feature = "files"))]
        let _ = capsule;
        Ok(RemoteRepository {
            client: self.clone(),
            locator,
            owner: Arc::new(owner),
            managed: resolved.managed,
            read_authority: resolved
                .store
                .has_bound_read_authority()
                .then(|| resolved.store.clone()),
            #[cfg(feature = "results")]
            results_store: resolved.store,
            #[cfg(feature = "results")]
            results_prefix: resolved.prefix,
            #[cfg(feature = "files")]
            content,
        })
    }

    /// Stop admission, cancel and drain SDK workers, then drain owner cleanup.
    ///
    /// Returns the first unobserved worker failure since the previous close.
    /// Ordinary drop cancellation is ignored unless cleanup also failed.
    pub async fn close(&self) -> Result<()> {
        self.0.operations.drain().await;
        self.0.git.shutdown().await;
        #[cfg(all(feature = "files", feature = "service"))]
        if let Err(cleanup) = self.0.retention.shutdown().await.map_err(retention_error) {
            return Err(match self.0.operations.take_failure() {
                Ok(()) => cleanup,
                Err(error) => error.with_cleanup(cleanup),
            });
        }
        // Consume the diagnostic only after every asynchronous cleanup boundary,
        // so dropping this close future leaves it available to the next close.
        self.0.operations.take_failure()
    }
}

#[cfg(all(feature = "files", feature = "service"))]
fn retention_error(source: crab_coordination::CoordinationError) -> Error {
    crate::remote_error::read_error(source.into())
}

/// Options applied independently to one read.
#[derive(Clone, Debug, Default)]
pub struct ReadOptions {
    pub(crate) operation: OperationOptions,
    range: Option<(u64, u64)>,
}

impl ReadOptions {
    pub(crate) fn limits(&self) -> Result<crab_remote_git::OperationLimits> {
        if self.range.is_some() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "byte ranges apply only to file reads",
            ));
        }
        Ok(self.content_limits())
    }

    pub(crate) fn content_limits(&self) -> crab_remote_git::OperationLimits {
        self.operation.owner_limits()
    }

    /// Apply cancellation, deadline and limits to this read.
    #[must_use]
    pub fn with_operation(mut self, operation: OperationOptions) -> Self {
        self.operation = operation;
        self
    }

    /// Set nonzero aggregate limits for this operation, including cache-hit work.
    pub fn with_limits(mut self, limits: crate::ReadLimits) -> Result<Self> {
        self.operation = self.operation.with_limits(limits)?;
        Ok(self)
    }

    /// Return the selected aggregate limits.
    #[must_use]
    pub fn read_limits(&self) -> crate::ReadLimits {
        self.operation.read_limits()
    }

    /// Select an exact half-open range for raw blob or logical file reads.
    ///
    /// Reversed bounds are rejected immediately; bounds past the file size fail
    /// when the file is resolved. Empty ranges at or before EOF are valid.
    pub fn with_range(mut self, range: std::ops::Range<u64>) -> Result<Self> {
        if range.start > range.end {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "range start exceeds its end",
            ));
        }
        self.range = Some((range.start, range.end));
        Ok(self)
    }

    pub(crate) fn byte_range(&self, size: u64) -> Result<std::ops::Range<u64>> {
        let (start, end) = self.range.unwrap_or((0, size));
        if end > size {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "range exceeds the file size",
            ));
        }
        Ok(start..end)
    }

    /// Set a nonzero operation duration; owner defaults apply when omitted.
    pub fn with_timeout(mut self, timeout: Duration) -> Result<Self> {
        self.operation = self.operation.with_timeout(timeout)?;
        Ok(self)
    }
}

/// Immutable repository generation; refresh returns a separate handle.
#[derive(Clone)]
pub struct RemoteRepository {
    #[cfg(feature = "files")]
    content: Arc<crate::content::crab::ContentRuntime>,
    client: Client,
    locator: RepositoryLocator,
    owner: Arc<RemoteGitRepository>,
    managed: bool,
    read_authority: Option<Store>,
    #[cfg(feature = "results")]
    results_store: Store,
    #[cfg(feature = "results")]
    results_prefix: String,
}

/// An operation family implemented for this repository handle.
///
/// Capability discovery describes available mechanisms, not authorization or
/// backend qualification. Individual operations still validate their inputs
/// and can fail because credentials or repository data are unavailable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RepositoryCapability {
    /// Read pinned Git objects, trees, history, diffs, blame and raw archives.
    ReadGit,
    /// Read captured workflow results, comparisons and immutable reports.
    ReadResults,
    /// Reconstruct Crab and LFS content, including ranges and hydrated archives.
    ReadContent,
    /// Prepare and execute atomic ref batches with durable direct reconciliation.
    UpdateRefs,
    /// Create commits from streamed Git or hydrated file edits.
    CreateCommits,
}

/// One reference from a pinned repository generation.
#[derive(Clone, Debug)]
pub struct Reference {
    name: String,
    target: ObjectId,
    peeled: Option<ObjectId>,
}

impl Reference {
    /// Return the full reference name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Return the object directly named by the reference.
    #[must_use]
    pub fn target(&self) -> ObjectId {
        self.target
    }

    /// Return the recorded peeled commit of an annotated tag, when present.
    #[must_use]
    pub fn peeled(&self) -> Option<ObjectId> {
        self.peeled
    }
}

/// Complete sorted refs and symbolic HEAD from one repository generation.
#[derive(Clone, Debug)]
pub struct References {
    head: Option<String>,
    entries: Vec<Reference>,
}

impl References {
    /// Return the symbolic HEAD name, including an unborn branch.
    #[must_use]
    pub fn head(&self) -> Option<&str> {
        self.head.as_deref()
    }

    /// Return references in bytewise full-name order.
    #[must_use]
    pub fn entries(&self) -> &[Reference] {
        &self.entries
    }
}

impl RemoteRepository {
    /// Inspect implemented operation families without I/O or refreshing state.
    ///
    /// This metadata remains available after client close. ReadContent requires
    /// the `files` feature. UpdateRefs and CreateCommits require `publish` and a
    /// conditional-write provider or managed protected-push service; the
    /// filesystem backend cannot publish refs.
    #[must_use]
    pub fn capabilities(&self) -> &[RepositoryCapability] {
        if self.managed {
            return &[
                RepositoryCapability::ReadGit,
                #[cfg(feature = "results")]
                RepositoryCapability::ReadResults,
                #[cfg(feature = "files")]
                RepositoryCapability::ReadContent,
                #[cfg(feature = "publish")]
                RepositoryCapability::UpdateRefs,
                #[cfg(feature = "publish")]
                RepositoryCapability::CreateCommits,
            ];
        }
        #[cfg(feature = "publish")]
        if self.client.0.store.bucket_identity().cloud != crab_storage::StorageProviderKind::Local {
            return &[
                RepositoryCapability::ReadGit,
                #[cfg(feature = "results")]
                RepositoryCapability::ReadResults,
                #[cfg(feature = "files")]
                RepositoryCapability::ReadContent,
                RepositoryCapability::UpdateRefs,
                RepositoryCapability::CreateCommits,
            ];
        }
        &[
            RepositoryCapability::ReadGit,
            #[cfg(feature = "results")]
            RepositoryCapability::ReadResults,
            #[cfg(feature = "files")]
            RepositoryCapability::ReadContent,
        ]
    }

    /// Return this handle's pinned refs without refreshing their generation.
    pub fn refs(&self) -> crate::Request<'_, References, OperationOptions> {
        crate::Request::new(move |options| Box::pin(self.refs_with_options(options)))
    }

    async fn refs_with_options(&self, options: OperationOptions) -> Result<References> {
        let owner = self.owner.clone();
        self.client
            .0
            .operations
            .run(options.clone(), move |_| async move {
                let refs = owner.refs();
                let limits = options.read_limits();
                if refs.entries.len() as u64 > limits.max_entries {
                    return Err(Error::new(
                        ErrorKind::LimitExceeded,
                        "reference entry limit exceeded",
                    ));
                }
                let head = refs
                    .head
                    .as_ref()
                    .map(|head| head.name.clone())
                    .or_else(|| refs.unborn_head.clone());
                let mut remaining = limits.max_response_bytes;
                // Charge returned names and binary object IDs before cloning the
                // reference vector; cached refs still consume response capacity.
                for bytes in
                    head.iter()
                        .map(|name| name.len() as u64)
                        .chain(refs.entries.iter().map(|entry| {
                            entry.name.len() as u64
                                + 20
                                + if entry.peeled.is_some() { 20 } else { 0 }
                        }))
                {
                    remaining = remaining.checked_sub(bytes).ok_or_else(|| {
                        Error::new(
                            ErrorKind::LimitExceeded,
                            "reference response limit exceeded",
                        )
                    })?;
                }
                let entries = refs
                    .entries
                    .iter()
                    .map(|entry| {
                        Ok(Reference {
                            name: entry.name.clone(),
                            target: ObjectId::from_owner(entry.target)?,
                            peeled: entry.peeled.map(ObjectId::from_owner).transpose()?,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok(References { head, entries })
            })
            .await
    }

    /// Capture the current generation without changing this handle or its snapshots.
    pub fn refresh(&self) -> crate::Request<'_, Self, OperationOptions> {
        crate::Request::new(move |options| Box::pin(self.refresh_with_options(options)))
    }

    async fn refresh_with_options(&self, options: OperationOptions) -> Result<Self> {
        self.client
            .open_remote_with_options(self.locator.clone(), options)
            .await
    }

    /// Resolve a reachable commit and finish the read session before returning it.
    pub fn snapshot(&self, revision: Revision) -> crate::Request<'_, Snapshot, OperationOptions> {
        crate::Request::new(move |options| Box::pin(self.snapshot_with_options(revision, options)))
    }

    async fn snapshot_with_options(
        &self,
        revision: Revision,
        options: OperationOptions,
    ) -> Result<Snapshot> {
        let owner = self.owner.clone();
        let snapshot = self
            .client
            .0
            .operations
            .run(options.clone(), move |cancel| async move {
                let operation = options
                    .open_read(
                        &owner,
                        OperationKind::Snapshot,
                        &cancel,
                        options.owner_limits(),
                    )
                    .await
                    .map_err(remote_error)?;
                let result = owner.snapshot(&revision.into_owner(), &operation).await;
                operation.finish(result).await.map_err(remote_error)
            })
            .await?;
        Ok(Snapshot {
            repository: self.clone(),
            owner: snapshot,
        })
    }
}

/// A commit snapshot whose reads share the pinned repository generation.
#[derive(Clone)]
pub struct Snapshot {
    repository: RemoteRepository,
    owner: crab_remote_git::RemoteGitSnapshot,
}

impl Snapshot {
    /// Return the verified commit identity captured by this snapshot.
    pub fn commit_id(&self) -> Result<ObjectId> {
        ObjectId::from_owner(self.owner.commit_oid())
    }

    /// Read verified commit metadata with exact identity and message bytes.
    pub fn commit(&self) -> crate::Request<'_, Commit, ReadOptions> {
        crate::Request::new(move |options| Box::pin(self.commit_with_options(options)))
    }

    async fn commit_with_options(&self, options: ReadOptions) -> Result<Commit> {
        let repository = self.repository.owner.clone();
        let snapshot = self.owner.clone();
        self.repository
            .client
            .0
            .operations
            .run(options.operation.clone(), move |cancel| async move {
                let operation = options
                    .operation
                    .open_read(
                        &repository,
                        OperationKind::Commit,
                        &cancel,
                        options.limits()?,
                    )
                    .await
                    .map_err(remote_error)?;
                let result = snapshot.commit(&operation).await;
                let value = operation.finish(result).await.map_err(remote_error)?;
                Commit::from_owner(value)
            })
            .await
    }

    /// List one bounded page of immediate children, preserving Git modes and byte paths.
    pub fn tree(
        &self,
        path: GitPath,
        page: PageRequest,
    ) -> crate::Request<'_, Page<TreeEntry>, ReadOptions> {
        crate::Request::new(move |options| Box::pin(self.tree_with_options(path, page, options)))
    }

    async fn tree_with_options(
        &self,
        path: GitPath,
        page: PageRequest,
        options: ReadOptions,
    ) -> Result<Page<TreeEntry>> {
        let repository = self.repository.owner.clone();
        let snapshot = self.owner.clone();
        let identity = repository.identity().clone();
        let generation = snapshot.generation();
        let commit = self.commit_id()?;
        let page = page.into_owner(&identity, generation, commit)?;
        self.repository
            .client
            .0
            .operations
            .run(options.operation.clone(), move |cancel| async move {
                let path = crab_remote_git::GitPath::new(path.as_bytes().to_vec())
                    .map_err(remote_error)?;
                let operation = options
                    .operation
                    .open_read(&repository, OperationKind::Tree, &cancel, options.limits()?)
                    .await
                    .map_err(remote_error)?;
                let result = snapshot.list_directory(&path, &page, &operation).await;
                let value = operation.finish(result).await.map_err(remote_error)?;
                Page::from_owner(value, identity, generation, commit, TreeEntry::from_owner)
            })
            .await
    }

    /// Traverse a bounded commit-history page under an explicit parent policy.
    ///
    /// First-parent continuations resume without replaying preceding pages.
    /// Cursors stay opaque and bound to the captured repository, generation,
    /// and commit; page size may change between requests.
    pub fn history(
        &self,
        traversal: HistoryTraversal,
        page: PageRequest,
    ) -> crate::Request<'_, Page<Commit>, ReadOptions> {
        crate::Request::new(move |options| {
            Box::pin(self.history_with_options(traversal, page, options))
        })
    }

    async fn history_with_options(
        &self,
        traversal: HistoryTraversal,
        page: PageRequest,
        options: ReadOptions,
    ) -> Result<Page<Commit>> {
        let repository = self.repository.owner.clone();
        let snapshot = self.owner.clone();
        let identity = repository.identity().clone();
        let generation = snapshot.generation();
        let commit = self.commit_id()?;
        let page = page.into_owner(&identity, generation, commit)?;
        let traversal = match traversal {
            HistoryTraversal::AllParents => crab_remote_git::HistoryTraversal::AllParents,
            HistoryTraversal::FirstParent => crab_remote_git::HistoryTraversal::FirstParent,
        };
        self.repository
            .client
            .0
            .operations
            .run(options.operation.clone(), move |cancel| async move {
                let operation = options
                    .operation
                    .open_read(
                        &repository,
                        OperationKind::History,
                        &cancel,
                        options.limits()?,
                    )
                    .await
                    .map_err(remote_error)?;
                let result = snapshot.history(traversal, &page, &operation).await;
                let value = operation.finish(result).await.map_err(remote_error)?;
                Page::from_owner(value, identity, generation, commit, Commit::from_owner)
            })
            .await
    }

    /// Open logical file content; pointer targets require hydration support.
    pub fn open_file(
        &self,
        path: GitPath,
    ) -> crate::Request<'_, crate::ContentStream, ReadOptions> {
        crate::Request::new(move |options| Box::pin(self.open_file_with_options(path, options)))
    }

    async fn open_file_with_options(
        &self,
        path: GitPath,
        options: ReadOptions,
    ) -> Result<crate::ContentStream> {
        crate::content::open(
            &self.repository.client.0.operations,
            self.repository.owner.clone(),
            self.owner.clone(),
            path,
            options,
            self.repository.read_authority.clone(),
            #[cfg(feature = "files")]
            self.repository.content.clone(),
        )
        .await
    }

    /// Stream verified archive entries in the explicitly selected representation.
    pub fn archive(
        &self,
        mode: crate::ContentMode,
    ) -> crate::Request<'_, crate::ArchiveStream, ReadOptions> {
        crate::Request::new(move |options| Box::pin(self.archive_with_options(mode, options)))
    }

    async fn archive_with_options(
        &self,
        mode: crate::ContentMode,
        options: ReadOptions,
    ) -> Result<crate::ArchiveStream> {
        if mode == crate::ContentMode::Hydrated && !cfg!(feature = "files") {
            return Err(Error::new(
                ErrorKind::UnsupportedCapability,
                "hydrated archives require the files feature",
            ));
        }
        crate::archive::open(
            &self.repository.client.0.operations,
            self.repository.owner.clone(),
            self.owner.clone(),
            options,
            mode,
            self.repository.read_authority.clone(),
            #[cfg(feature = "files")]
            self.repository.content.clone(),
        )
        .await
    }

    /// Diff this snapshot against a reachable base revision at one exact path.
    ///
    /// Text results use bounded complete replacement hunks, without rename detection.
    pub fn diff(&self, base: Revision, path: GitPath) -> crate::Request<'_, Diff, ReadOptions> {
        crate::Request::new(move |options| Box::pin(self.diff_with_options(base, path, options)))
    }

    async fn diff_with_options(
        &self,
        base: Revision,
        path: GitPath,
        options: ReadOptions,
    ) -> Result<Diff> {
        let repository = self.repository.owner.clone();
        let snapshot = self.owner.clone();
        let value = self
            .repository
            .client
            .0
            .operations
            .run(options.operation.clone(), move |cancel| async move {
                let path = crab_remote_git::GitPath::new(path.as_bytes().to_vec())
                    .map_err(remote_error)?;
                let operation = options
                    .operation
                    .open_read(&repository, OperationKind::Diff, &cancel, options.limits()?)
                    .await
                    .map_err(remote_error)?;
                let result = async {
                    let base = repository.snapshot(&base.into_owner(), &operation).await?;
                    snapshot.diff(&base, &path, &operation).await
                }
                .await;
                operation.finish(result).await.map_err(remote_error)
            })
            .await?;
        Ok(Diff::from_owner(value))
    }

    /// Attribute all lines of one bounded text blob without hydrating pointer targets.
    pub fn blame(&self, path: GitPath) -> crate::Request<'_, Blame, ReadOptions> {
        crate::Request::new(move |options| Box::pin(self.blame_with_options(path, options)))
    }

    async fn blame_with_options(&self, path: GitPath, options: ReadOptions) -> Result<Blame> {
        let repository = self.repository.owner.clone();
        let snapshot = self.owner.clone();
        self.repository
            .client
            .0
            .operations
            .run(options.operation.clone(), move |cancel| async move {
                let path = crab_remote_git::GitPath::new(path.as_bytes().to_vec())
                    .map_err(remote_error)?;
                let operation = options
                    .operation
                    .open_read(
                        &repository,
                        OperationKind::Blame,
                        &cancel,
                        options.limits()?,
                    )
                    .await
                    .map_err(remote_error)?;
                let result = snapshot.blame(&path, &operation).await;
                let value = operation.finish(result).await.map_err(remote_error)?;
                Blame::from_owner(value)
            })
            .await
    }

    /// Inspect a file without reconstructing pointers or decoding large Git blobs.
    pub fn file_metadata(
        &self,
        path: GitPath,
    ) -> crate::Request<'_, crate::read_types::FileMetadata, ReadOptions> {
        crate::Request::new(move |options| Box::pin(self.file_metadata_with_options(path, options)))
    }

    async fn file_metadata_with_options(
        &self,
        path: GitPath,
        options: ReadOptions,
    ) -> Result<crate::read_types::FileMetadata> {
        let repository = self.repository.owner.clone();
        let snapshot = self.owner.clone();
        self.repository
            .client
            .0
            .operations
            .run(options.operation.clone(), move |cancel| async move {
                let path = crab_remote_git::GitPath::new(path.as_bytes().to_vec())
                    .map_err(remote_error)?;
                let operation = options
                    .operation
                    .open_read(
                        &repository,
                        OperationKind::Content,
                        &cancel,
                        options.limits()?,
                    )
                    .await
                    .map_err(remote_error)?;
                let result = async {
                    let metadata = snapshot.blob_metadata(&path, &operation).await?;
                    operation
                        .charge(
                            crab_remote_git::BudgetDimension::ResponseBytes,
                            std::mem::size_of::<crate::read_types::FileMetadata>() as u64,
                        )
                        .await?;
                    Ok(metadata)
                }
                .await;
                let metadata = operation.finish(result).await.map_err(remote_error)?;
                crate::read_types::FileMetadata::from_owner(metadata)
            })
            .await
    }

    /// Inspect at most 512 ordered Crab chunk occurrences without reconstructing content.
    ///
    /// `start` is an occurrence index in this immutable snapshot's path. Git and
    /// LFS files have no Crab chunk recipe and return unsupported-capability errors.
    #[cfg(feature = "files")]
    pub fn file_chunks(
        &self,
        path: GitPath,
        start: u64,
        limit: u32,
    ) -> crate::Request<'_, crate::remote::ChunkPage, ReadOptions> {
        crate::Request::new(move |options| {
            Box::pin(self.file_chunks_with_options(path, start, limit, options))
        })
    }

    #[cfg(feature = "files")]
    async fn file_chunks_with_options(
        &self,
        path: GitPath,
        start: u64,
        limit: u32,
        options: ReadOptions,
    ) -> Result<crate::remote::ChunkPage> {
        if !(1..=512).contains(&limit) {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "chunk page limit must be in 1..=512",
            ));
        }
        let repository = self.repository.owner.clone();
        let snapshot = self.owner.clone();
        let runtime = self.repository.content.clone();
        self.repository
            .client
            .0
            .operations
            .run(options.operation.clone(), move |cancel| async move {
                let path = crab_remote_git::GitPath::new(path.as_bytes().to_vec())
                    .map_err(remote_error)?;
                let operation = options
                    .operation
                    .open_read(
                        &repository,
                        OperationKind::Content,
                        &cancel,
                        options.limits()?,
                    )
                    .await
                    .map_err(remote_error)?;
                let result = async {
                    let metadata = snapshot.blob_metadata(&path, &operation).await?;
                    if metadata.classification
                        != crab_remote_git::ContentClassification::CrabPointer
                    {
                        return Err(consumer_error(Error::new(
                            ErrorKind::UnsupportedCapability,
                            "file has no Crab chunk recipe",
                        )));
                    }
                    let blob = snapshot.read_blob(&path, &operation).await?;
                    let pointer =
                        crab_types::pointer::Pointer::parse(&blob.bytes).map_err(|source| {
                            consumer_error(Error::with_source(
                                ErrorKind::Corruption,
                                "invalid Crab pointer",
                                source,
                            ))
                        })?;
                    let page = runtime
                        .chunks(&pointer, start, limit, &operation)
                        .await
                        .map_err(consumer_error)?;
                    let response_bytes = std::mem::size_of::<crate::remote::ChunkPage>() as u64
                        + page
                            .chunks
                            .iter()
                            .map(|chunk| {
                                std::mem::size_of::<crate::remote::Chunk>() as u64
                                    + chunk.hash.len() as u64
                                    + chunk.xorb_hash.as_ref().map_or(0, |hash| hash.len() as u64)
                            })
                            .sum::<u64>();
                    operation
                        .charge(
                            crab_remote_git::BudgetDimension::ResponseBytes,
                            response_bytes,
                        )
                        .await?;
                    Ok(page)
                }
                .await;
                operation.finish(result).await.map_err(remote_error)
            })
            .await
    }

    /// Read exact Git bytes, including pointer text, within owner limits.
    pub fn read_blob(&self, path: GitPath) -> crate::Request<'_, Bytes, ReadOptions> {
        crate::Request::new(move |options| Box::pin(self.read_blob_with_options(path, options)))
    }

    async fn read_blob_with_options(&self, path: GitPath, options: ReadOptions) -> Result<Bytes> {
        let repository = self.repository.owner.clone();
        let snapshot = self.owner.clone();
        self.repository
            .client
            .0
            .operations
            .run(options.operation.clone(), move |cancel| async move {
                let limits = options.content_limits();
                let path = crab_remote_git::GitPath::new(path.as_bytes().to_vec())
                    .map_err(remote_error)?;
                let operation = options
                    .operation
                    .open_read(&repository, OperationKind::Content, &cancel, limits)
                    .await
                    .map_err(remote_error)?;
                let result = async {
                    let blob = snapshot.read_blob(&path, &operation).await?;
                    let range = options
                        .byte_range(blob.bytes.len() as u64)
                        .map_err(consumer_error)?;
                    Ok(blob.bytes.slice(range.start as usize..range.end as usize))
                }
                .await;
                operation.finish(result).await.map_err(remote_error)
            })
            .await
    }
}
