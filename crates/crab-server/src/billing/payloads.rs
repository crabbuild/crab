use crate::cells::billing::inventory::{Change, Header, Origin};
use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use crab_metadata::capsule_protocol::{
    HistorySegment, MAX_HISTORY_CHAIN_BYTES, MAX_HISTORY_CHAIN_SEGMENTS, PackSourceDescriptor,
    PackSourceKind, PointerCatalogInspection, PointerCatalogObject, inspect_pointer_catalog,
    load_capsule_run_control, load_history_chain, load_layered_checkpoint, load_root,
};
use crab_read::{
    ReadError,
    capsule_protocol::{
        CapsuleReadLimits, CapsuleRepositoryCapture, CapsuleRepositoryView,
        install_git_packs_from_store, install_layered_checkpoint,
    },
};
use crab_storage::{Store, StoreLayout};
use futures_util::{StreamExt, future::BoxFuture, stream};
use object_store::path::Path;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    cells::repository::git_publication::BillingPosition, integrity, metrics::CaptureSource,
    repository::Repository, server::Server,
};

use super::{Billing, Error, assets::matches_placement, payload_projection::Projection};

const BATCH: usize = 64;
const CAPTURE_BUDGET: Duration = Duration::from_secs(12 * 60);

impl Billing {
    pub(crate) async fn run_payload_capture(&self, server: &Server) {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                () = server.cancellation.cancelled() => return,
                _ = interval.tick() => {}
            }
            if let Err(error) = self.capture_payloads(server).await {
                server
                    .metrics
                    .billing()
                    .capture_failure(CaptureSource::Payload);
                tracing::warn!(%error, "Retained Git payload sweep deferred");
            }
        }
    }

    pub(crate) async fn capture_payloads(&self, server: &Server) -> Result<(), Error> {
        let accounts = self.payers().await?;
        if accounts.is_empty() {
            return Ok(());
        }
        let enrolled = server
            .repositories
            .values()
            .into_iter()
            .filter(|repository| {
                repository
                    .owning_organization()
                    .is_some_and(|id| accounts.contains(&id))
            });
        stream::iter(enrolled).for_each_concurrent(2, |repository| -> BoxFuture<'_, ()> {
            Box::pin(async move {
                let cancel = server.cancellation.child_token();
                let capture = self.capture_retained_payloads(server, &repository, &cancel);
                tokio::pin!(capture);
                tokio::select! {
                    result = &mut capture => {
                        if let Err(error) = result && !cancel.is_cancelled() {
                            server.metrics.billing().capture_failure(CaptureSource::Payload);
                            tracing::warn!(repository_id = %repository.id, %error, "Retained Git payload capture deferred");
                        }
                    }
                    () = tokio::time::sleep(CAPTURE_BUDGET) => {
                        // Drain the Git scanner before its private object store is released.
                        cancel.cancel();
                        let _ = capture.await;
                        if !server.cancellation.is_cancelled() {
                            server.metrics.billing().capture_failure(CaptureSource::Payload);
                        }
                    }
                }
            })
        }).await;
        if !server.cancellation.is_cancelled() {
            let catalog = server.catalog().ok_or(Error::Reconcile)?;
            let (snapshot, _) = catalog.load_snapshot().await.map_err(Error::AssetCatalog)?;
            self.capture_retired_repositories(server, &catalog, &snapshot, &accounts)
                .await;
        }
        Ok(())
    }

    pub(crate) async fn capture_retained_payloads(
        &self,
        server: &Server,
        repository: &Repository,
        cancellation: &CancellationToken,
    ) -> Result<(), Error> {
        let Some(organization) = repository.owning_organization() else {
            return Ok(());
        };
        let current = super::lifecycle::Scope::Epoch(
            organization,
            repository.id,
            i64::from(repository.ownership_epoch),
        );
        if self.account(organization).await?.is_none()
            || self
                .lifecycle(current)
                .await?
                .rows
                .iter()
                .any(|r| r.outgoing())
        {
            return Ok(());
        }
        let _permit = tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err(ReadError::Cancelled.into()),
            permit = server.maintenance_admission.acquire() => permit.map_err(|_| ReadError::Cancelled)?,
        };
        let catalog = server.catalog().ok_or(Error::Reconcile)?;
        let binding = catalog
            .current_repository(repository.id)
            .await
            .map_err(Error::AssetCatalog)?;
        if !matches_placement(&catalog, &binding, repository) {
            return Err(Error::Reconcile);
        }
        if !self
            .complete_import(&catalog, &binding, cancellation)
            .await?
        {
            return Ok(());
        }
        if !self
            .complete_transfer(
                server,
                &catalog,
                &binding,
                i64::from(binding.ownership_epoch),
                cancellation,
            )
            .await?
        {
            return Ok(());
        }
        if !self
            .complete_restoration(
                server,
                &catalog,
                &binding,
                i64::from(binding.ownership_epoch),
                cancellation,
            )
            .await?
        {
            return Ok(());
        }
        self.recover_root_transition(server, repository).await?;
        self.advance_history_retirement(server, repository).await?;
        self.resume_history_sweep(server, repository, cancellation)
            .await?;
        if let Some(projection) =
            Projection::load(self, &catalog, repository, organization, None).await?
        {
            projection
                .replay(self, &catalog, repository, cancellation, None)
                .await?;
            self.acknowledge_history_retirement(repository.id).await?;
            self.prune_applied_history_captures(server, repository, cancellation)
                .await?;
            if self
                .queue_history_sweep(server, repository, cancellation)
                .await?
            {
                self.resume_history_sweep(server, repository, cancellation)
                    .await?;
            }
            self.expire_unlinked_lfs(server, repository, cancellation)
                .await?;
            return Ok(());
        }
        let cells = server.cells().ok_or(crate::cells::Error::Unavailable)?;
        let position = || cells.query::<BillingPosition>(repository.id, None, ());
        let Some(sequence) = position().await?.output else {
            return Ok(());
        };
        // A Cell acknowledgement by itself cannot anchor a replay after a
        // partial database restore. Its provider observation must also be durable.
        if self
            .read::<crate::cells::billing::publication::Position>(repository.id)
            .await?
            != (sequence, true)
        {
            return Err(Error::Reconcile);
        }
        let layout = &repository.layout;
        let root = load_root(layout).await.map_err(ReadError::from)?;
        let capture = CapsuleRepositoryCapture::from_root(layout.clone(), root).await?;
        let frontier = frontier_digest(&capture)?;
        let view = capture
            .metadata_view(CapsuleReadLimits {
                max_capsule_bytes: integrity::MAX_CONTROL_BYTES,
                max_frontier_bytes: integrity::MAX_CONTROL_BYTES,
            })
            .await?;
        if position().await?.output != Some(sequence) {
            return Ok(());
        }
        let root_digest = view.root().digest();
        let histories = history(layout, &view).await?;
        let view_digest = view.state_digest();
        let provider = &catalog.root().provider_namespace;
        let prefix = layout.repo_prefix();
        let generation =
            i64::try_from(binding.placement_generation).map_err(|_| Error::Reconcile)?;
        let epoch = i64::from(binding.ownership_epoch);
        let scope = crate::cells::billing::physical::Target {
            repository: repository.id,
            organization,
            epoch,
            generation,
        };
        let stored = self.header(scope, provider, prefix).await?;
        if stored
            .as_ref()
            .is_some_and(|h| h.retired.is_some() || h.origin != Origin::Scan)
        {
            return Ok(());
        }
        let (id, cursor) = if let Some(g) = stored.and_then(|h| h.git) {
            if g.completed.is_some() {
                return Ok(());
            }
            if g.root != root_digest
                || g.view != view_digest
                || g.sequence != sequence
                || g.frontier != frontier
            {
                self.inventory(Change::ResetGit(g.id)).await?;
                return Ok(());
            }
            (g.id, g.next)
        } else {
            let mut h = Header::new(scope, provider, prefix, Origin::Scan);
            h.pin_git(
                self,
                &capture,
                &view,
                sequence,
                crab_storage::ETag {
                    e_tag: None,
                    version: None,
                },
            )
            .await?;
            let id = h.git.as_ref().ok_or(Error::Reconcile)?.id;
            if !self
                .inventory(Change::Open(Box::new(h), None, Vec::new()))
                .await?
            {
                return Ok(());
            }
            (id, 0)
        };
        let mut writer = PayloadWriter::new(self, layout, cancellation, id, sequence, None, None);
        let Some(end) = writer.scan_baseline(&view, histories, cursor).await? else {
            return Ok(());
        };
        check_cancel(cancellation)?;
        let current = load_root(layout).await.map_err(ReadError::from)?;
        if current.record().digest() != root_digest
            || frontier_digest(
                &CapsuleRepositoryCapture::from_root(layout.clone(), current).await?,
            )? != frontier
            || position().await?.output != Some(sequence)
        {
            return Err(Error::Reconcile);
        }
        let binding = catalog
            .current_repository(repository.id)
            .await
            .map_err(Error::AssetCatalog)?;
        if !matches_placement(&catalog, &binding, repository) {
            return Err(Error::Reconcile);
        }
        self.inventory(Change::Progress(id, end, None, true))
            .await?;
        Ok(())
    }
}

