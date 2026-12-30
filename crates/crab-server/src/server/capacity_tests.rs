use super::*;

fn local_resources(
    memory_bytes: u64,
    free_disk_bytes: u64,
    available_file_descriptors: usize,
) -> crate::resources::LocalResources {
    crate::resources::LocalResources {
        memory_bytes,
        disk_limit_bytes: free_disk_bytes,
        disk_capacity_bytes: free_disk_bytes,
        free_disk_bytes,
        available_file_descriptors,
        job_credits: 16,
    }
}

#[tokio::test]
async fn minimum_profile_bounds_read_retention_and_cpu_from_process_resources() {
    let mut resources = local_resources(GIB, 32 * GIB, 1024);
    resources.job_credits = 1;
    let report = CellCapacityReport::from_resources(resources, 0).unwrap();
    let options = report.read_runtime();
    let runtime = crab_remote_git::RemoteGitRuntime::new(
        options,
        std::sync::Arc::new(crab_remote_git::NoopMetrics),
    )
    .unwrap();
    let snapshot = runtime.snapshot().await;
    assert_eq!(options.max_decode_concurrency, 1);
    assert!(snapshot.resident_capacity_bytes <= 256 * MIB as usize);
    runtime.shutdown().await;
}

#[test]
fn transfer_slots_follow_local_memory() {
    for (memory, expected) in [(1, 4), (4, 8), (16, 32), (256, 64)] {
        let resources = local_resources(memory * GIB, 32 * GIB, 1024);
        let report = CellCapacityReport::from_resources(resources, 0).unwrap();
        assert_eq!(report.transfer_slots(), expected);
    }
}

#[test]
fn dataset_projection_slots_follow_local_memory_and_cpu() {
    for (memory, jobs, expected) in [(1, 16, 1), (4, 16, 4), (4, 2, 2), (32, 16, 8)] {
        let mut resources = local_resources(memory * GIB, 32 * GIB, 1024);
        resources.job_credits = jobs;
        let report = CellCapacityReport::from_resources(resources, 0).unwrap();
        assert_eq!(report.dataset_projection_slots(), expected);
    }
}

#[test]
fn actions_reservation_leaves_room_for_cells_before_shedding() {
    // At 80% the server has exactly its minimum 1 GiB budget.
    let minimum = 13 * GIB / 4 * 5;
    let measure =
        |memory| CellCapacityReport::from_resources(local_resources(memory, 32 * GIB, 1024), 1);
    for bytes in [4 * GIB, 5 * GIB, 6 * GIB, minimum - 1] {
        assert!(measure(bytes).is_err());
    }
    assert_eq!(measure(minimum).unwrap().admission.max_active_cells, 51);
}

#[test]
fn actions_requires_descriptor_capacity_for_catalog_and_execution_together() {
    let measure = |slots| {
        let available = FILE_DESCRIPTOR_RESERVE_MINIMUM + 8 * slots;
        CellCapacityReport::from_resources(local_resources(20 * GIB, 32 * GIB, available), 1)
    };
    assert!(measure(24_usize).is_err());
    assert_eq!(measure(25_usize).unwrap().admission.max_active_cells, 25);
}

#[test]
fn two_slots_reserve_both_sandboxes_and_both_run_owners() {
    let minimum = 25 * GIB * 5 / 4;
    let measure = |memory, cells: usize| {
        let available = FILE_DESCRIPTOR_RESERVE_MINIMUM + 8 * cells;
        CellCapacityReport::from_resources(local_resources(memory, 32 * GIB, available), 2)
    };
    assert!(measure(minimum - 1, 27).is_err());
    assert!(measure(minimum, 26).is_err());
    let report = measure(minimum, 27).unwrap();
    assert_eq!(report.admission.actions_slots, 2);
    let reserved = report.admission.actions.unwrap();
    assert_eq!(reserved.cpus, 8);
    assert_eq!(reserved.memory_bytes, 24 * GIB);
    assert_eq!(reserved.overlay_bytes_per_slot, 64 * GIB);
    assert_eq!(report.server_memory_bytes, minimum - 24 * GIB);
    assert_eq!(report.admission.max_active_cells, 27);
}

