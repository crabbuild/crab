use cellule::raft::hosting::*;
use cellule::sdk::consensus::{CellDispatchLimits, RaftEffectOptions};

use super::runtime::CELL_BINDINGS;

const GROUPS: usize = CELL_BINDINGS.len();
// Catalog row, decision, name, prefix and snapshot partitions share one group.
const CELLS: u32 = 512;
const MIB: usize = 1024 * 1024;

pub(super) fn transport() -> TransportOptions {
    // Remote bindings carry a command and its receipt over the query lane.
    // Reserve framing space and two copies of each direction per exchange.
    TransportOptions {
        max_query_request_bytes: 6 * MIB,
        max_query_response_bytes: 2 * MIB,
        peer_query_bytes: 64 * MIB,
        node_query_bytes: 128 * MIB,
        ..Default::default()
    }
}

pub(super) fn directory() -> DirectoryLimits {
    DirectoryLimits {
        max_groups: 1,
        ..Default::default()
    }
}

pub(super) fn profile() -> (RaftHostOptions, CellGroupNodeLimits) {
    // Leave room for the native fetch envelope around a bounded Crab command.
    let mut host = RaftHostOptions {
        max_groups: GROUPS,
        max_input_bytes: 5 * MIB,
        blocking_workers: 2,
        warm_readers: 16,
        worker_queue: 32,
        effects: Some(RaftEffectOptions::default()),
        extents: Some(RaftExtentOptions::default()),
        ..Default::default()
    };
    // Native fetch stores its encoded reply in a command receipt. The
    // default 64 KiB cannot carry a recovery page after an owner crash.
    host.execution.max_result_bytes = super::RESULT_BYTES;
    host.images.max_generations = 2 * GROUPS * CELLS as usize;
    let shared = CellGroupNodeLimits {
        payloads: None,
        namespaces: CellGroupHostLimits {
            max_namespaces: GROUPS,
            namespace_bytes: GROUPS * 96 * MIB,
        },
        controller: CellGroupControllerLimits {
            max_groups: GROUPS,
            max_parallel_apply: GROUPS,
            retry_interval_ms: host.poll_ms,
            max_commands: 128,
            max_command_bytes: 64 * MIB,
            max_callbacks: 4,
            checkpoints: Some(CellGroupCheckpointPolicy {
                interval_entries: host.checkpoint_entries,
                max_parallel: 1,
            }),
        },
        sql: CellSqlLimits {
            workers: host.blocking_workers,
            queue_per_worker: host.worker_queue,
            max_pending_cells: 128,
            group_pending_cells: 64,
            node_bytes: 1024 * MIB,
            group_bytes: 512 * MIB,
        },
        provisioning: CellGroupProvisionLimits {
            max_preparations: 2,
            max_preparation_bytes: 512 * MIB,
            max_parallel_preparations: 1,
            max_waiters: 64,
            peer_revision: 1,
        },
        directory: directory(),
        dispatch: CellDispatchLimits {
            max_cached_routes: 1024,
            route_cache_bytes: MIB,
            max_invocations: 64,
            retained_bytes: 64 * MIB,
            max_input_bytes: host.max_input_bytes,
        },
        manifest: ManifestLimits {
            max_cells: CELLS,
            max_depth: 32,
        },
        entries: GroupEntryLimits {
            envelope: host.execution.envelope,
            ..Default::default()
        },
        manifest_pages: 32768,
        manifest_bytes: 64 * MIB as u64,
        retained_roots: 16,
        max_effect_rows: 1024,
        checkpoints: Some(CellGroupCheckpointLimits {
            max_sources: GROUPS + 3,
            max_retained_bytes: 32 * MIB,
            max_cells: CELLS,
            max_transfer_bytes: 256 * MIB as u64,
            max_chunk_bytes: 64 * 1024,
        }),
        archive: Some(CellGroupNodeArchiveOptions {
            io: CellGroupArchiveLimits::default(),
            uploads: CellGroupArchiveUploadLimits::default(),
            tails: CellGroupArchiveTailLimits {
                max_cells: CELLS,
                ..Default::default()
            },
        }),
    };
    (host, shared)
}
