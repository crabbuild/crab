use super::*;
use tempfile::TempDir;

async fn open_predictor(tmp: &TempDir) -> Predictor {
    let db_path = tmp.path().join("access.db");
    let db = AsyncAccessDb::open(db_path).await.unwrap();
    Predictor::new(db, DEFAULT_WINDOW_MS, DEFAULT_TOP_K, DEFAULT_MIN_COUNT)
}

async fn open_predictor_custom(
    tmp: &TempDir,
    window_ms: i64,
    top_k: usize,
    min_count: i64,
) -> Predictor {
    let db_path = tmp.path().join("access.db");
    let db = AsyncAccessDb::open(db_path).await.unwrap();
    Predictor::new(db, window_ms, top_k, min_count)
}

#[tokio::test]
async fn roll_up_empty_db_returns_zero() {
    let tmp = TempDir::new().unwrap();
    let predictor = open_predictor(&tmp).await;

    let pairs = predictor.roll_up().await.unwrap();
    assert_eq!(pairs, 0);
}

#[tokio::test]
async fn roll_up_single_event_returns_zero() {
    let tmp = TempDir::new().unwrap();
    let predictor = open_predictor(&tmp).await;

    predictor
        .db
        .record_access("a.rs".into(), 1000, "run-1".into())
        .await
        .unwrap();

    let pairs = predictor.roll_up().await.unwrap();
    assert_eq!(pairs, 0);
}

#[tokio::test]
async fn roll_up_creates_co_access_edges() {
    let tmp = TempDir::new().unwrap();
    let predictor = open_predictor(&tmp).await;

    // Three events within the 5s window.
    predictor
        .db
        .record_access("a.rs".into(), 1000, "run-1".into())
        .await
        .unwrap();
    predictor
        .db
        .record_access("b.rs".into(), 2000, "run-1".into())
        .await
        .unwrap();
    predictor
        .db
        .record_access("c.rs".into(), 3000, "run-1".into())
        .await
        .unwrap();

    let pairs = predictor.roll_up().await.unwrap();
    // Pairs: (a→b), (a→c), (b→c) = 3
    assert_eq!(pairs, 3);

    // Verify edges exist (min_count=1 to see them).
    let neighbors_a = predictor.db.top_k("a.rs".into(), 10, 1).await.unwrap();
    assert_eq!(neighbors_a.len(), 2);
    assert!(neighbors_a.contains(&"b.rs".to_string()));
    assert!(neighbors_a.contains(&"c.rs".to_string()));
}

#[tokio::test]
async fn roll_up_skips_self_pairs() {
    let tmp = TempDir::new().unwrap();
    let predictor = open_predictor(&tmp).await;

    // Same file accessed twice.
    predictor
        .db
        .record_access("a.rs".into(), 1000, "run-1".into())
        .await
        .unwrap();
    predictor
        .db
        .record_access("a.rs".into(), 2000, "run-1".into())
        .await
        .unwrap();

    let pairs = predictor.roll_up().await.unwrap();
    assert_eq!(pairs, 0);
}

#[tokio::test]
async fn roll_up_respects_window() {
    let tmp = TempDir::new().unwrap();
    // Use a 1-second window.
    let predictor = open_predictor_custom(&tmp, 1000, 8, 1).await;

    // Events 500ms apart — within window.
    predictor
        .db
        .record_access("a.rs".into(), 9500, "run-1".into())
        .await
        .unwrap();
    predictor
        .db
        .record_access("b.rs".into(), 10000, "run-1".into())
        .await
        .unwrap();

    let pairs = predictor.roll_up().await.unwrap();
    assert_eq!(pairs, 1);

    let neighbors = predictor.db.top_k("a.rs".into(), 10, 1).await.unwrap();
    assert_eq!(neighbors, vec!["b.rs"]);
}

