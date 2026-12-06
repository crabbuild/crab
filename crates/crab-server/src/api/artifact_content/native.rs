use std::{collections::HashMap, io, ops::Range, sync::Arc, time::Duration};

use axum::{
    body::Body,
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use bytes::{Bytes, BytesMut};
use crab_coordination::{
    GcReadBarrier,
    read_retention::{ReadRetentionLease, RetainedReadRoot},
    read_retention_runtime::{ReadRetentionCapture, RetainedRead},
};
use crab_metadata::capsule_protocol::{
    MAX_CATALOG_BYTES, PointerCatalogLookup, store_read_capture,
};
use crab_read::{
    ArtifactPointer, ProjectedArtifact, ProjectionSession, ReadError, VerifiedXorbCache,
    capsule_protocol::CapsuleRepositoryView,
};
use crab_remote_git::RepositoryIdentity;
use crab_storage::{Store, StoreLayout};
use futures_util::{StreamExt, TryStreamExt};
use tokio::{
    sync::{Mutex, OnceCell},
    time::Instant,
};
use tokio_util::sync::{CancellationToken, DropGuard};
use uuid::Uuid;

use crate::{
    api::{
        ApiError,
        dataset_timing::{Phase, ReadTiming},
        read_admission,
    },
    git::lfs,
    local_disk::StagingDirectory,
    repository::Repository,
    server::Server,
    transfer_admission,
};

use super::ContentRequest;

// The hydrator keeps its metadata files in private transfer staging. Payload
// caching stays disabled so previews cannot grow an unaccounted cache.
const CACHE_METADATA_BYTES: u64 = 8 * 1024 * 1024;
const RETAINED_PROJECTIONS: usize = 8;
const PROJECTION_REUSE_WINDOW: Duration = Duration::from_secs(10);

pub(super) struct Capture {
    admission: ReadRetentionCapture,
    repository: GcReadBarrier,
    global: GcReadBarrier,
}

impl Capture {
    pub(super) async fn observe(
        server: &Server,
        layout: &StoreLayout<Store>,
    ) -> Result<Self, ReadError> {
        let admission = server.content_retention.capture()?;
        let store = layout.store().inner();
        let (repository, global) = tokio::try_join!(
            GcReadBarrier::observe(Arc::clone(store), layout.repo_prefix()),
            GcReadBarrier::observe(Arc::clone(store), layout.global_prefix()),
        )?;
        Ok(Self {
            admission,
            repository,
            global,
        })
    }

    async fn validate(&self) -> Result<(), ReadError> {
        tokio::try_join!(self.repository.validate(), self.global.validate())?;
        Ok(())
    }

    async fn retain(
        self,
        layout: &StoreLayout<Store>,
        view: &CapsuleRepositoryView,
        lookup: &PointerCatalogLookup,
    ) -> Result<RetainedRead, ReadError> {
        let owner = blake3::hash(Uuid::now_v7().as_bytes()).to_hex().to_string();
        let (hash, size) = store_read_capture(
            layout,
            &owner,
            view.root(),
            view.capsule_run_pointers(),
            lookup,
        )
        .await?;
        let lease = ReadRetentionLease::create(
            Arc::clone(layout.store().inner()),
            layout.read_retention_claim_path(&owner),
            RetainedReadRoot::new(hash, size)?,
        )
        .await?;
        let retained = self.admission.retain(lease)?;
        // A sweep that crossed the capture may have missed the new claim.
        tokio::try_join!(self.repository.validate(), self.global.validate())?;
        retained.pin()?;
        Ok(retained)
    }
}

struct ProjectionRuntime {
    session: Arc<ProjectionSession>,
    retained: RetainedRead,
    _staging: Arc<StagingDirectory>,
}

type ProjectionSlot = OnceCell<Arc<ProjectionRuntime>>;

#[derive(Clone, PartialEq, Eq, Hash)]
struct ProjectionKey {
    repository: Uuid,
    ownership_epoch: u32,
    placement: RepositoryIdentity,
    state: String,
}

impl ProjectionKey {
    fn new(entry: &Repository, state: String) -> Self {
        Self {
            repository: entry.id,
            ownership_epoch: entry.ownership_epoch,
            placement: entry.identity.clone(),
            state,
        }
    }
}

struct CachedProjection {
    slot: Arc<ProjectionSlot>,
    expires: Instant,
    _cancel_expiry: DropGuard,
}

impl CachedProjection {
    fn usable(&self) -> bool {
        self.expires > Instant::now()
            && self
                .slot
                .get()
                .is_none_or(|runtime| runtime.retained.pin().is_ok())
    }
}

#[derive(Default)]
pub(in crate::api) struct ProjectionReuse {
    ranges: Arc<VerifiedXorbCache>,
    cached: Arc<Mutex<HashMap<ProjectionKey, CachedProjection>>>,
}

impl ProjectionReuse {
    async fn retained(&self, key: &ProjectionKey) -> Option<Arc<ProjectionRuntime>> {
        let cached = self.cached.lock().await;
        let entry = cached.get(key).filter(|entry| entry.usable())?;
        entry.slot.get().cloned()
    }

    async fn slot(&self, server: &Server, key: ProjectionKey) -> Arc<ProjectionSlot> {
        let mut cached = self.cached.lock().await;
        if let Some(entry) = cached.get(&key).filter(|entry| entry.usable()) {
            return Arc::clone(&entry.slot);
        }
        let victim = if cached.contains_key(&key) {
            Some(key.clone())
        } else if cached.len() == RETAINED_PROJECTIONS {
            cached
                .iter()
                .min_by_key(|(_, entry)| entry.expires)
                .map(|(key, _)| key.clone())
        } else {
            None
        };
        let evicted = victim.and_then(|key| cached.remove(&key));
        let slot = Arc::new(OnceCell::new());
        let expires = Instant::now() + PROJECTION_REUSE_WINDOW;
        let expiry = CancellationToken::new();
        cached.insert(
            key.clone(),
            CachedProjection {
                slot: Arc::clone(&slot),
                expires,
                _cancel_expiry: expiry.clone().drop_guard(),
            },
        );
        drop(cached);
        drop(evicted);

        // Eviction drops only the cache's ownership. Active reads and their
        // workers keep the runtime until the last verified range drains.
        let registry = Arc::downgrade(&self.cached);
        let expected = Arc::downgrade(&slot);
        let shutdown = server.cancellation.clone();
        server.receives.spawn(async move {
            tokio::select! {
                () = expiry.cancelled() => return,
                () = shutdown.cancelled() => {},
                () = tokio::time::sleep_until(expires) => {},
            }
            let Some(registry) = registry.upgrade() else {
                return;
            };
            let mut cached = registry.lock().await;
            if cached
                .get(&key)
                .is_some_and(|entry| std::ptr::eq(expected.as_ptr(), Arc::as_ptr(&entry.slot)))
            {
                let evicted = cached.remove(&key);
                drop(cached);
                drop(evicted);
            }
        });
        slot
    }

    #[cfg(test)]
    pub(in crate::api) async fn evict_for_qualification(&self) {
        let evicted = std::mem::take(&mut *self.cached.lock().await);
        drop(evicted);
        self.ranges.clear();
    }
}

pub(in crate::api) struct ProjectedRead {
    runtime: Arc<ProjectionRuntime>,
    permit: Arc<transfer_admission::TransferPermit>,
    cancel: CancellationToken,
    _cancel_on_drop: DropGuard,
}

impl ProjectedRead {
    // Reuse needs the state digest from this request's origin-revalidated view.
    // Each reader still holds its own permit and authorizes its own pointer.
    pub(in crate::api) async fn open(
        server: &Server,
        entry: &Repository,
        cancellation: &CancellationToken,
        reuse: Option<(&ProjectionReuse, &str)>,
        timing: Option<&ReadTiming>,
    ) -> Result<Option<Self>, ApiError> {
        let cancel = cancellation.child_token();
        let cancel_on_drop = cancel.clone().drop_guard();
        let permit = Phase::ProjectionWait
            .measure(timing, server.acquire_dataset_projection(&cancel))
            .await;
        let permit = match permit {
            Ok(permit) => Arc::new(permit),
            Err(transfer_admission::Error::Busy) => return Ok(None),
            Err(transfer_admission::Error::Cancelled) => return Err(ReadError::Cancelled.into()),
            Err(transfer_admission::Error::Coordination(error)) => {
                return Err(ReadError::from(error).into());
            }
        };
        let cached = match reuse {
            Some((reuse, state)) => {
                reuse
                    .retained(&ProjectionKey::new(entry, state.into()))
                    .await
            }
            None => None,
        };
        let runtime = match cached {
            Some(runtime) => runtime,
            None => {
                Self::capture(
                    server,
                    entry,
                    &cancel,
                    &permit,
                    reuse.map(|(reuse, _)| reuse),
                    timing,
                )
                .await?
            }
        };
        runtime.retained.pin().map_err(ReadError::from)?;
        Ok(Some(Self {
            runtime,
            permit,
            cancel,
            _cancel_on_drop: cancel_on_drop,
        }))
    }

    async fn capture(
        server: &Server,
        entry: &Repository,
        cancel: &CancellationToken,
        permit: &Arc<transfer_admission::TransferPermit>,
        reuse: Option<&ProjectionReuse>,
        timing: Option<&ReadTiming>,
    ) -> Result<Arc<ProjectionRuntime>, ApiError> {
        let capture = Phase::Capture
            .measure(timing, Capture::observe(server, &entry.layout))
            .await?;
        let view = Phase::GitView
            .measure(timing, entry.open_git_view())
            .await?;
        let slot = match reuse {
            Some(reuse) => Some(
                reuse
                    .slot(server, ProjectionKey::new(entry, view.state_digest()))
                    .await,
            ),
            None => None,
        };
        let initialize = || async {
            let catalog = view.pointer_catalog_lookup(&entry.layout, MAX_CATALOG_BYTES)?;
            let retained = Phase::Retain
                .measure(timing, capture.retain(&entry.layout, &view, &catalog))
                .await?;
            let _setup = Phase::Setup.start(timing);
            let staging = Arc::new(
                server
                    .local_staging
                    .create(CACHE_METADATA_BYTES, cancel)
                    .await
                    .map_err(io::Error::other)
                    .map_err(ReadError::from)?,
            );
            let cache = Arc::clone(&staging);
            let layout = entry.layout.clone();
            let shared_ranges = reuse.map(|reuse| {
                let mut identity =
                    blake3::Hasher::new_derive_key("Crab dataset projection cache v1");
                identity.update(entry.id.as_bytes());
                identity.update(&entry.ownership_epoch.to_be_bytes());
                identity.update(&entry.identity.placement_generation().to_be_bytes());
                (Arc::clone(&reuse.ranges), *identity.finalize().as_bytes())
            });
            let setup_permit = Arc::clone(permit);
            let session_retention = retained.clone();
            let session = tokio::task::spawn_blocking(move || {
                // Request cancellation can detach this blocking setup.
                let _permit = setup_permit;
                ProjectionSession::new(
                    layout,
                    catalog,
                    &cache.path().join("cache"),
                    session_retention,
                    shared_ranges,
                )
            })
            .await
            .map_err(|error| ReadError::Io(io::Error::other(error)))??;
            Ok::<_, ApiError>(Arc::new(ProjectionRuntime {
                session: Arc::new(session),
                retained,
                _staging: staging,
            }))
        };
        match slot {
            Some(slot) => {
                let waiting = Phase::SharedProjection.start(timing);
                let runtime = slot
                    .get_or_try_init(|| {
                        drop(waiting);
                        initialize()
                    })
                    .await?;
                Ok(Arc::clone(runtime))
            }
            None => initialize().await,
        }
    }

    pub(in crate::api) async fn bind(
        &self,
        pointer: ArtifactPointer,
    ) -> Result<ProjectedArtifact, ReadError> {
        self.runtime.session.bind(pointer).await
    }

    pub(in crate::api) async fn read(
        &self,
        server: &Server,
        artifact: &ProjectedArtifact,
        range: Range<u64>,
        length: usize,
    ) -> Result<Bytes, ReadError> {
        let (mut stream, work) = artifact.prepare_range(range, &self.cancel)?;
        // A cancelled HTTP body may drop the source before its lookup has
        // closed. Retain staging and the deployment permit through cleanup.
        let runtime = Arc::clone(&self.runtime);
        let permit = Arc::clone(&self.permit);
        server.receives.spawn(async move {
            let _owned = (runtime, permit);
            work.await;
        });
        let mut bytes = BytesMut::with_capacity(length);
        while let Some(chunk) = stream.try_next().await? {
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes.freeze())
    }
}

pub(super) async fn download(
    server: &Server,
    entry: &Repository,
    capture: Capture,
    view: CapsuleRepositoryView,
    pointer: ArtifactPointer,
    request: ContentRequest<'_>,
) -> Result<Response, ApiError> {
    let ContentRequest { method, headers } = request;
    let hash = pointer.hash();
    let size = pointer.size();
    let etag = format!("\"blake3-{hash}\"");
    let requested = if method == Method::GET {
        match lfs::requested_range(headers, size, &etag) {
            Ok(range) => range,
            Err(_) => {
                return Ok((
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    [
                        (header::ACCEPT_RANGES, "bytes".to_owned()),
                        (header::CONTENT_RANGE, format!("bytes */{size}")),
                    ],
                )
                    .into_response());
            }
        }
    } else {
        None
    };
    let catalog = view.pointer_catalog_lookup(&entry.layout, MAX_CATALOG_BYTES)?;
    let range = requested.clone().unwrap_or(0..size);
    let cancel = server.cancellation.child_token();
    let guard = cancel.clone().drop_guard();
    let artifact = pointer.bind(entry.layout.clone(), catalog).await?;
    let body = if method == Method::HEAD || range.is_empty() {
        capture.validate().await?;
        if range.is_empty() && hash != blake3::hash(b"") {
            return Err(ReadError::HashMismatch {
                requested: hash.to_hex().to_string(),
                actual: blake3::hash(b"").to_hex().to_string(),
            }
            .into());
        }
        Body::empty()
    } else {
        let admission = server.acquire_transfer(&cancel).await;
        let permit = match admission {
            Ok(permit) => Arc::new(permit),
            Err(transfer_admission::Error::Busy) => return Ok(read_admission::busy()),
            Err(transfer_admission::Error::Cancelled) => return Err(ReadError::Cancelled.into()),
            Err(transfer_admission::Error::Coordination(error)) => {
                return Err(ReadError::from(error).into());
            }
        };
        let retained = capture
            .retain(&entry.layout, &view, artifact.catalog())
            .await?;
        let staging = server
            .local_staging
            .create(CACHE_METADATA_BYTES, &cancel)
            .await
            .map_err(io::Error::other)
            .map_err(ReadError::from)?;
        let cache_admission = Arc::clone(&permit);
        let stream_range = range.clone();
        let stream_cancel = cancel.clone();
        let ((stream, work), staging) = tokio::task::spawn_blocking(move || {
            let _admission = cache_admission;
            let cache = staging.path().join("cache");
            let prepared =
                artifact.prepare_range(&cache, retained, stream_range, &stream_cancel)?;
            Ok::<_, ReadError>((prepared, staging))
        })
        .await
        .map_err(|error| ReadError::Io(io::Error::other(error)))??;
        let worker_permit = Arc::clone(&permit);
        server.receives.spawn(async move {
            let _owned = (staging, worker_permit);
            work.await;
        });
        let deadline = tokio::time::Instant::now() + crate::git::receive::REQUEST_BUDGET;
        Body::from_stream(
            stream
                .take_until(async move {
                    tokio::select! {
                        () = cancel.cancelled() => {}
                        () = tokio::time::sleep_until(deadline) => {}
                    }
                })
                .map(move |item| {
                    let _owned = (&permit, &guard);
                    item
                }),
        )
    };
    let mut response = (
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (header::ACCEPT_RANGES, "bytes".to_owned()),
            (
                header::CONTENT_LENGTH,
                (range.end - range.start).to_string(),
            ),
            (header::ETAG, etag),
        ],
        body,
    )
        .into_response();
    if let Some(range) = requested {
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
        let value = format!("bytes {}-{}/{size}", range.start, range.end - 1);
        if let Ok(value) = value.parse() {
            response.headers_mut().insert(header::CONTENT_RANGE, value);
        }
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn cached_projection_slots_expire_without_new_requests() {
        let server = Server::for_test(
            std::collections::BTreeMap::<(String, String), Repository>::new().into(),
            transfer_admission::TransferAdmission::new(
                Store::new(Arc::new(object_store::memory::InMemory::new())),
                "projection-test".into(),
                1,
            ),
        );
        let cache = ProjectionReuse::default();
        let mut key = ProjectionKey {
            repository: Uuid::new_v4(),
            ownership_epoch: 1,
            placement: RepositoryIdentity::new("provider", "repository", 1).unwrap(),
            state: "oldest".into(),
        };
        let oldest = Arc::downgrade(&cache.slot(&server, key.clone()).await);
        for index in 0..RETAINED_PROJECTIONS {
            tokio::time::advance(Duration::from_millis(1)).await;
            key.state = index.to_string();
            cache.slot(&server, key.clone()).await;
        }
        assert!(oldest.upgrade().is_none());
        assert_eq!(cache.cached.lock().await.len(), RETAINED_PROJECTIONS);

        tokio::time::advance(PROJECTION_REUSE_WINDOW).await;
        server.receives.close();
        server.receives.wait().await;
        assert!(cache.cached.lock().await.is_empty());
        server.shutdown_runtimes().await.unwrap();
    }
}
