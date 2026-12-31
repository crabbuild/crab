//! Resource-derived admission and local staging capacity.

use crate::Result;
const MAX_ACTIVE_CELLS: usize = 10_000;
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;
const MAX_MAP_BYTES: u64 = crab_server_sql_protocol::MAP_BYTES as u64;
const FILE_DESCRIPTOR_RESERVE_MINIMUM: usize = 128;
// A projection may hold hydration buffers, verified chunks, selected
// Parquet data and decoded values until its reader and decoder finish.
const DATASET_PROJECTION_MEMORY_BYTES: u64 = 512 * MIB;
// Room to receive one large push and prepare its pack.
const MIN_LOCAL_DISK_BYTES: u64 = 2 * GIB;
// A transfer may hold an object plan, pack indexes and decoded objects.
const TRANSFER_MEMORY_BYTES: u64 = 256 * MIB;

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub(crate) struct CellRuntimeBudget {
    pub(crate) max_active_cells: usize,
    actions_slots: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    actions: Option<crate::cells::ActionCapacity>,
    memory_limit_bytes: u64,
    local_disk_bytes: u64,
    pub(super) disk_reserve_bytes: u64,
}

#[derive(Clone, serde::Serialize)]
pub(crate) struct CellCapacityReport {
    pub(super) version: u32,
    pub(super) resources: crate::resources::LocalResources,
    pub(crate) admission: CellRuntimeBudget,
    #[serde(skip)]
    server_memory_bytes: u64,
}

impl CellRuntimeBudget {
    pub(super) fn from_resources(resources: crate::resources::LocalResources) -> Result<Self> {
        if resources.memory_bytes < GIB {
            return Err(crate::Error::Config(
                "Cellar requires at least 1 GiB effective memory",
            ));
        }
        // Keep filesystem and Cellar cache headroom while admitting bounded
        // transfers on small volumes. Per-transfer reservations enforce capacity.
        let disk_reserve_bytes = (resources.free_disk_bytes / 5).max(GIB);
        let local_disk_bytes = resources.free_disk_bytes.saturating_sub(disk_reserve_bytes);
        if local_disk_bytes < MIN_LOCAL_DISK_BYTES {
            return Err(crate::Error::Config(
                "local staging requires capacity for one Git receive",
            ));
        }
        let memory = resources
            .memory_bytes
            .saturating_sub((resources.memory_bytes / 4).max(512 * MIB));
        let descriptors = resources
            .available_file_descriptors
            .saturating_sub(FILE_DESCRIPTOR_RESERVE_MINIMUM)
            / 8;
        let max_active_cells = usize::try_from(memory / (64 * MIB))
            .unwrap_or(usize::MAX)
            .min(descriptors)
            .min(MAX_ACTIVE_CELLS);
        if max_active_cells == 0 {
            return Err(crate::Error::Config(
                "Cellar has no memory or file-descriptor capacity",
            ));
        }
        Ok(Self {
            max_active_cells,
            actions_slots: 0,
            actions: None,
            memory_limit_bytes: resources.memory_bytes,
            local_disk_bytes,
            disk_reserve_bytes,
        })
    }

    pub(super) fn lfs_cache_bytes(self) -> u64 {
        if !cfg!(feature = "provider-cdn") {
            return 0;
        }
        // Preserve admission for one Git receive on small volumes.
        let spare = self.local_disk_bytes - MIN_LOCAL_DISK_BYTES;
        (spare / 16).min(512 * MIB)
    }

    /// Copies of repository data that pushes, fetches and pages with file history read in
    /// small pieces.
    pub(super) fn block_cache_bytes(self) -> u64 {
        let spare = self.local_disk_bytes - MIN_LOCAL_DISK_BYTES;
        // Its index takes less than a hundredth of the memory that way.
        (spare / 8).min(self.memory_limit_bytes.saturating_mul(4))
    }

    pub(super) fn local_disk(self) -> crate::local_disk::DiskBudget {
        let caches = self.lfs_cache_bytes() + self.block_cache_bytes();
        crate::local_disk::DiskBudget::new(self.local_disk_bytes - caches)
    }

    pub(crate) fn pressure(self) -> cellule::sdk::PressureConfig {
        cellule::sdk::PressureConfig::from_limits(Some(self.memory_limit_bytes), None)
    }
}

impl CellCapacityReport {
    // A worker also owns an ordinary transfer permit. Leave at least half
    // the CPU credits for the node's own requests on multi-core hosts.
    #[cfg(feature = "git-assembly-qualification")]
    pub(super) fn pack_workers(&self) -> usize {
        let memory = self.server_memory_bytes / 2 / TRANSFER_MEMORY_BYTES;
        (self.resources.job_credits / 2).max(1).min(memory as usize)
    }

    pub(crate) fn iceberg_slots(&self) -> usize {
        // Reserve half the node for non-query work. Each extra worker needs
        // the full decode allowance plus its own exchange and transport buffers.
        let memory = self.server_memory_bytes / 2 / (512 * MIB + 4 * MAX_MAP_BYTES);
        self.resources
            .job_credits
            .min(memory as usize)
            .clamp(1, crate::cells::repository::iceberg_query::MAX_ACTIVE)
    }

    pub(crate) fn iceberg_task_bytes(&self) -> usize {
        // Keep half for the server and 512 MiB for the operator pool, decode
        // buffers and worker overhead. Budget four copies of the task frame.
        let spare =
            (self.server_memory_bytes / 2 / self.iceberg_slots() as u64).saturating_sub(512 * MIB);
        (spare / 4).min(MAX_MAP_BYTES) as usize
    }

    pub(super) fn hub_write_budget_mib(&self) -> usize {
        (self.server_memory_bytes / 3 / MIB).min(4096) as usize
    }

