//! Repository-scoped Cellar lookup of committed Xet chunks.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    extract::{Extension, Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use crab_coordination::read_retention_runtime::{ReadRetentionPin, RetainedRead};
use crab_metadata::capsule_protocol::{
    CapsuleSectionKind, MAX_CATALOG_BYTES, PointerCatalogLookup, PointerCatalogObject,
    XorbCatalogEntry,
};
use crab_read::capsule_protocol::CapsuleRepositoryView;
use crab_storage::{Store, StoreLayout};
use crab_xet::hash::MerkleHash;
use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use super::{Hub, HubError, staging::MAX_XORB_UPLOAD, xet};
use crate::{
    api::{artifact_content::Capture, read_admission},
    cells::{
        Address, CellClient, Error as CellError, MutationIdentity,
        application::Mutation,
        xet_index::{self, Partition, PlacementQuery, Plan, Position, Rows, Ticket, WriteBatch},
    },
    repository::Repository,
    server::{Server, http::owner::Admission},
};

const REPOSITORIES: usize = 8;
const REFRESH: Duration = Duration::from_secs(30);
const OFFER: Duration = Duration::from_secs(30);
const COLD_WAIT: Duration = Duration::from_secs(2);

type Key = (Uuid, u32);
type Slot = watch::Receiver<Build>;

enum Build {
    Pending,
    Ready(Arc<Index>),
    Unavailable,
}

struct CachedIndex {
    key: Key,
    refreshed_at: Option<Instant>,
    slot: Slot,
}

impl CachedIndex {
    fn fresh(&self) -> bool {
        self.refreshed_at
            .is_some_and(|ready| ready.elapsed() < REFRESH)
    }

    fn pending(&self) -> bool {
        matches!(*self.slot.borrow(), Build::Pending)
    }
}

#[derive(Default)]
pub(super) struct Dedup(Mutex<VecDeque<CachedIndex>>);

impl Dedup {
    fn slot(&self, server: &Arc<Server>, repository: Arc<Repository>) -> Result<Slot, HubError> {
        let key = (repository.id, repository.ownership_epoch);
        let mut repos = self.0.lock().map_err(|_| HubError::unavailable())?;
        repos.retain(|entry| entry.key == key || entry.fresh() || entry.pending());
        let mut previous = None;
        if let Some(index) = repos.iter().position(|entry| entry.key == key)
            && let Some(entry) = repos.remove(index)
        {
            if entry.fresh() || entry.pending() {
                let slot = entry.slot.clone();
                repos.push_back(entry);
                return Ok(slot);
            }
            if let Build::Ready(ready) = &*entry.slot.borrow() {
                previous = Some(Arc::clone(ready));
            };
        }
        if repos.len() == REPOSITORIES {
            let Some(index) = repos.iter().position(|entry| !entry.pending()) else {
                return Err(HubError::unavailable());
            };
            repos.remove(index);
        }
        let (ready, slot) = watch::channel(Build::Pending);
        repos.push_back(CachedIndex {
            key,
            refreshed_at: Some(Instant::now()),
            slot: slot.clone(),
        });
        drop(repos);
        let runtime = Arc::clone(server);
        server.receives.spawn(async move {
            let state = match Index::build(&runtime, &repository, previous).await {
                Ok(index) => {
                    index.hold_for_offers(&runtime);
                    Build::Ready(index)
                }
                Err(error) => {
                    tracing::debug!(repository = %repository.id, ?error, "Hugging Face dedup snapshot did not build");
                    Build::Unavailable
                }
            };
            ready.send_replace(state);
        });
        Ok(slot)
    }

    pub(super) fn invalidate(&self, repository: &Repository) {
        if let Ok(mut slots) = self.0.lock() {
            // A commit makes the snapshot stale. Keep a pending builder in
            // its slot so rapid publishes cannot start overlapping builds.
            for entry in slots
                .iter_mut()
                .filter(|entry| entry.key.0 == repository.id)
            {
                entry.refreshed_at = None;
            }
        }
    }

