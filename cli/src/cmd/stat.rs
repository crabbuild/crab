//! `crab stat` subcommand — prints staging area statistics.
//! `crab stat perf` — prints persisted performance counters.

use std::path::Path;
use std::sync::Arc;

use crate::core::error::Result;
use crate::core::metrics::{MetricsSummary, load_metrics_summary};
use crate::core::output::{OutputMode, emit_json};
use crate::core::project_config::ProjectConfig;
use crab_staging::push_plan::{PushPlanStats, PushPlanSummaryOptions, empty_push_plan_stats};
use crab_staging::stats::StagingStats;
use crab_staging::{StagingAreaReadOnly, StagingError};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

/// Payload emitted by `crab stat --json`.
#[derive(Serialize, schemars::JsonSchema)]
pub struct StatPayload {
    #[serde(flatten)]
    pub stats: StagingStats,
}

/// Open the staging area at `root` and print a human-readable stats summary.
///
/// # Errors
///
/// Returns [`crate::core::error::CrabError`] on staging open or query failure.
pub async fn run(root: &Path, mode: OutputMode) -> Result<()> {
    let staging = StagingAreaReadOnly::open(root.to_path_buf()).await?;
    let stats = staging.stats()?;

    if mode == OutputMode::Json {
        let payload = StatPayload { stats };
        emit_json("stat", "1.0", payload)?;
        return Ok(());
    }

    println!("Staging area: {}", root.display());
    println!("  Sealed segments:       {}", stats.segments_sealed);
    println!("  Current segment bytes: {}", stats.current_segment_bytes);
    println!("  Total staged bytes:    {}", stats.total_staged_bytes);
    println!("  Live bytes:            {}", stats.live_bytes);
    println!("  Dead bytes:            {}", stats.dead_bytes);
    println!("  Dead ratio:            {:.2}%", stats.dead_ratio * 100.0);
    println!("  Chunk count:           {}", stats.chunk_count);
    println!("  File count:            {}", stats.file_count);

    Ok(())
}

/// Print add-time push-plan inventory for the staging area.
///
/// # Errors
///
/// Returns [`crate::core::error::CrabError`] on filesystem failures.
pub async fn run_push_plan(root: &Path, verify: bool, mode: OutputMode) -> Result<()> {
    let options = PushPlanSummaryOptions {
        verify_prepared_xorbs: verify,
    };
    let stats = push_plan_stats_for_root(root, options).await?;

    if mode == OutputMode::Json {
        emit_json("stat.push-plan", "1.0", StatPushPlanPayload { stats })?;
        return Ok(());
    }

    println!("Push plan store: {}", root.display());
    println!(
        "  Prepared xorb verify: {}",
        if stats.verified_prepared_xorbs {
            "enabled"
        } else {
            "disabled"
        }
    );
    println!("  Valid file plans:       {}", stats.plan_files);
    println!("  Invalid file plans:     {}", stats.invalid_plan_files);
    println!(
        "  Planned file bytes:     {}",
        format_size(stats.planned_file_bytes)
    );
    println!("  Planned chunk refs:     {}", stats.planned_chunks);
    println!("  Existing chunk refs:    {}", stats.existing_chunks);
    println!(
        "  Prepared xorbs:         {} ({})",
        stats.prepared_xorbs,
        format_size(stats.prepared_bytes)
    );
    println!("  Prepared chunk refs:    {}", stats.prepared_chunks);
    println!("  Indexed prepared rows:  {}", stats.indexed_prepared_xorbs);
    println!(
        "  Orphaned indexed rows:  {}",
        stats.orphaned_indexed_prepared_xorbs
    );
    println!(
        "  Invalid indexed rows:   {}",
        stats.invalid_indexed_prepared_xorbs
    );
    println!(
        "  Prepared files on disk: {} ({})",
        stats.referenced_prepared_xorb_files,
        format_size(stats.referenced_prepared_xorb_file_bytes)
    );
    println!(
        "  Missing prepared files: {}",
        stats.missing_prepared_xorb_files
    );
    println!(
        "  Size mismatches:        {}",
        stats.mismatched_prepared_xorb_files
    );
    println!(
        "  Stale prepared files:   {} ({})",
        stats.stale_prepared_xorb_files,
        format_size(stats.stale_prepared_xorb_file_bytes)
    );
    if stats.verified_prepared_xorbs {
        println!(
            "  Verified prepared:      {} ({})",
            stats.verified_prepared_xorb_files,
            format_size(stats.verified_prepared_xorb_file_bytes)
        );
        println!(
            "  Payload hash mismatch:  {}",
            stats.payload_hash_mismatched_prepared_xorb_files
        );
        println!(
            "  Corrupt prepared files: {}",
            stats.corrupt_prepared_xorb_files
        );
        println!(
            "  Metadata mismatches:    {}",
            stats.metadata_mismatched_prepared_xorb_files
        );
    }

    Ok(())
}