    /// Git, LFS, archive and release transfers that run at a time.
    pub(super) fn transfer_slots(&self) -> usize {
        let by_memory = self.server_memory_bytes / 2 / TRANSFER_MEMORY_BYTES;
        usize::try_from(by_memory)
            .unwrap_or(usize::MAX)
            .clamp(4, 64)
    }

    /// Memory for pushes that the owner accepted and keeps for its readers.
    pub(super) fn leaf_memory_bytes(&self) -> u64 {
        self.server_memory_bytes / 8
    }

    /// Memory for the last view of repositories that no push log session keeps open.
    pub(super) fn view_memory_bytes(&self) -> u64 {
        self.server_memory_bytes / 32
    }

    /// Memory for replies with a small pack, also between the clients that get them.
    pub(super) fn reply_memory_bytes(&self) -> u64 {
        self.server_memory_bytes / 64
    }

    pub(super) fn dataset_projection_slots(&self) -> usize {
        let by_memory = (self.server_memory_bytes / 2) / DATASET_PROJECTION_MEMORY_BYTES;
        self.resources
            .job_credits
            .min(usize::try_from(by_memory).unwrap_or(usize::MAX))
            .clamp(1, crate::transfer_admission::DATASET_PROJECTION_CAPACITY)
    }

    pub(super) fn read_runtime(&self) -> crab_remote_git::RuntimeOptions {
        let mut options = crab_remote_git::RuntimeOptions {
            max_decode_concurrency: self.resources.job_credits.clamp(1, 16),
            ..crab_remote_git::RuntimeOptions::default()
        };
        let cached = options.max_object_cache_bytes
            + options.max_pack_index_cache_bytes
            + options.max_parsed_cache_bytes
            + options.max_blame_cache_bytes
            + options.max_negative_cache_bytes;
        let available = usize::try_from(self.server_memory_bytes / 8)
            .unwrap_or(usize::MAX)
            .min(cached);
        // The shared reader adds fixed transient headroom to these cache caps.
        // Scale disposable retention from the same measured process authority
        // as Cells instead of letting a small container inherit host-sized caches.
        for capacity in [
            &mut options.max_object_cache_bytes,
            &mut options.max_pack_index_cache_bytes,
            &mut options.max_parsed_cache_bytes,
            &mut options.max_blame_cache_bytes,
            &mut options.max_negative_cache_bytes,
        ] {
            *capacity = capacity.saturating_mul(available) / cached;
        }
        options
    }

    pub(crate) fn measure(cells: &crate::CellsConfig) -> Result<Self> {
        let resources =
            crate::resources::local_resources(&cells.data_dir, cells.local_disk_limit_bytes)?;
        Self::for_cells(resources, cells)
    }

    pub(crate) fn for_cells(
        resources: crate::resources::LocalResources,
        cells: &crate::CellsConfig,
    ) -> Result<Self> {
        if cells.agent_executor.is_none() {
            return Self::from_resources(resources, cells.local_action_slots());
        }
        let capacity = crate::cells::ActionCapacity::agent()
            .ok_or(crate::Error::Config("Invalid AgentSandbox capacity"))?;
        Self::with_capacity(resources, Some(capacity))
    }

    pub(crate) fn from_resources(
        resources: crate::resources::LocalResources,
        actions_slots: u8,
    ) -> Result<Self> {
        let actions = if actions_slots == 0 {
            None
        } else {
            let capacity = crate::cells::ActionCapacity::new(actions_slots)
                .ok_or(crate::Error::Config("Invalid Actions capacity"))?;
            Some(capacity)
        };
        Self::with_capacity(resources, actions)
    }

    fn with_capacity(
        resources: crate::resources::LocalResources,
        actions: Option<crate::cells::ActionCapacity>,
    ) -> Result<Self> {
        let mut server = resources;
        let actions_slots = actions.map_or(0, |capacity| capacity.slots);
        if let Some(capacity) = actions {
            if !capacity.fits_memory(resources.memory_bytes) {
                return Err(crate::Error::Config(
                    "Sandbox reservations must leave 1 GiB below the Cellule memory watermark",
                ));
            }
            server.memory_bytes -= capacity.memory_bytes;
        }
        let mut admission = CellRuntimeBudget::from_resources(server)?;
        admission.actions_slots = actions_slots;
        admission.actions = actions;
        // A catalog read touches rows 0..=ROW_SHARDS. Leave room for the
        // three indexes, Directory, package catalog, Repository and a run and
        // sandbox per slot. A running sandbox keeps its Cell and cannot make room.
        let rows = usize::from(crate::cells::catalog::transaction::ROW_SHARDS) + 1;
        if actions_slots != 0
            && admission.max_active_cells < rows + 6 + 2 * usize::from(actions_slots)
        {
            return Err(crate::Error::Config(
                "Sandbox execution requires more resident Cells for catalog reads and execution. Check memory and open file limits",
            ));
        }
        // Cellar adds reservations to measured usage itself. Applying its
        // thresholds to the smaller server budget would count them twice.
        admission.memory_limit_bytes = resources.memory_bytes;
        Ok(Self {
            version: 2,
            admission,
            server_memory_bytes: server.memory_bytes,
            resources,
        })
    }
}

#[cfg(test)]
pub(crate) fn for_test() -> CellCapacityReport {
    let resources = crate::resources::LocalResources {
        memory_bytes: 2 * GIB,
        disk_limit_bytes: 32 * GIB,
        disk_capacity_bytes: 32 * GIB,
        free_disk_bytes: 32 * GIB,
        available_file_descriptors: 10_000,
        job_credits: 4,
    };
    CellCapacityReport::from_resources(resources, 0).unwrap()
}

#[cfg(test)]
#[path = "capacity_tests.rs"]
mod tests;