    // An Xet publication can be a dedup source before anyone probes its URL.
    pub(super) fn refresh(self: &Arc<Self>, server: &Arc<Server>, repository: Arc<Repository>) {
        self.invalidate(&repository);
        if let Ok(mut slot) = self.slot(server, Arc::clone(&repository)) {
            let dedup = Arc::clone(self);
            let runtime = Arc::clone(server);
            server.receives.spawn(async move {
                if matches!(*slot.borrow_and_update(), Build::Pending) {
                    tokio::select! {
                        () = runtime.cancellation.cancelled() => return,
                        changed = slot.changed() => if changed.is_err() { return; },
                    }
                }
                // When a commit raced an older build, that slot remains stale.
                let _ = dedup.slot(&runtime, repository);
            });
        }
    }

    async fn current(
        &self,
        server: &Arc<Server>,
        repository: Arc<Repository>,
    ) -> Option<Arc<Index>> {
        let mut slot = self.slot(server, repository).ok()?;
        if matches!(*slot.borrow_and_update(), Build::Pending) {
            tokio::time::timeout(COLD_WAIT, slot.changed())
                .await
                .ok()?
                .ok()?;
        }
        match &*slot.borrow() {
            Build::Ready(index) => Some(Arc::clone(index)),
            Build::Pending | Build::Unavailable => None,
        }
    }
}

fn catalog_position(view: &CapsuleRepositoryView) -> Position {
    let members = view
        .capsules()
        .iter()
        .filter(|capsule| {
            capsule
                .sections()
                .iter()
                .any(|section| section.kind() == CapsuleSectionKind::CatalogDelta)
        })
        .map(|capsule| capsule.hash().to_owned())
        .chain(
            view.capsule_controls()
                .iter()
                .filter(|control| control.has_catalog_delta())
                .map(|control| control.hash().to_owned()),
        )
        .collect();
    Position {
        root: view.root().digest().to_owned(),
        members,
    }
}

struct Index {
    client: Arc<CellClient>,
    repository: Uuid,
    position: Position,
    ticket: Ticket,
    retained: RetainedRead,
    candidates: tokio::sync::Mutex<()>,
}

type IndexRow = (String, XorbCatalogEntry);
type Placement = (xet_index::Hash, XorbCatalogEntry, Arc<ReadRetentionPin>);

impl Index {
    async fn build(
        server: &Server,
        repository: &Repository,
        previous: Option<Arc<Self>>,
    ) -> Result<Arc<Self>, HubError> {
        let client = server.cells().ok_or_else(HubError::unavailable)?;
        let _permit =
            read_admission::acquire_metadata(server).map_err(|_| HubError::unavailable())?;
        let capture = Capture::observe(server, &repository.layout)
            .await
            .map_err(HubError::content)?;
        let view = repository
            .open_git_view()
            .await
            .map_err(HubError::service)?;
        let position = catalog_position(&view);
        if let Some(previous) = previous
            && previous.position == position
            && previous.retained.pin().is_ok()
        {
            previous.refresh_candidates(server, repository.layout.clone(), view);
            return Ok(previous);
        }

        let lookup = view
            .pointer_catalog_lookup(&repository.layout, MAX_CATALOG_BYTES)
            .map_err(HubError::content)?;
        let retained = capture
            .retain(&repository.layout, &view, &lookup)
            .await
            .map_err(HubError::content)?;
        let directory = Address::XetIndex(Partition::directory(repository.id));
        let current = match client
            .query::<xet_index::Current>(directory, None, position.clone())
            .await
        {
            Ok(observed) => observed.output,
            Err(CellError::NotInitialized) => {
                client.initialize(directory).await.map_err(index_error)?;
                None
            }
            Err(error) => return Err(index_error(error)),
        };

        let ticket = if let Some(ticket) = current {
            ticket
        } else {
            match client
                .command::<xet_index::Begin>(
                    directory,
                    mutation().map_err(index_error)?,
                    position.clone(),
                )
                .await
                .map_err(index_error)?
                .output
            {
                Plan::Ready(ticket) => ticket,
                Plan::Build { ticket, after } => {
                    let (send, rows) = mpsc::channel(8);
                    let produce = async {
                        let result = match &after {
                            Some(from) => {
                                let members = position
                                    .members
                                    .difference(&from.members)
                                    .cloned()
                                    .collect();
                                stream_appended_xorbs(
                                    &lookup,
                                    repository.layout.store(),
                                    &members,
                                    &send,
                                )
                                .await
                            }
                            None => stream_catalog_xorbs(&view, &send).await,
                        };
                        drop(send);
                        result
                    };
                    let (read, write) =
                        tokio::join!(produce, write_index(&client, repository.id, ticket, rows));
                    write?;
                    read?;
                    retained.pin().map_err(index_error)?;
                    let published = client
                        .command::<xet_index::Publish>(
                            directory,
                            mutation().map_err(index_error)?,
                            ticket,
                        )
                        .await
                        .map_err(index_error)?
                        .output;
                    if !published {
                        return Err(HubError::unavailable());
                    }
                    tracing::debug!(repository = %repository.id, incremental = after.is_some(), "published the Hugging Face dedup index position");
                    ticket
                }
            }
        };
        let index = Arc::new(Self {
            client,
            repository: repository.id,
            position,
            ticket,
            retained,
            candidates: tokio::sync::Mutex::new(()),
        });
        index.refresh_candidates(server, repository.layout.clone(), view);
        Ok(index)
    }