async fn push_plan_stats_for_root(
    root: &Path,
    options: PushPlanSummaryOptions,
) -> Result<PushPlanStats> {
    match StagingAreaReadOnly::open(root.to_path_buf()).await {
        Ok(staging) => staging.push_plan_stats(options).await.map_err(Into::into),
        Err(StagingError::NotFound { .. }) => Ok(empty_push_plan_stats(options)),
        Err(error) => Err(error.into()),
    }
}

/// Payload emitted by `crab stat push-plan --json`.
#[derive(Serialize, schemars::JsonSchema)]
pub struct StatPushPlanPayload {
    #[serde(flatten)]
    pub stats: PushPlanStats,
}

/// Read persisted perf counters and print the `MetricsSummary`.
/// If the file doesn't exist, prints zeroed counters.
///
/// Uses the provided `perf_path` from the resolved config, falling back
/// to the default `.crab/perf-state.json`.
///
/// # Errors
///
/// Returns [`crate::core::error::CrabError`] on unexpected I/O failure.
pub fn run_perf(perf_path: &str, mode: OutputMode) -> Result<()> {
    let path = Path::new(perf_path);
    let summary = load_perf_summary(path)?;

    if mode == OutputMode::Json {
        emit_json("stat.perf", "1.0", &summary)?;
        return Ok(());
    }

    println!("{summary}");
    Ok(())
}

/// Load a [`MetricsSummary`] from a JSON file, returning a zeroed summary
/// if the file is missing or malformed.
fn load_perf_summary(path: &Path) -> Result<MetricsSummary> {
    load_metrics_summary(path)
}

/// Payload emitted by `crab stat classes --json`.
#[derive(Serialize, schemars::JsonSchema)]
pub struct StatClassesPayload {
    /// Per-class breakdown.
    pub classes: Vec<ClassEntry>,
    /// Total bytes across all classes.
    pub total_bytes: u64,
    /// Total objects across all classes.
    pub total_objects: u64,
}

/// A single class entry in the stat classes output.
#[derive(Serialize, schemars::JsonSchema)]
pub struct ClassEntry {
    /// Storage class name.
    pub class: String,
    /// Total bytes in this class.
    pub bytes: u64,
    /// Number of objects in this class.
    pub objects: u64,
    /// Share of total bytes as a fraction (0.0-1.0).
    pub share: f64,
}

/// Run `crab stat classes` — per-storage-class bytes and object counts.
///
/// # Errors
///
/// Returns [`crate::core::error::CrabError`] on failure.
pub async fn run_classes(mode: OutputMode, cancel: &CancellationToken) -> Result<()> {
    let config = crate::core::config::Config::resolve_local()?;
    let cwd = std::env::current_dir()?;
    let remote_url = ProjectConfig::remote_url(&cwd)?;
    let remote = crate::git::url::CrabUrl::parse(&remote_url)?;
    let store =
        crate::auth::build_repository_url_store(&config, &remote, "stat.classes", cancel).await?;
    let provider = crate::tier::runtime::resolve_provider(&config)?;
    let inventory = crate::cost::inventory::live::walk_live(
        Arc::clone(store.inner()),
        crate::cost::inventory::live::LiveWalkConfig {
            list_concurrency: config.cost.list_concurrency,
            sample_ratio: None,
            top_k_cold: 0,
            provider,
            repository_prefix: Some(remote.repo_path),
        },
        cancel,
    )
    .await?;
    let payload = classes_payload(&inventory);

    if mode == OutputMode::Json {
        emit_json("stat.classes", "1.0", &payload)?;
        return Ok(());
    }

    println!("crab stat classes\n");
    println!("  Total objects: {}", payload.total_objects);
    println!("  Total bytes:   {}", format_size(payload.total_bytes));
    for class in &payload.classes {
        println!(
            "  {:<16} {:>12} bytes  {:>10} objects  {:>6.2}%",
            class.class,
            class.bytes,
            class.objects,
            class.share * 100.0
        );
    }

    Ok(())
}

fn classes_payload(inventory: &crate::cost::inventory::Inventory) -> StatClassesPayload {
    let total_bytes = inventory.total_bytes;
    let classes = inventory
        .per_class
        .iter()
        .map(|(class, stats)| ClassEntry {
            class: class.clone(),
            bytes: stats.bytes,
            objects: stats.objects,
            share: if total_bytes == 0 {
                0.0
            } else {
                stats.bytes as f64 / total_bytes as f64
            },
        })
        .collect();
    StatClassesPayload {
        classes,
        total_bytes,
        total_objects: inventory.total_objects,
    }
}

fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    if bytes >= GB {
        format!("{:.2} GiB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MiB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KiB", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
#[path = "stat_tests.rs"]
mod tests;