pub(super) async fn history(
    layout: &StoreLayout<Store>,
    view: &CapsuleRepositoryView,
) -> Result<Vec<HistorySegment>, Error> {
    match view.root().root().history() {
        Some(pointer) => Ok(load_history_chain(
            layout,
            pointer,
            MAX_HISTORY_CHAIN_SEGMENTS,
            MAX_HISTORY_CHAIN_BYTES,
        )
        .await
        .map_err(ReadError::from)?),
        None => Ok(Vec::new()),
    }
}

pub(super) fn frontier_digest(capture: &CapsuleRepositoryCapture) -> Result<String, Error> {
    let mut digest = blake3::Hasher::new_derive_key("crab billing baseline ref frontier v1");
    for head in capture.committed_ref_heads() {
        let body = head?.encode().map_err(Error::PublicationRecord)?;
        digest.update(&(body.len() as u64).to_be_bytes());
        digest.update(&body);
    }
    Ok(digest.finalize().to_hex().to_string())
}

pub(super) async fn save_frontier(
    billing: &Billing,
    baseline: Uuid,
    capture: &CapsuleRepositoryCapture,
) -> Result<(), Error> {
    let mut heads = capture.committed_ref_heads();
    while heads.len() != 0 {
        let rows = heads
            .by_ref()
            .take(8)
            .map(|head| {
                let head = head?;
                let record = head.encode().map_err(Error::PublicationRecord)?;
                Ok((head.ref_name().to_owned(), record.to_vec()))
            })
            .collect::<Result<Vec<_>, Error>>()?;
        billing.save_heads(baseline, payload::INITIAL, rows).await?;
    }
    Ok(())
}

