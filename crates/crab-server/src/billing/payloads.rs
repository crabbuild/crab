use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
    time::Duration,
};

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
use sqlx_core::{query::query, query_as::query_as, query_scalar::query_scalar};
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
        let accounts: HashSet<Uuid> =
            query_scalar("SELECT organization FROM crab_billing_accounts")
                .fetch_all(&self.pool)
                .await?
                .into_iter()
                .collect();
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
        let enrolled: bool = query_scalar(
            "SELECT EXISTS (SELECT 1 FROM crab_billing_accounts WHERE organization = $1)
              AND NOT EXISTS (SELECT 1 FROM crab_billing_repository_lifecycle
                               WHERE organization = $1 AND repository = $2 AND ownership_epoch = $3 AND action IN ('deleted','transferred_out'))",
        )
        .bind(organization)
        .bind(repository.id)
        .bind(i64::from(repository.ownership_epoch))
        .fetch_one(&self.pool)
        .await?;
        if !enrolled {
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
        if !query_scalar::<_, bool>(
            "SELECT COALESCE((SELECT MAX(sequence) FROM crab_billing_git_publications
                             WHERE repository = $1), 0) = $2
                AND ($2 = 0 OR EXISTS (SELECT 1 FROM crab_billing_git_activations
                                       WHERE repository = $1 AND sequence = $2))",
        )
        .bind(repository.id)
        .bind(sequence)
        .fetch_one(&self.pool)
        .await?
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
        let mut tx = self.pool.begin().await?;
        super::lifecycle::lock_lifecycle(organization, &mut tx).await?;
        let proposed = Uuid::now_v7();
        let baseline: Option<(Uuid, i32, bool)> = query_as(
            "INSERT INTO crab_billing_payload_baselines AS saved
                (id, repository, organization, ownership_epoch, placement_generation, provider_namespace,
                 prefix, root_digest, view_digest, source_sequence, root_record, frontier_digest)
             SELECT $1::uuid, $2::uuid, $3::uuid, $4::bigint, $5::bigint,
                    $6::text, $7::text, $8::text, $9::text, $10::bigint, $11::bytea, $12::text
             WHERE NOT EXISTS (
                 SELECT 1 FROM crab_billing_repository_lifecycle
                 WHERE organization = $3 AND repository = $2 AND ownership_epoch = $4
                   AND action IN ('deleted','transferred_out','transferred_in')
             )
             ON CONFLICT (repository) WHERE retirement_event IS NULL AND source_sequence IS NOT NULL
             DO UPDATE SET repository = EXCLUDED.repository
             WHERE (saved.organization, saved.ownership_epoch, saved.placement_generation,
                    saved.provider_namespace, saved.prefix)
                 = (EXCLUDED.organization, EXCLUDED.ownership_epoch, EXCLUDED.placement_generation,
                    EXCLUDED.provider_namespace, EXCLUDED.prefix)
               AND NOT EXISTS (SELECT 1 FROM crab_billing_restoration_captures c WHERE c.payload_baseline=saved.id)
               AND NOT EXISTS (SELECT 1 FROM crab_billing_repository_imports i WHERE i.payload_baseline=saved.id)
             RETURNING id, next_source,
                root_digest = $8 AND view_digest = $9 AND source_sequence = $10
                    AND frontier_digest = $12 AND completed_at IS NULL",
        ).bind(proposed).bind(repository.id).bind(organization).bind(epoch).bind(generation)
            .bind(provider).bind(prefix).bind(root_digest).bind(&view_digest)
            .bind(sequence).bind(view.root().bytes().as_ref()).bind(&frontier)
            .fetch_optional(&mut *tx).await?;
        let Some((id, cursor, same_capture)) = baseline else {
            return Err(Error::Reconcile);
        };
        if !same_capture {
            // A fresh view can replace only an unfinished candidate with the
            // same owner and placement. Completed evidence stays immutable.
            query(
                "DELETE FROM crab_billing_payload_baselines
                 WHERE id = $1 AND completed_at IS NULL AND retirement_event IS NULL
                   AND NOT EXISTS (SELECT 1 FROM crab_billing_restoration_captures c WHERE c.payload_baseline=$1)
                   AND NOT EXISTS (SELECT 1 FROM crab_billing_repository_imports i WHERE i.payload_baseline=$1)",
            )
            .bind(id)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return Ok(());
        }
        if id == proposed {
            save_frontier(id, &capture, &mut tx).await?;
        }
        tx.commit().await?;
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
        query(
            "UPDATE crab_billing_payload_baselines SET completed_at = statement_timestamp()
               WHERE id = $1 AND next_source = $2 AND completed_at IS NULL AND retirement_event IS NULL",
        )
        .bind(id)
        .bind(end)
        .execute(&self.pool)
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
    baseline: Uuid,
    capture: &CapsuleRepositoryCapture,
    tx: &mut sqlx_postgres::PgConnection,
) -> Result<(), Error> {
    let mut heads = capture.committed_ref_heads();
    while heads.len() != 0 {
        let (names, records) = heads
            .by_ref()
            .take(BATCH)
            .map(|head| {
                let head = head?;
                let record = head.encode().map_err(Error::PublicationRecord)?;
                Ok((head.ref_name().to_owned(), record.to_vec()))
            })
            .collect::<Result<(Vec<_>, Vec<_>), Error>>()?;
        query(
            "INSERT INTO crab_billing_payload_baseline_heads (baseline, ref_name, head_record)
             SELECT $1::uuid, item.ref_name, item.head_record
             FROM UNNEST($2::text[], $3::bytea[]) AS item(ref_name, head_record)",
        )
        .bind(baseline)
        .bind(&names)
        .bind(&records)
        .execute(&mut *tx)
        .await?;
    }
    Ok(())
}