#[test]
fn actions_reservation_reduces_admission_without_lowering_cellar_watermarks() {
    let host = local_resources(20 * GIB, 32 * GIB, 1024);
    let runner = CellCapacityReport::from_resources(host, 1).unwrap();
    let full = CellCapacityReport::from_resources(host, 0).unwrap();
    let server =
        CellCapacityReport::from_resources(local_resources(8 * GIB, 32 * GIB, 1024), 0).unwrap();
    assert_eq!(runner.admission.pressure(), full.admission.pressure());
    assert_eq!(
        runner.admission.max_active_cells,
        server.admission.max_active_cells
    );
    assert_eq!(runner.iceberg_slots(), server.iceberg_slots());
    assert_eq!(
        runner.dataset_projection_slots(),
        server.dataset_projection_slots()
    );
    assert_eq!(
        runner.read_runtime().max_object_cache_bytes,
        server.read_runtime().max_object_cache_bytes
    );
}

#[test]
fn cell_runtime_budget_keeps_the_node_safety_ceiling() {
    let budget =
        CellRuntimeBudget::from_resources(local_resources(1024 * GIB, 1000 * GIB, 1_000_000))
            .unwrap();
    assert_eq!(budget.max_active_cells, MAX_ACTIVE_CELLS);
}

#[test]
fn cell_runtime_budget_reserves_memory_before_admitting_cells() {
    let budget =
        CellRuntimeBudget::from_resources(local_resources(64 * GIB, 1000 * GIB, 1_000_000))
            .unwrap();
    assert_eq!(budget.max_active_cells, 768);
}

#[test]
fn cell_runtime_budget_enables_pressure_below_the_effective_memory_limit() {
    let budget =
        CellRuntimeBudget::from_resources(local_resources(10 * GIB, 100 * GIB, 10_000)).unwrap();
    assert_eq!(
        budget.pressure(),
        cellule::sdk::PressureConfig {
            high_bytes: Some(8 * GIB),
            rss_hard_bytes: Some(10 * GIB / 100 * 95),
        }
    );
}

#[test]
fn cell_runtime_budget_admits_small_volumes_with_headroom() {
    for free_disk in [3 * GIB, 20_000_000_000] {
        let budget =
            CellRuntimeBudget::from_resources(local_resources(3 * GIB, free_disk, 10_000)).unwrap();
        assert!(budget.local_disk().capacity() >= MIN_LOCAL_DISK_BYTES);
        assert!(budget.disk_reserve_bytes >= GIB);
        let caches = budget.lfs_cache_bytes() + budget.block_cache_bytes();
        assert_eq!(
            budget.local_disk().capacity() + caches + budget.disk_reserve_bytes,
            free_disk
        );
    }
}

#[test]
fn cell_runtime_budget_rejects_insufficient_memory() {
    assert!(CellRuntimeBudget::from_resources(local_resources(GIB - 1, 30 * GIB, 10_000)).is_err());
}

#[test]
fn cell_runtime_budget_rejects_insufficient_disk() {
    assert!(
        CellRuntimeBudget::from_resources(local_resources(2 * GIB, 3 * GIB - 1, 10_000)).is_err()
    );
}

#[test]
fn cell_runtime_budget_rejects_insufficient_file_descriptors() {
    assert!(
        CellRuntimeBudget::from_resources(crate::resources::LocalResources {
            memory_bytes: 2 * GIB,
            disk_limit_bytes: 30 * GIB,
            disk_capacity_bytes: 30 * GIB,
            free_disk_bytes: 30 * GIB,
            available_file_descriptors: FILE_DESCRIPTOR_RESERVE_MINIMUM,
            job_credits: 16,
        })
        .is_err()
    );
}

#[test]
fn iceberg_peer_admission_preserves_server_headroom() {
    for (memory, expected) in [
        (GIB, 0),
        (GIB + 16 * MIB, 2 * MIB),
        (GIB + 128 * MIB, 16 * MIB),
        (2 * GIB, 32 * MIB),
    ] {
        let report =
            CellCapacityReport::from_resources(local_resources(memory, 32 * GIB, 1024), 0).unwrap();
        assert_eq!(report.iceberg_task_bytes(), expected as usize);
    }
}

#[test]
fn concurrent_queries_are_bounded_by_memory_and_job_credits() {
    for (gib, credits, expected) in [(2, 4, 1), (4, 4, 3), (8, 2, 2), (32, 16, 4)] {
        let mut resources = local_resources(gib * GIB, 32 * GIB, 1024);
        resources.job_credits = credits;
        let report = CellCapacityReport::from_resources(resources, 0).unwrap();
        assert_eq!(report.iceberg_slots(), expected);
    }
}