use crate::cells::billing::payload::{self, Metadata};
#[cfg(test)]
use crate::cells::billing::payload::{Object, View};

pub(super) async fn clocks(
    cells: &crate::cells::CellClient,
    scope: crate::cells::billing::physical::Target,
    baseline: Uuid,
    mut after: i64,
    through: i64,
) -> Result<Vec<payload::Clock>, Error> {
    let mut rows = Vec::new();
    while after < through {
        let page = cells
            .query::<payload::Clocks>(
                crate::cells::Address::Billing,
                None,
                (scope, baseline, after, through),
            )
            .await?
            .output;
        let Some(last) = page.last() else { break };
        after = last.step;
        let done = page.len() < 128;
        rows.extend(page);
        if done {
            break;
        }
    }
    Ok(rows)
}

impl Billing {
    #[cfg(test)]
    pub(crate) async fn payload_steps(&self, baseline: Uuid) -> Vec<(payload::Step, bool)> {
        self.read::<payload::Steps>(baseline).await.unwrap()
    }

    pub(super) async fn save_heads(
        &self,
        baseline: Uuid,
        step: i64,
        rows: Vec<(String, Vec<u8>)>,
    ) -> Result<(), Error> {
        for page in rows.chunks(8) {
            if !super::write::<payload::SaveHeads>(&self.cells, (baseline, step, page.to_vec()))
                .await?
                .output
            {
                return Err(Error::Reconcile);
            }
        }
        Ok(())
    }