#[derive(PartialEq, Eq)]
struct Observation {
    family: &'static str,
    payload: i64,
    encoded: i64,
    etag: Option<String>,
    version: Option<String>,
    modified_ms: i64,
}

pub(super) struct PayloadWriter<'a> {
    billing: &'a Billing,
    layout: &'a StoreLayout<Store>,
    cancellation: &'a CancellationToken,
    id: Uuid,
    sequence: i64,
    previous: Option<i64>,
    retirement_event: Option<Uuid>,
    pending: BTreeMap<Path, Observation>,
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
            let advanced = query(
                "UPDATE crab_billing_payload_baselines SET next_source = next_source + 1
                 WHERE id = $1 AND next_source = $2 AND completed_at IS NULL
                   AND retirement_event IS NOT DISTINCT FROM $3",
            )
            .bind(self.id)
            .bind(i32::try_from(cursor).map_err(|_| Error::Reconcile)?)
            .bind(self.retirement_event)
            .execute(&self.billing.pool)
            .await?;
            if advanced.rows_affected() != 1 {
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
        let observation = Observation {
            family,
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
        let keys: Vec<&str> = self.pending.keys().map(Path::as_ref).collect();
        let families: Vec<&str> = self.pending.values().map(|value| value.family).collect();
        let payloads: Vec<i64> = self.pending.values().map(|value| value.payload).collect();
        let encoded: Vec<i64> = self.pending.values().map(|value| value.encoded).collect();
        let etags: Vec<Option<&str>> = self
            .pending
            .values()
            .map(|value| value.etag.as_deref())
            .collect();
        let versions: Vec<Option<&str>> = self
            .pending
            .values()
            .map(|value| value.version.as_deref())
            .collect();
        let modified: Vec<i64> = self
            .pending
            .values()
            .map(|value| value.modified_ms)
            .collect();
        let mut tx = self.billing.pool.begin().await?;
        let open: Option<Uuid> = query_scalar(
            "SELECT id FROM crab_billing_payload_baselines WHERE id = $1 AND retirement_event IS NOT DISTINCT FROM $4
               AND (($2::bigint IS NULL AND completed_at IS NULL AND source_sequence = $3)
                    OR (completed_at IS NOT NULL AND projected_step = $2 AND EXISTS (
                        SELECT 1 FROM crab_billing_payload_steps
                        WHERE baseline = $1 AND step = $3 AND NOT applied))) FOR UPDATE",
        )
        .bind(self.id)
        .bind(self.previous)
        .bind(self.sequence)
        .bind(self.retirement_event)
        .fetch_optional(&mut *tx)
        .await?;
        if open.is_none() {
            return Err(Error::Reconcile);
        }
        let written = query(
            "INSERT INTO crab_billing_payload_objects AS saved
                (baseline, capture_sequence, object_key, family, payload_bytes, encoded_bytes,
                 provider_etag, provider_version, provider_last_modified_ms)
             SELECT $1, $9::bigint, observed.* FROM UNNEST($2::text[], $3::text[], $4::bigint[], $5::bigint[],
                         $6::text[], $7::text[], $8::bigint[]) AS observed
             ON CONFLICT (baseline, capture_sequence, object_key) DO UPDATE SET object_key = EXCLUDED.object_key
             WHERE (saved.family, saved.payload_bytes, saved.encoded_bytes, saved.provider_etag,
                    saved.provider_version, saved.provider_last_modified_ms)
                 IS NOT DISTINCT FROM
                   (EXCLUDED.family, EXCLUDED.payload_bytes, EXCLUDED.encoded_bytes, EXCLUDED.provider_etag,
                    EXCLUDED.provider_version, EXCLUDED.provider_last_modified_ms)",
        ).bind(self.id).bind(&keys).bind(&families).bind(&payloads).bind(&encoded)
            .bind(&etags).bind(&versions).bind(&modified).bind(self.sequence).execute(&mut *tx).await?;
        if written.rows_affected() != self.pending.len() as u64 {
            return Err(Error::Reconcile);
        }
        tx.commit().await?;
        self.pending.clear();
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