    fn refresh_candidates(
        self: &Arc<Self>,
        server: &Server,
        layout: StoreLayout<Store>,
        view: CapsuleRepositoryView,
    ) {
        let index = Arc::clone(self);
        let cancel = server.cancellation.clone();
        let Ok(permit) = read_admission::acquire_bulk(server) else {
            return;
        };
        server.receives.spawn(async move {
            let _permit = permit;
            let Ok(_turn) = index.candidates.try_lock() else {
                return;
            };
            tokio::select! {
                () = cancel.cancelled() => {},
                result = index.update_candidates(&layout, &view) => {
                    if let Err(error) = result {
                        tracing::debug!(repository = %index.repository, ?error, "shared Xet dedup candidates unavailable");
                    }
                },
            }
        });
    }

    async fn update_candidates(
        &self,
        layout: &StoreLayout<Store>,
        view: &CapsuleRepositoryView,
    ) -> Result<(), HubError> {
        let directory = Address::XetIndex(Partition::directory(self.repository));
        let plan = self
            .client
            .query::<xet_index::PlanCandidates>(directory, None, self.ticket)
            .await
            .map_err(index_error)?
            .output;
        let xet_index::CandidatePlan::Build { after } = plan else {
            return Ok(());
        };
        let started = Instant::now();
        let pending_members = after.as_ref().map_or_else(
            || self.position.members.len(),
            |previous| self.position.members.difference(&previous.members).count(),
        );
        tracing::debug!(repository = %self.repository, pending_members, "Hub candidate projection started");
        let pin = self.retained.pin().map_err(index_error)?;
        let (send, rows) = mpsc::channel(16);
        let produce = async move {
            match after {
                Some(from) => {
                    let lookup = view
                        .pointer_catalog_lookup(layout, MAX_CATALOG_BYTES)
                        .map_err(HubError::content)?;
                    let members = self
                        .position
                        .members
                        .difference(&from.members)
                        .cloned()
                        .collect();
                    stream_appended_xorbs(&lookup, layout.store(), &members, &send).await
                }
                None => stream_catalog_xorbs(view, &send).await,
            }
        };
        let (read, write) = tokio::join!(
            produce,
            write_candidates(&self.client, self.repository, rows)
        );
        read?;
        write?;
        pin.ensure_valid().map_err(index_error)?;
        self.client
            .command::<xet_index::PublishCandidates>(
                directory,
                mutation().map_err(index_error)?,
                self.ticket,
            )
            .await
            .map_err(index_error)?;
        tracing::debug!(
            repository = %self.repository,
            pending_members,
            elapsed_ms = started.elapsed().as_millis(),
            "Hub candidate projection caught up"
        );
        Ok(())
    }

    fn hold_for_offers(&self, server: &Server) {
        // A published offer can outlive index eviction or a catalog refresh.
        let offered = self.retained.clone();
        let cancel = server.cancellation.clone();
        tokio::spawn(async move {
            let _offered = offered;
            tokio::select! {
                () = cancel.cancelled() => {},
                () = tokio::time::sleep(REFRESH + OFFER) => {},
            }
        });
    }

    async fn lookup(&self, hash: xet_index::Hash) -> Result<Option<Placement>, HubError> {
        let pin = self.retained.pin().map_err(index_error)?;
        let Some(xorb) = self.read_partition::<xet_index::Chunk, _>(hash).await? else {
            return Ok(None);
        };
        let entry = self.read_partition::<xet_index::Xorb, _>(xorb).await?;
        Ok(entry.map(|entry| (xorb, entry, pin)))
    }

