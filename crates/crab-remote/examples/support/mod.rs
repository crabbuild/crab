//! Shared measurements for qualification binaries, including locator-internal I/O.
use std::error::Error;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use crab_remote_git::{
    MetricKind, MetricObservation, RemoteGitMetrics, RemoteGitRepository, RemoteGitRuntime,
    RepositoryIdentity, RepositoryOptions,
};
use crab_storage::{
    StorageObservation, StorageObserver, StorageOperation, StorageOutcome, Store, StoreLayout,
};
use serde_json::json;
use sha1::{Digest, Sha1};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::prelude::*;

pub type Result<T> = std::result::Result<T, Box<dyn Error>>;
const BUILD_PHASES: [&str; 6] = [
    "capture",
    "physical",
    "graph",
    "path_inputs",
    "path_encoding",
    "path_storage",
];

#[derive(Default)]
pub struct Measurements {
    requests: [AtomicU64; 11],
    outcomes: [AtomicU64; 9],
    read_bytes: AtomicU64,
    written_bytes: AtomicU64,
    active: AtomicU64,
    comparison_work: [AtomicU64; 2],
    cache_verification: [AtomicU64; 2],
    blame_producers: AtomicU64,
    decoded_blocks: [AtomicU64; 8],
    decoded_bytes: [AtomicU64; 8],
    index_build_us: [AtomicU64; BUILD_PHASES.len()],
}

#[derive(Clone, Copy)]
struct Snapshot {
    requests: [u64; 11],
    outcomes: [u64; 9],
    read_bytes: u64,
    written_bytes: u64,
    comparison_work: [u64; 2],
    cache_verification: [u64; 2],
    blame_producers: u64,
    decoded_blocks: [u64; 8],
    decoded_bytes: [u64; 8],
    index_build_us: [u64; BUILD_PHASES.len()],
}

impl StorageObserver for Measurements {
    fn started(&self, operation: StorageOperation) {
        self.requests[operation.index()].fetch_add(1, Ordering::Relaxed);
        self.active.fetch_add(1, Ordering::Relaxed);
    }

    fn finished(&self, observation: StorageObservation) {
        self.outcomes[observation.outcome.index()].fetch_add(1, Ordering::Relaxed);
        self.read_bytes
            .fetch_add(observation.bytes_read, Ordering::Relaxed);
        self.written_bytes
            .fetch_add(observation.bytes_written, Ordering::Relaxed);
        self.active.fetch_sub(1, Ordering::Relaxed);
    }
}

struct DecodeLayer(Arc<Measurements>);

#[derive(Default)]
struct DecodeEvent {
    format: Option<usize>,
    cache_hit: Option<bool>,
    bytes: u64,
    build_phase: Option<usize>,
    elapsed_us: u64,
}

impl tracing::field::Visit for DecodeEvent {
    fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "phase" {
            self.build_phase = BUILD_PHASES.iter().position(|phase| *phase == value);
        }
        if field.name() == "index_format" {
            self.format = match value {
                "commit_graph" => Some(0),
                "path_state" => Some(1),
                "git_object_index" => Some(2),
                "capsule_admission" => Some(3),
                "capsule_visibility" => Some(4),
                "checkpoint_visibility" => Some(5),
                "checkpoint_visibility_pages" => Some(6),
                "pointer_catalog_pages" => Some(7),
                _ => None,
            };
        }
    }
    fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
        if field.name() == "cache_hit" {
            self.cache_hit = Some(value);
        }
    }
    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        if field.name() == "decoded_bytes" {
            self.bytes = value;
        }
        if field.name() == "elapsed_us" {
            self.elapsed_us = value;
        }
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for DecodeLayer {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        let target = event.metadata().target();
        if target != "crab_metadata::index_decode"
            && target != "crab_remote_git::blame_comparison"
            && target != "crab_remote::index_build"
        {
            return;
        }
        let mut decoded = DecodeEvent::default();
        event.record(&mut decoded);
        if let Some(phase) = decoded.build_phase {
            self.0.index_build_us[phase].fetch_add(decoded.elapsed_us, Ordering::Relaxed);
            return;
        }
        if target == "crab_remote_git::blame_comparison" {
            if let Some(hit) = decoded.cache_hit {
                self.0.comparison_work[usize::from(hit)].fetch_add(1, Ordering::Relaxed);
            }
            return;
        }
        if let Some(format) = decoded.format {
            self.0.decoded_blocks[format].fetch_add(1, Ordering::Relaxed);
            self.0.decoded_bytes[format].fetch_add(decoded.bytes, Ordering::Relaxed);
        }
    }
}