    pub(crate) async fn payload_heads(
        &self,
        baseline: Uuid,
        through: i64,
    ) -> Result<Vec<(String, Vec<u8>)>, Error> {
        let mut rows = Vec::new();
        let mut after = None;
        loop {
            let page = self
                .read::<payload::Heads>((baseline, through, after))
                .await?;
            after = page.last().map(|r| r.0.clone());
            let done = page.len() < 8;
            rows.extend(page);
            if rows.len() > crab_metadata::capsule_protocol::MAX_CAPSULE_REF_HEADS {
                return Err(Error::Reconcile);
            }
            if done {
                return Ok(rows);
            }
        }
    }

    #[cfg(test)]
    pub(super) async fn publish_payload(
        &self,
        baseline: Uuid,
        previous: Option<i64>,
        step: i64,
    ) -> Result<(), Error> {
        if !super::write::<payload::Publish>(&self.cells, (baseline, previous, step))
            .await?
            .output
        {
            return Err(Error::Reconcile);
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn payload_objects(
        &self,
        baseline: Uuid,
        view: View,
    ) -> Result<Vec<Object>, Error> {
        let mut rows = Vec::new();
        let mut after = None;
        loop {
            let page = self
                .read::<payload::Page>((baseline, view.clone(), after))
                .await?;
            after = page.last().map(|o| (o.object_key.clone(), o.opened));
            let done = page.len() < 128;
            rows.extend(page);
            if done {
                return Ok(rows);
            }
        }
    }
}

pub(super) struct PayloadWriter<'a> {
    billing: &'a Billing,
    layout: &'a StoreLayout<Store>,
    cancellation: &'a CancellationToken,
    id: Uuid,
    sequence: i64,
    previous: Option<i64>,
    retirement_event: Option<Uuid>,
    pending: BTreeMap<Path, Metadata>,
}

impl<'a> PayloadWriter<'a> {
    pub(super) fn new(
        billing: &'a Billing,
        layout: &'a StoreLayout<Store>,
        cancellation: &'a CancellationToken,
        id: Uuid,
        sequence: i64,
        previous: Option<i64>,
        retirement_event: Option<Uuid>,
    ) -> Self {
        Self {
            billing,
            layout,
            cancellation,
            id,
            sequence,
            previous,
            retirement_event,
            pending: BTreeMap::new(),
        }
    }

    pub(super) async fn scan_baseline(
        &mut self,
        view: &CapsuleRepositoryView,
        histories: Vec<HistorySegment>,
        cursor: i32,
    ) -> Result<Option<i32>, Error> {
        let mut cursor = usize::try_from(cursor).map_err(|_| Error::Reconcile)?;
        let end = histories.len().checked_add(1).ok_or(Error::Reconcile)?;
        if cursor > end {
            return Err(Error::Reconcile);
        }
        // Each checkpoint owns its authenticated refs and pointer catalog.
        // Advance only after its complete physical inventory is durable.
        while cursor < end {
            check_cancel(self.cancellation)?;
            if cursor == 0 {
                self.current(view).await?;
            } else {
                self.historical(&histories[cursor - 1]).await?;
            }
            self.flush().await?;
            let previous = i32::try_from(cursor).map_err(|_| Error::Reconcile)?;
            if !self
                .billing
                .inventory(Change::Progress(
                    self.id,
                    previous,
                    self.retirement_event,
                    false,
                ))
                .await?
            {
                return Ok(None);
            }
            cursor += 1;
        }
        Ok(Some(i32::try_from(end).map_err(|_| Error::Reconcile)?))
    }