    async fn read_partition<
        Q: crate::cells::application::Read<Input = PlacementQuery, Output = Option<T>>,
        T,
    >(
        &self,
        hash: xet_index::Hash,
    ) -> Result<Option<T>, HubError> {
        let address = Address::XetIndex(Partition::for_key(self.repository, &hash));
        let query = PlacementQuery {
            ticket: self.ticket,
            hash,
        };
        match self.client.query::<Q>(address, None, query).await {
            Ok(observed) => Ok(observed.output),
            Err(CellError::NotInitialized) => Ok(None),
            Err(error) => Err(index_error(error)),
        }
    }
}

fn mutation() -> Result<MutationIdentity, CellError> {
    let now = crate::cells::unix_now_ms()?;
    Ok(MutationIdentity {
        request_id: Uuid::now_v7(),
        issued_at_ms: now,
        expires_at_ms: now.saturating_add(60_000),
    })
}

pub(super) async fn remember_files(
    server: &Server,
    repository: Uuid,
    pointers: &BTreeMap<xet_index::Hash, Vec<u8>>,
) {
    let Some(client) = server.cells() else {
        return;
    };
    let mut groups: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for (sha256, pointer) in pointers {
        let Ok(pointer) = crab_types::pointer::Pointer::parse(pointer) else {
            continue;
        };
        groups
            .entry(Partition::for_key(repository, &pointer.file_hash))
            .or_default()
            .push(xet_index::FileIdentity {
                hash: pointer.file_hash,
                sha256: *sha256,
                size: pointer.size,
            });
    }
    stream::iter(partition_batches(groups))
        .map(|(partition, entries)| {
            write_partition::<xet_index::RecordFileIdentities>(&client, partition, entries)
        })
        .buffer_unordered(8)
        .for_each(|result| async {
            if let Err(error) = result {
                tracing::debug!(%repository, ?error, "Hugging Face file identities unavailable");
            }
        })
        .await;
}

pub(super) async fn remember_identity(
    server: &Server,
    repository: Uuid,
    identity: xet_index::FileIdentity,
) -> Result<(), HubError> {
    let client = server.cells().ok_or_else(HubError::unavailable)?;
    let partition = Partition::for_key(repository, &identity.hash);
    write_partition::<xet_index::RecordFileIdentities>(&client, partition, vec![identity])
        .await
        .map_err(index_error)
}

pub(super) async fn file_identities(
    server: &Server,
    repository: Uuid,
    hashes: BTreeSet<xet_index::Hash>,
) -> BTreeMap<xet_index::Hash, xet_index::FileIdentity> {
    let Some(client) = server.cells() else {
        return BTreeMap::new();
    };
    let mut groups: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for hash in hashes {
        groups
            .entry(Partition::for_key(repository, &hash))
            .or_default()
            .push(hash);
    }
    stream::iter(partition_batches(groups))
        .map(|(partition, hashes)| {
            client.query::<xet_index::FileIdentities>(Address::XetIndex(partition), None, hashes)
        })
        .buffer_unordered(8)
        .fold(BTreeMap::new(), |mut found, result| async move {
            if let Ok(observed) = result {
                found.extend(observed.output.into_iter().map(|entry| (entry.hash, entry)));
            }
            found
        })
        .await
}

pub(super) fn partition_batches<T>(
    groups: BTreeMap<Partition, Vec<T>>,
) -> impl Iterator<Item = (Partition, Vec<T>)> {
    groups.into_iter().flat_map(|(partition, entries)| {
        let mut entries = entries.into_iter();
        std::iter::from_fn(move || {
            let batch: Vec<_> = entries.by_ref().take(xet_index::CHUNK_BATCH).collect();
            (!batch.is_empty()).then_some((partition, batch))
        })
    })
}

pub(super) async fn write_partition<C: Mutation>(
    client: &CellClient,
    partition: Partition,
    input: C::Input,
) -> Result<C::Output, CellError>
where
    C::Input: Clone,
{
    let address = Address::XetIndex(partition);
    let identity = mutation()?;
    // An uninitialized request has no receipt. Retry the same batch after creation.
    let result = match client.command::<C>(address, identity, input.clone()).await {
        Err(CellError::NotInitialized) => {
            client.initialize(address).await?;
            client.command::<C>(address, identity, input).await
        }
        result => result,
    };
    Ok(result?.output)
}