impl RemoteGitMetrics for Measurements {
    fn record(&self, observation: MetricObservation) {
        match observation.kind {
            MetricKind::CacheVerification => {
                self.cache_verification[0].fetch_add(observation.value, Ordering::Relaxed);
                self.cache_verification[1].fetch_add(
                    observation
                        .duration
                        .map_or(0, |duration| duration.as_micros() as u64),
                    Ordering::Relaxed,
                );
            }
            MetricKind::BlameProducer if observation.duration.is_none() => {
                self.blame_producers.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
    }
}

impl Measurements {
    pub fn install(self: &Arc<Self>) -> Result<()> {
        tracing_subscriber::registry()
            .with(DecodeLayer(self.clone()))
            .try_init()?;
        Ok(())
    }
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            requests: self
                .requests
                .each_ref()
                .map(|counter| counter.load(Ordering::Relaxed)),
            outcomes: self
                .outcomes
                .each_ref()
                .map(|counter| counter.load(Ordering::Relaxed)),
            read_bytes: self.read_bytes.load(Ordering::Relaxed),
            written_bytes: self.written_bytes.load(Ordering::Relaxed),
            comparison_work: self
                .comparison_work
                .each_ref()
                .map(|counter| counter.load(Ordering::Relaxed)),
            cache_verification: self
                .cache_verification
                .each_ref()
                .map(|counter| counter.load(Ordering::Relaxed)),
            blame_producers: self.blame_producers.load(Ordering::Relaxed),
            decoded_blocks: self
                .decoded_blocks
                .each_ref()
                .map(|counter| counter.load(Ordering::Relaxed)),
            decoded_bytes: self
                .decoded_bytes
                .each_ref()
                .map(|counter| counter.load(Ordering::Relaxed)),
            index_build_us: self
                .index_build_us
                .each_ref()
                .map(|counter| counter.load(Ordering::Relaxed)),
        }
    }

    pub async fn measure<T>(
        &self,
        name: &str,
        cache: &str,
        future: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let before = self.snapshot();
        let started = Instant::now();
        let result = future.await;
        let after = self.snapshot();
        let operations = StorageOperation::ALL
            .into_iter()
            .map(|operation| {
                (
                    operation.label().to_owned(),
                    json!(
                        after.requests[operation.index()]
                            .saturating_sub(before.requests[operation.index()])
                    ),
                )
            })
            .collect::<serde_json::Map<_, _>>();
        let outcomes = StorageOutcome::ALL
            .into_iter()
            .map(|outcome| {
                (
                    outcome.label().to_owned(),
                    json!(
                        after.outcomes[outcome.index()]
                            .saturating_sub(before.outcomes[outcome.index()])
                    ),
                )
            })
            .collect::<serde_json::Map<_, _>>();
        let decoded = [
            "commit_graph",
            "path_state",
            "git_object_index",
            "capsule_admission",
            "capsule_visibility",
            "checkpoint_visibility",
            "checkpoint_visibility_pages",
            "pointer_catalog_pages",
        ]
        .into_iter()
        .enumerate()
        .map(|(index, name)| {
            let blocks = after.decoded_blocks[index].saturating_sub(before.decoded_blocks[index]);
            let bytes = after.decoded_bytes[index].saturating_sub(before.decoded_bytes[index]);
            (name.to_owned(), json!({"blocks":blocks, "bytes":bytes}))
        })
        .collect::<serde_json::Map<_, _>>();
        let build_phases = BUILD_PHASES
            .into_iter()
            .enumerate()
            .filter_map(|(index, phase)| {
                let elapsed =
                    after.index_build_us[index].saturating_sub(before.index_build_us[index]);
                (elapsed != 0).then(|| (phase.to_owned(), json!(elapsed)))
            })
            .collect::<serde_json::Map<_, _>>();
        println!(
            "{}",
            json!({
                "kind": "measurement", "schema": 1, "operation": name, "cache": cache,
                "outcome": if result.is_ok() { "ok" } else { "error" },
                "elapsed_us": started.elapsed().as_micros(), "backend_operations": operations,
                "backend_outcomes": outcomes,
                "backend_read_bytes": after.read_bytes.saturating_sub(before.read_bytes),
                "backend_written_bytes": after.written_bytes.saturating_sub(before.written_bytes),
                "active_backend_operations": self.active.load(Ordering::Relaxed),
                "cache_verification": {
                    "bytes": after.cache_verification[0].saturating_sub(before.cache_verification[0]),
                    "elapsed_us": after.cache_verification[1].saturating_sub(before.cache_verification[1]),
                },
                "blame_producers_started": after.blame_producers.saturating_sub(before.blame_producers),
                "decoded_index_blocks": decoded,
                "index_build_phase_us": build_phases,
                "blame_comparisons": {
                    "misses": after.comparison_work[0].saturating_sub(before.comparison_work[0]),
                    "hits": after.comparison_work[1].saturating_sub(before.comparison_work[1]),
                },
            })
        );
        result
    }
}

// Qualification uses the same capsule opening path as the repository service.
// A legacy manifest open would measure different visibility and index behavior.
pub async fn open_repository(
    layout: StoreLayout<Store>,
    identity: RepositoryIdentity,
    runtime: Arc<RemoteGitRuntime>,
    options: RepositoryOptions,
    cancel: &CancellationToken,
) -> Result<RemoteGitRepository> {
    let view = capture_repository_view(&layout).await?;
    Ok(view
        .git_repository_from_store(
            layout,
            identity,
            runtime,
            options,
            2 * 1024 * 1024 * 1024,
            cancel,
            None,
        )
        .await?)
}