    pub(super) async fn current(&mut self, view: &CapsuleRepositoryView) -> Result<(), Error> {
        for source in view
            .layered_checkpoint()
            .into_iter()
            .flat_map(|checkpoint| checkpoint.sources())
            .chain(view.capsule_run_sources())
        {
            self.git_source(source).await?;
        }
        self.catalog(view.pointer_catalog_inspection().await?)
            .await?;
        if !view.refs().is_empty() {
            let workspace = bare_repository()?;
            install_git_packs_from_store(
                view,
                self.layout,
                workspace.path(),
                integrity::MAX_DEPENDENCY_GIT_BYTES,
                None,
                self.cancellation,
            )
            .await?;
            self.lfs(workspace.path().to_owned(), view.refs()).await?;
        }
        Ok(())
    }

    pub(super) async fn historical(&mut self, segment: &HistorySegment) -> Result<(), Error> {
        let checkpoint = load_layered_checkpoint(
            self.layout,
            segment.checkpoint(),
            integrity::MAX_CONTROL_BYTES,
        )
        .await
        .map_err(ReadError::from)?;
        let mut runs: BTreeMap<_, _> = segment
            .capsule_runs()
            .iter()
            .map(|run| (run.hash(), run))
            .collect();
        for source in checkpoint.sources() {
            if source.kind() == PackSourceKind::CapsuleRun
                && let Some(run) = runs.remove(source.object_hash())
                && run.size() != source.object_size()
            {
                return Err(Error::Reconcile);
            }
            self.git_source(source).await?;
        }
        for run in runs.values() {
            check_cancel(self.cancellation)?;
            let (control, _) = load_capsule_run_control(self.layout, run)
                .await
                .map_err(ReadError::from)?;
            let payload = control.git_packs().iter().try_fold(0u64, |total, pack| {
                total
                    .checked_add(pack.pack().length())
                    .ok_or(Error::Reconcile)
            })?;
            self.record(
                self.layout.capsule_path(run.hash()),
                "git",
                run.size(),
                payload,
            )
            .await?;
        }
        let catalog = inspect_pointer_catalog(
            self.layout,
            checkpoint.catalog(),
            &[],
            &[],
            crab_metadata::capsule_protocol::MAX_CATALOG_BYTES,
        )
        .await
        .map_err(ReadError::from)?;
        self.catalog(catalog).await?;
        if !segment.refs().is_empty() {
            let workspace = bare_repository()?;
            install_layered_checkpoint(
                &checkpoint,
                self.layout,
                workspace.path(),
                integrity::MAX_DEPENDENCY_GIT_BYTES,
            )
            .await?;
            self.lfs(workspace.path().to_owned(), segment.refs())
                .await?;
        }
        Ok(())
    }

    async fn git_source(&mut self, source: &PackSourceDescriptor) -> Result<(), Error> {
        let key = match source.kind() {
            PackSourceKind::CapsuleRun => self.layout.capsule_path(source.object_hash()),
            PackSourceKind::PackLayer => self.layout.capsule_pack_layer_path(source.object_hash()),
        };
        self.record(
            key,
            "git",
            source.object_size(),
            source.compressed_bytes().map_err(ReadError::from)?,
        )
        .await
    }

    async fn catalog(&mut self, mut catalog: PointerCatalogInspection) -> Result<(), Error> {
        let result = async {
            while let Some(object) = catalog.next_object().await.map_err(ReadError::from)? {
                let (key, size) = match object {
                    PointerCatalogObject::Shard { hash, entry } => {
                        (self.layout.shard_path(&hash), entry.encoded_size())
                    }
                    PointerCatalogObject::Xorb { hash, entry } => {
                        (self.layout.xorb_path(&hash), entry.encoded_size())
                    }
                };
                self.record(key, "xet", size, size).await?;
            }
            Ok::<_, Error>(())
        }
        .await;
        // Cursor cleanup can outlive a blocking catalog read. Always drain it.
        let cleanup = catalog.finish::<_, ReadError>(Ok(())).await;
        result?;
        cleanup?;
        Ok(())
    }