async fn write_index(
    client: &CellClient,
    repository: Uuid,
    ticket: Ticket,
    mut rows: mpsc::Receiver<IndexRow>,
) -> Result<(), HubError> {
    let mut batch = Vec::with_capacity(16);
    let mut full = BTreeSet::new();
    while rows.recv_many(&mut batch, 16).await != 0 {
        let mut descriptors = Vec::with_capacity(batch.len());
        for (hash, entry) in batch.drain(..) {
            let xorb: xet_index::Hash = xet::file_hash(&hash)?.into();
            let partition = Partition::for_key(repository, &xorb);
            if !full.contains(&partition) {
                descriptors.push((partition, xorb, entry));
            }
        }

        // Seal only placements whose corresponding immutable descriptor was
        // acknowledged. A quota miss can otherwise strand a chunk behind an
        // unusable descriptor even when a later xorb also contains the chunk.
        let descriptors: Vec<_> = stream::iter(descriptors)
            .map(|(partition, xorb, entry)| async move {
                let hashes = entry
                    .chunks()
                    .iter()
                    .map(|chunk| xet::file_hash(chunk.hash()).map(xet_index::Hash::from))
                    .collect::<Result<Vec<_>, _>>()?;
                let stored =
                    write_index_batch(client, partition, ticket, Rows::Xorb(xorb, entry)).await?;
                Ok::<_, HubError>((partition, xorb, hashes, stored))
            })
            .buffered(8)
            .try_collect()
            .await?;
        let mut chunks: BTreeMap<Partition, Vec<_>> = BTreeMap::new();
        for (partition, xorb, hashes, stored) in descriptors {
            if !stored {
                full.insert(partition);
                continue;
            }
            for hash in hashes {
                let partition = Partition::for_key(repository, &hash);
                if !full.contains(&partition) {
                    chunks.entry(partition).or_default().push((hash, xorb));
                }
            }
        }

        let batches: Vec<_> = stream::iter(partition_batches(chunks))
            .map(|(partition, chunks)| async move {
                let stored =
                    write_index_batch(client, partition, ticket, Rows::Chunks(chunks)).await?;
                Ok::<_, HubError>((partition, stored))
            })
            .buffer_unordered(8)
            .try_collect()
            .await?;
        for (partition, stored) in batches {
            if !stored {
                full.insert(partition);
            }
        }
    }
    if !full.is_empty() {
        tracing::warn!(%repository, saturated_prefixes = full.len(), "Xet index writes reached their Cell budget");
    }
    Ok(())
}

async fn write_index_batch(
    client: &CellClient,
    partition: Partition,
    ticket: Ticket,
    rows: Rows,
) -> Result<bool, HubError> {
    match write_partition::<xet_index::Write>(client, partition, WriteBatch { ticket, rows }).await
    {
        Ok(true) => Ok(true),
        Err(CellError::XetIndexFull) => Ok(false),
        Ok(false) => Err(HubError::unavailable()),
        Err(error) => Err(index_error(error)),
    }
}

async fn write_candidates(
    client: &CellClient,
    repository: Uuid,
    mut rows: mpsc::Receiver<IndexRow>,
) -> Result<(), HubError> {
    let mut batch = Vec::with_capacity(128);
    while rows.recv_many(&mut batch, 128).await != 0 {
        let mut groups: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
        for (_, entry) in batch.drain(..) {
            for chunk in entry.chunks() {
                let hash = xet::file_hash(chunk.hash())?.into();
                groups
                    .entry(Partition::candidates(&hash))
                    .or_default()
                    .insert(hash);
            }
        }
        let groups = groups
            .into_iter()
            .map(|(partition, hashes)| (partition, hashes.into_iter().collect()))
            .collect();
        stream::iter(partition_batches(groups))
            .map(|(partition, hashes)| {
                write_partition::<xet_index::RecordCandidates>(
                    client,
                    partition,
                    (repository, hashes),
                )
            })
            .buffer_unordered(8)
            .try_for_each(|()| async { Ok(()) })
            .await
            .map_err(index_error)?;
    }
    Ok(())
}