#[tokio::test]
async fn predict_returns_empty_below_threshold() {
    let tmp = TempDir::new().unwrap();
    let predictor = open_predictor(&tmp).await;

    // Record events and roll up once — each pair gets count=1,
    // but default min_count is 3.
    predictor
        .db
        .record_access("a.rs".into(), 1000, "run-1".into())
        .await
        .unwrap();
    predictor
        .db
        .record_access("b.rs".into(), 2000, "run-1".into())
        .await
        .unwrap();

    predictor.roll_up().await.unwrap();

    let predictions = predictor.predict("a.rs").await.unwrap();
    assert!(predictions.is_empty(), "count=1 is below min_count=3");
}

#[tokio::test]
async fn predict_returns_neighbors_above_threshold() {
    let tmp = TempDir::new().unwrap();
    let predictor = open_predictor(&tmp).await;

    // Simulate 3 separate access sequences so roll_up increments
    // the co-access count to 3.
    for run in 0..3 {
        let base_ts = (run as i64) * 10_000;
        predictor
            .db
            .record_access("a.rs".into(), base_ts + 1000, format!("run-{run}"))
            .await
            .unwrap();
        predictor
            .db
            .record_access("b.rs".into(), base_ts + 2000, format!("run-{run}"))
            .await
            .unwrap();
    }

    // Roll up picks up the most recent window; run multiple times
    // to accumulate counts from overlapping windows.
    // Actually, get_recent_events uses a window from the max ts,
    // so we need all events within 5s of the latest. Let's use
    // timestamps that all fall within the window.
    // Re-seed with tightly packed timestamps.
    predictor.db.clear().await.unwrap();

    for run in 0..3 {
        let offset = (run as i64) * 100;
        predictor
            .db
            .record_access("a.rs".into(), 1000 + offset, format!("run-{run}"))
            .await
            .unwrap();
        predictor
            .db
            .record_access("b.rs".into(), 1500 + offset, format!("run-{run}"))
            .await
            .unwrap();
    }

    let pairs = predictor.roll_up().await.unwrap();
    assert!(pairs > 0);

    let predictions = predictor.predict("a.rs").await.unwrap();
    assert!(
        predictions.contains(&"b.rs".to_string()),
        "b.rs should be predicted after 3+ co-accesses"
    );
}

#[tokio::test]
async fn predict_respects_top_k_limit() {
    let tmp = TempDir::new().unwrap();
    // top_k=2, min_count=1
    let predictor = open_predictor_custom(&tmp, 5000, 2, 1).await;

    // Create co-access edges directly via upsert for determinism.
    for i in 0..5 {
        let name = format!("file_{i}.rs");
        let count = 10 - i;
        for _ in 0..count {
            predictor
                .db
                .upsert_co_access("a.rs".into(), name.clone(), 1000)
                .await
                .unwrap();
        }
    }

    let predictions = predictor.predict("a.rs").await.unwrap();
    assert_eq!(predictions.len(), 2, "should return at most top_k=2");
    // Highest counts first.
    assert_eq!(predictions[0], "file_0.rs");
    assert_eq!(predictions[1], "file_1.rs");
}

#[tokio::test]
async fn background_rollup_runs_and_can_be_aborted() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("access.db");
    let db = AsyncAccessDb::open(db_path).await.unwrap();

    // Seed some events.
    db.record_access("a.rs".into(), 1000, "run-1".into())
        .await
        .unwrap();
    db.record_access("b.rs".into(), 2000, "run-1".into())
        .await
        .unwrap();

    let predictor = Arc::new(Predictor::new(
        db.clone(),
        DEFAULT_WINDOW_MS,
        DEFAULT_TOP_K,
        1,
    ));

    // Spawn with a short debounce so it fires quickly in tests.
    let handle = Arc::clone(&predictor).spawn_background_rollup(50);

    // Give it time to run at least one roll-up cycle.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    // Abort the background task.
    handle.abort();

    // Verify the roll-up ran — co-access edge should exist.
    let neighbors = db.top_k("a.rs".into(), 10, 1).await.unwrap();
    assert!(
        neighbors.contains(&"b.rs".to_string()),
        "background roll-up should have created co-access edge"
    );
}