pub async fn capture_repository_view(
    layout: &StoreLayout<Store>,
) -> Result<crab_read::capsule_protocol::CapsuleRepositoryView> {
    let root = crab_metadata::capsule_protocol::load_root(layout).await?;
    let indexes = crab_metadata::capsule_protocol::load_browse_indexes(layout).await?;
    let view = crab_read::capsule_protocol::open_git_view_from_root(
        layout,
        root,
        crab_read::capsule_protocol::CapsuleReadLimits {
            max_capsule_bytes: 2 * 1024 * 1024 * 1024,
            max_frontier_bytes: 2 * 1024 * 1024 * 1024,
        },
    )
    .await?
    .with_browse_indexes(indexes);
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use object_store::ObjectStoreExt;
    use object_store::memory::InMemory;
    use object_store::path::Path;

    #[test]
    fn checksum_bytes_and_producer_starts_do_not_count_completion_twice() {
        let counters = Measurements::default();
        for (kind, value, duration) in [
            (
                MetricKind::CacheVerification,
                53,
                Some(std::time::Duration::from_micros(59)),
            ),
            (MetricKind::BlameProducer, 1, None),
            (
                MetricKind::BlameProducer,
                1,
                Some(std::time::Duration::from_micros(61)),
            ),
        ] {
            counters.record(MetricObservation {
                kind,
                value,
                duration,
                outcome: None,
                cache: None,
            });
        }
        let snapshot = counters.snapshot();
        assert_eq!(
            (snapshot.cache_verification, snapshot.blame_producers),
            ([53, 59], 1)
        );
    }

    #[test]
    fn decoder_counts_ignore_unrelated_events() {
        let counters = Arc::new(Measurements::default());
        let subscriber = tracing_subscriber::registry().with(DecodeLayer(counters.clone()));
        tracing::subscriber::with_default(subscriber, || {
            tracing::debug!(target:"crab_metadata::index_decode", index_format="commit_graph", decoded_bytes=41_u64);
            tracing::debug!(target:"crab_metadata::index_decode", index_format="path_state", decoded_bytes=123_u64);
            tracing::debug!(target:"crab_metadata::index_decode", index_format="git_object_index", decoded_bytes=67_u64);
            tracing::debug!(target:"crab_metadata::index_decode", index_format="capsule_admission", decoded_bytes=29_u64);
            tracing::debug!(target:"crab_metadata::index_decode", index_format="capsule_visibility", decoded_bytes=31_u64);
            tracing::debug!(target:"crab_metadata::index_decode", index_format="checkpoint_visibility", decoded_bytes=37_u64);
            tracing::debug!(target:"crab_metadata::index_decode", index_format="checkpoint_visibility_pages", decoded_bytes=43_u64);
            tracing::debug!(target:"crab_remote_git::blame_comparison", cache_hit=false);
            tracing::debug!(target:"crab_remote_git::blame_comparison", cache_hit=true);
            tracing::debug!(target:"crab_metadata::index_decode", index_format="pointer_catalog_pages", decoded_bytes=47_u64);
            tracing::debug!(target:"unrelated", index_format="path_state", decoded_bytes=999_u64);
        });
        let snapshot = counters.snapshot();
        assert_eq!(snapshot.comparison_work, [1, 1]);
        assert_eq!(
            (snapshot.decoded_blocks, snapshot.decoded_bytes),
            ([1, 1, 1, 1, 1, 1, 1, 1], [41, 123, 67, 29, 31, 37, 43, 47])
        );
    }

    #[tokio::test]
    async fn observation_includes_reads_through_inner_store_and_missing_objects() {
        let counters = Arc::new(Measurements::default());
        let store = Store::new(Arc::new(InMemory::new())).with_storage_observer(counters.clone());
        store
            .put(&Path::from("body"), Bytes::from_static(b"payload"))
            .await
            .unwrap();
        let before = counters.snapshot();
        // SlateDB uses inner(), bypassing canonical Store read callbacks.
        let body = store
            .inner()
            .get(&Path::from("body"))
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert_eq!(body.len(), 7);
        assert!(store.inner().get(&Path::from("missing")).await.is_err());
        let after = counters.snapshot();
        assert_eq!(
            after.requests[StorageOperation::Get.index()]
                - before.requests[StorageOperation::Get.index()],
            2
        );
        assert_eq!(after.read_bytes - before.read_bytes, 7);
        assert_eq!(after.outcomes[StorageOutcome::NotFound.index()], 1);
        assert_eq!(counters.active.load(Ordering::Relaxed), 0);
    }
}

pub fn object_oid(kind: &str, data: &[u8]) -> String {
    let mut hash = Sha1::new();
    hash.update(format!("{kind} {}\0", data.len()));
    hash.update(data);
    format!("{:x}", hash.finalize())
}