async fn stream_catalog_xorbs(
    view: &CapsuleRepositoryView,
    send: &mpsc::Sender<IndexRow>,
) -> Result<(), HubError> {
    let mut catalog = view
        .pointer_catalog_inspection()
        .await
        .map_err(HubError::content)?;
    let read = async {
        while let Some(row) = catalog.next_object().await? {
            if let PointerCatalogObject::Xorb { hash, entry } = row
                && entry.encoded_size() <= MAX_XORB_UPLOAD as u64
                && send.send((hash, entry)).await.is_err()
            {
                break;
            }
        }
        Ok(())
    }
    .await;
    let read: Result<(), crab_metadata::error::MetadataError> = catalog.finish(read).await;
    read.map_err(HubError::content)
}

async fn stream_appended_xorbs(
    lookup: &PointerCatalogLookup,
    store: &Store,
    members: &BTreeSet<String>,
    send: &mpsc::Sender<IndexRow>,
) -> Result<(), HubError> {
    let mut keys = lookup
        .member_xorb_keys(store, members)
        .await
        .map_err(HubError::content)?
        .into_iter();
    loop {
        let selected: Vec<_> = keys.by_ref().take(32).collect();
        if selected.is_empty() {
            return Ok(());
        }
        // Resolve the new keys against the complete retained authority. The
        // lookup rejects immutable descriptor conflicts with prior publications.
        let resolved = lookup
            .xorbs(store, &selected)
            .await
            .map_err(HubError::content)?;
        if resolved.xorbs().len() != selected.len() {
            return Err(HubError::internal(
                "A committed Xet xorb is missing from the catalog",
            ));
        }
        for (hash, entry) in resolved.xorbs() {
            if entry.encoded_size() <= MAX_XORB_UPLOAD as u64
                && send.send((hash.clone(), entry.clone())).await.is_err()
            {
                return Ok(());
            }
        }
    }
}

pub(super) fn index_error(error: impl std::fmt::Display) -> HubError {
    tracing::debug!(%error, "Hugging Face dedup index unavailable");
    HubError::unavailable()
}

async fn placement(
    hub: &Hub,
    repository: Arc<Repository>,
    hash: xet_index::Hash,
) -> Option<Placement> {
    let index = hub.dedup.current(&hub.server, repository).await?;
    let _permit = read_admission::acquire_metadata(&hub.server).ok()?;
    index.lookup(hash).await.ok().flatten()
}

async fn shared_placement(
    hub: &Hub,
    target: &Repository,
    grant: xet::Grant,
    chunk: xet_index::Hash,
) -> Option<Placement> {
    let client = hub.server.cells()?;
    let principal = grant.principal(hub, HubError::not_found).await.ok()?;
    let index = Address::XetIndex(Partition::candidates(&chunk));
    let mut after = Uuid::nil();
    loop {
        let ids = client
            .query::<xet_index::Candidates>(index, None, (chunk, after))
            .await
            .ok()?
            .output;
        let more = ids.len() == xet_index::CANDIDATE_PAGE;
        for id in ids {
            after = id;
            if id == target.id {
                continue;
            }
            let Some(source) = hub.server.repositories.by_id(id) else {
                continue;
            };
            if super::copies::same_content_store(&source, target).is_err()
                || hub.admit_repository(&principal, &source).await.is_err()
            {
                continue;
            }
            let Some((xorb, entry, pin)) = placement(hub, Arc::clone(&source), chunk).await else {
                continue;
            };
            let offer = xet_index::XorbOffer {
                source: source.id,
                source_epoch: source.ownership_epoch,
                target_epoch: target.ownership_epoch,
            };
            let partition = Partition::for_key(target.id, &xorb);
            write_partition::<xet_index::OfferXorb>(
                &client,
                partition,
                (grant.credential(), xorb, offer),
            )
            .await
            .ok()?;
            return Some((xorb, entry, pin));
        }
        if !more {
            return None;
        }
    }
}