    async fn lfs(
        &mut self,
        git_dir: PathBuf,
        refs: &BTreeMap<String, String>,
    ) -> Result<(), Error> {
        let refs = refs
            .iter()
            .map(|(name, oid)| (name.clone(), oid.clone()))
            .collect::<Vec<_>>();
        let cancel = self.cancellation.clone();
        let objects = tokio::task::spawn_blocking(move || {
            let scan = crab_git::walk::scan_pointers(
                &git_dir,
                &refs,
                integrity::POINTER_SCAN_LIMITS,
                &|| cancel.is_cancelled(),
            )
            .map_err(std::io::Error::other)?;
            crab_git::batch::verify_git_dir_blobs(&git_dir, &scan.unchecked_blobs, &|| {
                cancel.is_cancelled()
            })
            .map_err(std::io::Error::other)?;
            Ok::<_, std::io::Error>(scan.lfs_pointers)
        })
        .await
        .map_err(|error| ReadError::Io(std::io::Error::other(error)))?
        .map_err(ReadError::Io)?;
        let mut expected = BTreeMap::new();
        for blob in objects {
            if let Some(previous) = expected.insert(blob.pointer.oid, blob.pointer.size)
                && previous != blob.pointer.size
            {
                return Err(Error::Reconcile);
            }
        }
        let origin =
            crab_lfs::LfsObjectStore::new(self.layout.store().clone(), self.layout.repo_prefix());
        for (oid, size) in expected {
            tokio::select! {
                biased;
                () = self.cancellation.cancelled() => return Err(ReadError::Cancelled.into()),
                result = origin.verify_origin(&oid, size) => result.map_err(ReadError::from)?,
            }
            let key =
                crab_lfs::LfsObjectStore::object_path_for_prefix(self.layout.repo_prefix(), &oid);
            self.record(key, "lfs", size, size).await?;
        }
        Ok(())
    }

    async fn record(
        &mut self,
        key: Path,
        family: &'static str,
        encoded: u64,
        payload: u64,
    ) -> Result<(), Error> {
        check_cancel(self.cancellation)?;
        let meta = self
            .layout
            .store()
            .head(&key)
            .await
            .map_err(ReadError::from)?;
        if meta.size != encoded || payload > encoded {
            return Err(Error::Reconcile);
        }
        let observation = Metadata {
            family: family.to_owned(),
            payload: i64::try_from(payload).map_err(|_| Error::Reconcile)?,
            encoded: i64::try_from(encoded).map_err(|_| Error::Reconcile)?,
            etag: meta.e_tag,
            version: meta.version,
            modified_ms: meta.last_modified.timestamp_millis(),
        };
        if let Some(previous) = self.pending.get(&key) {
            return if previous == &observation {
                Ok(())
            } else {
                Err(Error::Reconcile)
            };
        }
        self.pending.insert(key, observation);
        if self.pending.len() == BATCH {
            self.flush().await?;
        }
        Ok(())
    }

    pub(super) async fn flush(&mut self) -> Result<(), Error> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let objects = std::mem::take(&mut self.pending)
            .into_iter()
            .map(|(path, m)| (path.to_string(), m))
            .collect();
        let batch = (self.id, self.sequence, objects);
        if !self
            .billing
            .inventory(Change::Stage(self.retirement_event, self.previous, batch))
            .await?
        {
            return Err(Error::Reconcile);
        }
        Ok(())
    }
}

fn bare_repository() -> Result<tempfile::TempDir, Error> {
    let workspace = tempfile::tempdir().map_err(ReadError::Io)?;
    crab_git::initialize_bare_git_dir(workspace.path())
        .map_err(|error| ReadError::Io(std::io::Error::other(error)))?;
    Ok(workspace)
}

pub(super) fn check_cancel(cancellation: &CancellationToken) -> Result<(), Error> {
    if cancellation.is_cancelled() {
        return Err(ReadError::Cancelled.into());
    }
    Ok(())
}
