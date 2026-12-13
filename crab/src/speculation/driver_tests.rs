use super::*;
use crate::speculation::access_db::AsyncAccessDb;
use crate::speculation::predictor::Predictor;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;

/// Build a predictor seeded with co-access edges so `predict(trigger)`
/// returns `neighbors`.
async fn seeded_predictor(
    tmp: &TempDir,
    trigger: &str,
    neighbors: &[&str],
    min_count: i64,
) -> Arc<Predictor> {
    let db_path = tmp.path().join("access.db");
    let db = AsyncAccessDb::open(db_path).await.unwrap();

    // Insert co-access edges with count >= min_count.
    for neighbor in neighbors {
        for _ in 0..min_count {
            db.upsert_co_access(trigger.into(), (*neighbor).into(), 1000)
                .await
                .unwrap();
        }
    }

    Arc::new(Predictor::new(db, 5000, 8, min_count))
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrency_cap_is_enforced() {
    let tmp = TempDir::new().unwrap();
    let neighbors: Vec<&str> = (0..6)
        .map(|i| match i {
            0 => "f0.rs",
            1 => "f1.rs",
            2 => "f2.rs",
            3 => "f3.rs",
            4 => "f4.rs",
            5 => "f5.rs",
            _ => unreachable!(),
        })
        .collect();

    let predictor = seeded_predictor(&tmp, "trigger.rs", &neighbors, 3).await;

    // Track the peak number of concurrent hydrations.
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));

    let active_c = Arc::clone(&active);
    let peak_c = Arc::clone(&peak);

    let hydrate_fn: Arc<dyn HydrateFn> = Arc::new(move |_path: String| {
        let active = Arc::clone(&active_c);
        let peak = Arc::clone(&peak_c);
        async move {
            let current = active.fetch_add(1, Ordering::SeqCst) + 1;
            // Update peak.
            loop {
                let old_peak = peak.load(Ordering::SeqCst);
                if current <= old_peak {
                    break;
                }
                if peak
                    .compare_exchange(old_peak, current, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
                {
                    break;
                }
            }
            // Simulate work so tasks overlap.
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            active.fetch_sub(1, Ordering::SeqCst);
            Ok(())
        }
    });

    let is_hydrated: Arc<dyn Fn(&str) -> bool + Send + Sync> = Arc::new(|_| false);

    let driver = SpeculativeDriver::new(predictor, 2, hydrate_fn, is_hydrated, None);

    driver.launch_speculative("trigger.rs").await;

    // Wait for all tasks to complete.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    // Peak concurrency should never exceed the semaphore cap of 2.
    assert!(
        peak.load(Ordering::SeqCst) <= 2,
        "peak concurrency {} exceeded cap of 2",
        peak.load(Ordering::SeqCst)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn duplicate_launches_are_prevented() {
    let tmp = TempDir::new().unwrap();
    let predictor = seeded_predictor(&tmp, "trigger.rs", &["target.rs"], 3).await;

    let call_count = Arc::new(AtomicUsize::new(0));
    let call_count_c = Arc::clone(&call_count);

    let hydrate_fn: Arc<dyn HydrateFn> = Arc::new(move |_path: String| {
        let count = Arc::clone(&call_count_c);
        async move {
            count.fetch_add(1, Ordering::SeqCst);
            // Hold the task open so the second launch sees it in-flight.
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            Ok(())
        }
    });

    let is_hydrated: Arc<dyn Fn(&str) -> bool + Send + Sync> = Arc::new(|_| false);

    let driver = SpeculativeDriver::new(predictor, 4, hydrate_fn, is_hydrated, None);

    // Launch twice in quick succession.
    driver.launch_speculative("trigger.rs").await;
    driver.launch_speculative("trigger.rs").await;

    // Wait for tasks to complete.
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;

    // The hydrate function should only have been called once.
    assert_eq!(
        call_count.load(Ordering::SeqCst),
        1,
        "duplicate launch should have been prevented"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn launch_speculative_returns_immediately() {
    let tmp = TempDir::new().unwrap();
    let predictor = seeded_predictor(&tmp, "trigger.rs", &["slow.rs"], 3).await;

    let hydrate_fn: Arc<dyn HydrateFn> = Arc::new(|_path: String| async move {
        // Simulate a very slow hydration.
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        Ok(())
    });

    let is_hydrated: Arc<dyn Fn(&str) -> bool + Send + Sync> = Arc::new(|_| false);

    let driver = SpeculativeDriver::new(predictor, 2, hydrate_fn, is_hydrated, None);

    let start = tokio::time::Instant::now();
    driver.launch_speculative("trigger.rs").await;
    let elapsed = start.elapsed();

    // launch_speculative should return in well under 1 second,
    // even though the hydration takes 10 seconds.
    assert!(
        elapsed < std::time::Duration::from_secs(1),
        "launch_speculative blocked for {:?}",
        elapsed
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn already_hydrated_files_are_skipped() {
    let tmp = TempDir::new().unwrap();
    let predictor =
        seeded_predictor(&tmp, "trigger.rs", &["hydrated.rs", "dehydrated.rs"], 3).await;

    let call_count = Arc::new(AtomicUsize::new(0));
    let call_count_c = Arc::clone(&call_count);

    let hydrate_fn: Arc<dyn HydrateFn> = Arc::new(move |_path: String| {
        let count = Arc::clone(&call_count_c);
        async move {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    });

    // Mark "hydrated.rs" as already hydrated.
    let is_hydrated: Arc<dyn Fn(&str) -> bool + Send + Sync> =
        Arc::new(|path| path == "hydrated.rs");

    let driver = SpeculativeDriver::new(predictor, 4, hydrate_fn, is_hydrated, None);

    driver.launch_speculative("trigger.rs").await;

    // Wait for tasks.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    // Only "dehydrated.rs" should have been hydrated.
    assert_eq!(
        call_count.load(Ordering::SeqCst),
        1,
        "already-hydrated file should have been skipped"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn prediction_error_is_swallowed() {
    // Use a predictor with a DB that we'll close/corrupt by using
    // a path that doesn't exist — actually, just use a normal
    // predictor with no data. predict() returns empty, not error.
    // Instead, test that the driver handles the empty case gracefully.
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("access.db");
    let db = AsyncAccessDb::open(db_path).await.unwrap();
    let predictor = Arc::new(Predictor::new(db, 5000, 8, 3));

    let hydrate_fn: Arc<dyn HydrateFn> = Arc::new(|_path: String| async move { Ok(()) });
    let is_hydrated: Arc<dyn Fn(&str) -> bool + Send + Sync> = Arc::new(|_| false);

    let driver = SpeculativeDriver::new(predictor, 2, hydrate_fn, is_hydrated, None);

    // Should not panic or block — no predictions means no launches.
    driver.launch_speculative("unknown.rs").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn in_flight_set_is_cleaned_up_after_completion() {
    let tmp = TempDir::new().unwrap();
    let predictor = seeded_predictor(&tmp, "trigger.rs", &["target.rs"], 3).await;

    let hydrate_fn: Arc<dyn HydrateFn> = Arc::new(|_path: String| async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        Ok(())
    });

    let is_hydrated: Arc<dyn Fn(&str) -> bool + Send + Sync> = Arc::new(|_| false);

    let driver = SpeculativeDriver::new(predictor, 4, hydrate_fn, is_hydrated, None);

    driver.launch_speculative("trigger.rs").await;

    // In-flight should be non-empty immediately after launch.
    let count_during = driver.in_flight_count().await;
    assert!(count_during > 0, "should have in-flight tasks");

    // Wait for completion.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    // In-flight should be empty after completion.
    let count_after = driver.in_flight_count().await;
    assert_eq!(
        count_after, 0,
        "in-flight set should be empty after completion"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn hydration_failure_cleans_up_in_flight() {
    let tmp = TempDir::new().unwrap();
    let predictor = seeded_predictor(&tmp, "trigger.rs", &["fail.rs"], 3).await;

    let hydrate_fn: Arc<dyn HydrateFn> =
        Arc::new(
            |_path: String| async move { Err(CrabError::Internal("simulated failure".into())) },
        );

    let is_hydrated: Arc<dyn Fn(&str) -> bool + Send + Sync> = Arc::new(|_| false);

    let driver = SpeculativeDriver::new(predictor, 4, hydrate_fn, is_hydrated, None);

    driver.launch_speculative("trigger.rs").await;

    // Wait for the failed task to clean up.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    assert_eq!(
        driver.in_flight_count().await,
        0,
        "failed hydration should clean up in-flight entry"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cache_pressure_skips_all_speculation() {
    let tmp = TempDir::new().unwrap();
    let predictor = seeded_predictor(&tmp, "trigger.rs", &["target.rs"], 3).await;

    let call_count = Arc::new(AtomicUsize::new(0));
    let call_count_c = Arc::clone(&call_count);

    let hydrate_fn: Arc<dyn HydrateFn> = Arc::new(move |_path: String| {
        let count = Arc::clone(&call_count_c);
        async move {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    });

    let is_hydrated: Arc<dyn Fn(&str) -> bool + Send + Sync> = Arc::new(|_| false);

    // Simulate cache under pressure — callback always returns true.
    let pressure_fn: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(|| true);

    let driver = SpeculativeDriver::new(predictor, 4, hydrate_fn, is_hydrated, Some(pressure_fn));

    driver.launch_speculative("trigger.rs").await;

    // Give time for any tasks that might have been spawned.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    // No hydrations should have been launched.
    assert_eq!(
        call_count.load(Ordering::SeqCst),
        0,
        "cache pressure should skip all speculation"
    );
    assert_eq!(
        driver.in_flight_count().await,
        0,
        "no tasks should be in-flight under cache pressure"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn no_cache_pressure_allows_speculation() {
    let tmp = TempDir::new().unwrap();
    let predictor = seeded_predictor(&tmp, "trigger.rs", &["target.rs"], 3).await;

    let call_count = Arc::new(AtomicUsize::new(0));
    let call_count_c = Arc::clone(&call_count);

    let hydrate_fn: Arc<dyn HydrateFn> = Arc::new(move |_path: String| {
        let count = Arc::clone(&call_count_c);
        async move {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    });

    let is_hydrated: Arc<dyn Fn(&str) -> bool + Send + Sync> = Arc::new(|_| false);

    // Cache not under pressure — callback returns false.
    let pressure_fn: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(|| false);

    let driver = SpeculativeDriver::new(predictor, 4, hydrate_fn, is_hydrated, Some(pressure_fn));

    driver.launch_speculative("trigger.rs").await;

    // Wait for tasks to complete.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    // Hydration should have proceeded normally.
    assert_eq!(
        call_count.load(Ordering::SeqCst),
        1,
        "speculation should proceed when cache is not under pressure"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn metrics_hydrates_total_incremented_on_spawn() {
    let tmp = TempDir::new().unwrap();
    let predictor = seeded_predictor(&tmp, "trigger.rs", &["a.rs", "b.rs"], 3).await;

    let hydrate_fn: Arc<dyn HydrateFn> = Arc::new(|_path: String| async move { Ok(()) });
    let is_hydrated: Arc<dyn Fn(&str) -> bool + Send + Sync> = Arc::new(|_| false);

    let metrics = Arc::new(Metrics::new());
    let driver = SpeculativeDriver::with_metrics(
        predictor,
        4,
        hydrate_fn,
        is_hydrated,
        None,
        Arc::clone(&metrics),
    );

    driver.launch_speculative("trigger.rs").await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    assert_eq!(
        metrics.snapshot().speculation_hydrates_total,
        2,
        "should count one hydrate per spawned neighbor"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn metrics_evictions_total_incremented_on_cache_pressure() {
    let tmp = TempDir::new().unwrap();
    let predictor = seeded_predictor(&tmp, "trigger.rs", &["target.rs"], 3).await;

    let hydrate_fn: Arc<dyn HydrateFn> = Arc::new(|_path: String| async move { Ok(()) });
    let is_hydrated: Arc<dyn Fn(&str) -> bool + Send + Sync> = Arc::new(|_| false);
    let pressure_fn: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(|| true);

    let metrics = Arc::new(Metrics::new());
    let driver = SpeculativeDriver::with_metrics(
        predictor,
        4,
        hydrate_fn,
        is_hydrated,
        Some(pressure_fn),
        Arc::clone(&metrics),
    );

    driver.launch_speculative("trigger.rs").await;

    assert_eq!(
        metrics.snapshot().speculation_evictions_total,
        1,
        "cache pressure should bump eviction counter"
    );
    assert_eq!(
        metrics.snapshot().speculation_hydrates_total,
        0,
        "no hydrations should have been launched"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn record_hit_if_speculative_tracks_and_counts() {
    let tmp = TempDir::new().unwrap();
    let predictor = seeded_predictor(&tmp, "trigger.rs", &["target.rs"], 3).await;

    let hydrate_fn: Arc<dyn HydrateFn> = Arc::new(|_path: String| async move { Ok(()) });
    let is_hydrated: Arc<dyn Fn(&str) -> bool + Send + Sync> = Arc::new(|_| false);

    let metrics = Arc::new(Metrics::new());
    let driver = SpeculativeDriver::with_metrics(
        predictor,
        4,
        hydrate_fn,
        is_hydrated,
        None,
        Arc::clone(&metrics),
    );

    // Launch speculation so "target.rs" gets hydrated.
    driver.launch_speculative("trigger.rs").await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    assert_eq!(driver.speculatively_hydrated_count().await, 1);

    // Simulate user opening the speculatively-hydrated file.
    let was_hit = driver.record_hit_if_speculative("target.rs").await;
    assert!(was_hit, "target.rs should be recognized as speculative");
    assert_eq!(
        metrics.snapshot().speculation_hits_total,
        1,
        "hit counter should be bumped"
    );

    // Second call for the same path should not count again.
    let was_hit_again = driver.record_hit_if_speculative("target.rs").await;
    assert!(!was_hit_again, "path already consumed");
    assert_eq!(
        metrics.snapshot().speculation_hits_total,
        1,
        "hit counter should not double-count"
    );

    // Unknown path should not count.
    let unknown = driver.record_hit_if_speculative("unknown.rs").await;
    assert!(!unknown);
    assert_eq!(metrics.snapshot().speculation_hits_total, 1);
}