pub(super) async fn source_for_offer(
    hub: &Hub,
    principal: &crate::auth::Principal,
    target: &Repository,
    xorb: MerkleHash,
) -> Result<Option<Arc<Repository>>, HubError> {
    let Some(token) = principal.personal_token() else {
        return Ok(None);
    };
    let client = hub.server.cells().ok_or_else(HubError::unavailable)?;
    let hash = xorb.into();
    let address = Address::XetIndex(Partition::for_key(target.id, &hash));
    let offer = match client
        .query::<xet_index::ReusedXorb>(address, None, (token.grant_identity().0, hash))
        .await
    {
        Ok(result) => result.output,
        Err(CellError::NotInitialized) => None,
        Err(error) => return Err(index_error(error)),
    };
    let Some(offer) = offer else {
        return Ok(None);
    };
    let Some(source) = hub.server.repositories.by_id(offer.source) else {
        return Ok(None);
    };
    if offer.target_epoch != target.ownership_epoch
        || offer.source_epoch != source.ownership_epoch
        || super::copies::same_content_store(&source, target).is_err()
    {
        return Ok(None);
    }
    match hub
        .admit_repository(&principal.clone().with_repository_owner(None), &source)
        .await
    {
        Ok(_) => Ok(Some(source)),
        Err(error) if error.status == StatusCode::NOT_FOUND => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) async fn lookup(
    State(hub): State<Hub>,
    Path((id, prefix, hash)): Path<(Uuid, String, String)>,
    headers: HeaderMap,
    owner: Option<Extension<Arc<Admission>>>,
) -> Result<Response, HubError> {
    let (repository, grant) = xet::authorize(
        &hub,
        &headers,
        id,
        owner.map(|value| value.0),
        xet::Scope::Write,
    )
    .await?;
    // Older hf_xet releases use `default` for the lookup as well as for uploads.
    if prefix != "default" && prefix != "default-merkledb" {
        return Err(HubError::not_found());
    }
    let chunk = xet::file_hash(&hash)?;
    let key = xet::dedup_key(&hub, id, chunk)?;
    let started = Instant::now();
    let ((hash, entry, pin), shared) =
        match placement(&hub, Arc::clone(&repository), chunk.into()).await {
            Some(found) => (found, false),
            None => match tokio::time::timeout(
                COLD_WAIT,
                shared_placement(&hub, &repository, grant, chunk.into()),
            )
            .await
            {
                Ok(Some(found)) => (found, true),
                result => {
                    let reason = if result.is_err() {
                        "shared_timeout"
                    } else {
                        "no_available_candidate"
                    };
                    tracing::debug!(
                        reason,
                        elapsed_us = started.elapsed().as_micros(),
                        "Hub dedup lookup missed"
                    );
                    return Err(HubError::not_found());
                }
            },
        };
    let bytes = tokio::task::spawn_blocking(move || {
        let chunks = entry
            .chunks()
            .iter()
            .map(|chunk| Ok((xet::file_hash(chunk.hash())?, chunk.uncompressed_size())))
            .collect::<Result<Vec<_>, HubError>>()?;
        let bytes = crab_xet::shard::dedup_shard(MerkleHash::from(hash), &chunks, key, OFFER)
            .map_err(HubError::corrupt)?;
        pin.ensure_valid().map_err(index_error)?;
        Ok::<_, HubError>(bytes)
    })
    .await
    .map_err(index_error)?
    .map_err(|_| HubError::not_found())?;
    tracing::debug!(
        elapsed_us = started.elapsed().as_micros(),
        shared,
        "Hugging Face Cellar dedup lookup hit"
    );
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/octet-stream")],
        bytes,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn quota_rejection_preserves_acknowledged_placements_and_other_prefixes() {
        use crate::cells::{application, runtime};
        use cellar::sdk::ShutdownMode;
        use crab_metadata::capsule_protocol::XorbChunkEntry;

        let local = tempfile::tempdir().unwrap();
        let port = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = port.local_addr().unwrap();
        drop(port);
        let app = application::compiled_with_xet_limit(None, 256 * 1024).unwrap();
        let running = runtime::test_node_with_application(local.path(), address, app).await;
        let client = &running.client;
        let repository = Uuid::now_v7();
        let directory = Address::XetIndex(Partition::directory(repository));
        client.initialize(directory).await.unwrap();

        let old_xorb = [0xa1; 32];
        let oversized = [0xa2; 32];
        let healthy = [0xb1; 32];
        let existing = [0xc1; 32];
        let shared = [0xd1; 32];
        let omitted = [0xe1; 32];
        let entry = |hash, chunks: Vec<_>| {
            (
                MerkleHash::from(hash).hex(),
                XorbCatalogEntry::new(
                    1024 * 1024,
                    "d".repeat(64),
                    chunks
                        .into_iter()
                        .map(|key| XorbChunkEntry::new(MerkleHash::from(key).hex(), 16 * 1024))
                        .collect(),
                ),
            )
        };
        let mut latest = None;
        for (members, rows) in [
            (vec!["1".repeat(64)], vec![entry(old_xorb, vec![existing])]),
            (
                vec!["1".repeat(64), "2".repeat(64)],
                vec![
                    entry(oversized, {
                        let mut chunks = vec![omitted; 4096];
                        chunks[0] = shared;
                        chunks
                    }),
                    entry(healthy, vec![shared]),
                ],
            ),
        ] {
            let plan = client
                .command::<xet_index::Begin>(
                    directory,
                    mutation().unwrap(),
                    Position {
                        root: "a".repeat(64),
                        members: members.into_iter().collect(),
                    },
                )
                .await
                .unwrap();
            let Plan::Build { ticket, .. } = plan.output else {
                panic!("expected a fresh projection");
            };
            let (send, ready) = mpsc::channel(2);
            for row in rows {
                send.send(row).await.unwrap();
            }
            drop(send);
            write_index(client, repository, ticket, ready)
                .await
                .unwrap();
            assert!(
                client
                    .command::<xet_index::Publish>(directory, mutation().unwrap(), ticket)
                    .await
                    .unwrap()
                    .output
            );
            latest = Some(ticket);
        }
        let ticket = latest.unwrap();
        for (hash, expected) in [
            (existing, Some(old_xorb)),
            (shared, Some(healthy)),
            (omitted, None),
        ] {
            let placement = client
                .query::<xet_index::Chunk>(
                    Address::XetIndex(Partition::for_key(repository, &hash)),
                    None,
                    PlacementQuery { ticket, hash },
                )
                .await;
            assert_eq!(
                placement
                    .map(|reply| reply.output)
                    .or_else(|error| match error {
                        CellError::NotInitialized => Ok(None),
                        error => Err(error),
                    })
                    .unwrap(),
                expected,
            );
        }
        running.node.shutdown(ShutdownMode::Preserve).await.unwrap();
    }

    #[tokio::test]
    async fn committed_xorb_delta_survives_a_cold_projection_and_preserves_existing_placements() {
        use crate::tests::{
            git,
            http::Harness,
            xet::{SOURCE_FILE, UNRELATED_FILE, publish_history},
        };
        use crab_metadata::capsule_protocol::PointerCatalog;

        let h = Harness::with_ci_key("dedup-replay").await;
        let repo = h
            .server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        let mut catalog = PointerCatalog::new();
        SOURCE_FILE.stage(&repo.layout, &mut catalog).await;
        let pointer = SOURCE_FILE.pointer(SOURCE_FILE.content.len(), SOURCE_FILE.shard_hash);
        let history = git::history_with_entries(&[("source.bin", 0o100644, pointer.as_bytes())]);
        publish_history(&repo.layout, "refs/heads/source", history, catalog).await;
        let initial = Index::build(&h.server, &repo, None).await.unwrap();
        let source = xet::file_hash(SOURCE_FILE.xorb_hash).unwrap().into();
        let appended = xet::file_hash(UNRELATED_FILE.xorb_hash).unwrap().into();
        assert!(initial.lookup(source).await.unwrap().is_some());
        assert!(initial.lookup(appended).await.unwrap().is_none());

        let mut catalog = PointerCatalog::new();
        UNRELATED_FILE.stage(&repo.layout, &mut catalog).await;
        let pointer =
            UNRELATED_FILE.pointer(UNRELATED_FILE.content.len(), UNRELATED_FILE.shard_hash);
        let history = git::history_with_entries(&[("new.bin", 0o100644, pointer.as_bytes())]);
        publish_history(&repo.layout, "refs/heads/append", history, catalog).await;
        let advanced = Index::build(&h.server, &repo, Some(Arc::clone(&initial)))
            .await
            .unwrap();
        assert_ne!(initial.ticket, advanced.ticket);
        assert!(initial.lookup(appended).await.unwrap().is_none());
        assert!(advanced.lookup(source).await.unwrap().is_some());
        let cold = Index::build(&h.server, &repo, None).await.unwrap();
        assert_eq!(advanced.ticket, cold.ticket);
        let (hash, _, pin) = cold.lookup(appended).await.unwrap().unwrap();
        assert_eq!(MerkleHash::from(hash).hex(), UNRELATED_FILE.xorb_hash);
        assert!(pin.ensure_valid().is_ok());
        drop(pin);
        drop(cold);
        drop(advanced);
        drop(initial);
        drop(repo);
        h.close().await;
    }
}
