use super::*;
use std::sync::Arc;
use tempfile::TempDir;
use tokio::sync::{Notify, oneshot};

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn waiting_allows_the_holder_future_to_release() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join("workflow");
    let holder = SchedulerLock::try_acquire(&root).unwrap().unwrap();
    let (acquired, ()) = tokio::join!(
        biased;
        async { SchedulerLock::acquire(&root, Duration::from_millis(100)).await },
        async {
            tokio::time::sleep(Duration::from_millis(1)).await;
            drop(holder);
        }
    );
    assert!(acquired.is_ok(), "lock waiting starved the holder future");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn cancelled_wait_does_not_retain_lock_ownership() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join("workflow");
    let holder = SchedulerLock::try_acquire(&root).unwrap().unwrap();
    let cancelled = tokio::time::timeout(
        Duration::from_millis(10),
        SchedulerLock::acquire(&root, Duration::from_secs(5)),
    )
    .await;
    assert!(cancelled.is_err());
    drop(holder);
    let next = SchedulerLock::try_acquire(&root).unwrap();
    assert!(next.is_some(), "cancelled waiter retained lock ownership");
}

#[tokio::test(flavor = "multi_thread")]
async fn acquire_succeeds_on_free_lock() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("workflow");
    let guard = SchedulerLock::acquire(&root, Duration::from_millis(100))
        .await
        .unwrap();
    assert!(guard.path().exists());
    assert_eq!(guard.path().file_name().unwrap(), LOCKFILE_NAME);
    let pid = read_holder_pid(guard.path()).expect("pid recorded");
    assert_eq!(pid, std::process::id());
}

#[test]
fn try_acquire_returns_some_on_free_lock() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("workflow");
    let guard = SchedulerLock::try_acquire(&root).unwrap();
    assert!(guard.is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn drop_releases_lock_and_retains_diagnostic_file() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("workflow");
    let path = {
        let guard = SchedulerLock::acquire(&root, Duration::ZERO).await.unwrap();
        assert!(guard.path().exists());
        guard.path().to_path_buf()
    };
    assert!(path.exists(), "lockfile should remain for the next holder");
    #[cfg(windows)]
    assert!(
        !pid_path(&path).exists(),
        "lock PID sidecar should be removed after drop"
    );

    // Re-acquire: should succeed.
    let _next = SchedulerLock::acquire(&root, Duration::ZERO).await.unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn drop_releases_lock_with_a_duplicated_descriptor() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("workflow");
    let guard = SchedulerLock::acquire(&root, Duration::ZERO).await.unwrap();
    // A concurrent fork can retain this open-file description until exec,
    // even though the descriptor is close-on-exec. Model it without timing.
    let duplicate = guard.file.as_ref().unwrap().try_clone().unwrap();
    drop(guard);
    let next = SchedulerLock::acquire(&root, Duration::ZERO).await.unwrap();
    drop(duplicate);
    assert!(SchedulerLock::try_acquire(&root).unwrap().is_none());
    drop(next);
}

// --- Two-tokio-task contention tests ---
//
// All integration-style concurrency tests live within a single
// process (same PID), so we assert `held_by.is_some()` rather
// than checking for a specific PID value; the holder and waiter
// share `std::process::id()`.

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_b_try_acquire_is_none_while_task_a_holds() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("workflow");

    let acquired = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (done_tx, done_rx) = oneshot::channel();

    let acquired_a = acquired.clone();
    let release_a = release.clone();
    let root_a = root.clone();
    let task_a = tokio::spawn(async move {
        let _guard = SchedulerLock::acquire(&root_a, Duration::ZERO)
            .await
            .unwrap();
        acquired_a.notify_one();
        release_a.notified().await;
        let _ = done_tx.send(());
    });

    // Wait until task A reports it owns the lock.
    acquired.notified().await;

    let root_b = root.clone();
    let outcome = tokio::task::spawn_blocking(move || SchedulerLock::try_acquire(&root_b))
        .await
        .unwrap()
        .unwrap();
    assert!(
        outcome.is_none(),
        "try_acquire must report None while task A holds the lock"
    );

    release.notify_one();
    done_rx.await.unwrap();
    task_a.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_b_acquire_times_out_with_holder_pid() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("workflow");

    let acquired = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());

    let acquired_a = acquired.clone();
    let release_a = release.clone();
    let root_a = root.clone();
    let task_a = tokio::spawn(async move {
        let _guard = SchedulerLock::acquire(&root_a, Duration::ZERO)
            .await
            .unwrap();
        acquired_a.notify_one();
        release_a.notified().await;
    });

    acquired.notified().await;

    let root_b = root.clone();
    let timeout = Duration::from_millis(500);
    let started = Instant::now();
    let err = SchedulerLock::acquire(&root_b, timeout)
        .await
        .expect_err("acquire must time out while A holds the lock");
    let elapsed = started.elapsed();

    match err {
        WorkflowError::WorkflowLockTimeout { held_by, waited_ms } => {
            // held_by is present — task A wrote its PID (same as
            // ours in-process) before handing off. We don't
            // assert the exact value because all threads share a
            // PID; only its presence matters for the diagnostic.
            assert!(held_by.is_some(), "held_by must carry the holder PID");
            assert_eq!(
                held_by.unwrap(),
                std::process::id(),
                "same-process PID matches std::process::id()"
            );
            // waited_ms is within an order of magnitude of the
            // timeout — timing assertions are loose to avoid CI
            // flakiness on slow runners.
            assert!(
                waited_ms >= 400,
                "waited_ms should be >= timeout, got {waited_ms}"
            );
            assert!(
                elapsed >= timeout,
                "wall-clock wait must be at least the timeout budget"
            );
        }
        other => panic!("expected WorkflowLockTimeout, got {other}"),
    }

    release.notify_one();
    task_a.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_b_can_acquire_after_task_a_releases() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("workflow");

    let acquired = Arc::new(Notify::new());
    let released = Arc::new(Notify::new());

    let acquired_a = acquired.clone();
    let released_a = released.clone();
    let root_a = root.clone();
    let task_a = tokio::spawn(async move {
        {
            let _guard = SchedulerLock::acquire(&root_a, Duration::ZERO)
                .await
                .unwrap();
            acquired_a.notify_one();
            // Hold briefly then drop by leaving scope.
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        released_a.notify_one();
    });

    acquired.notified().await;

    // Start the waiter with a generous timeout — it should
    // succeed after task A's 100ms hold + drop.
    let root_b = root.clone();
    let task_b =
        tokio::spawn(async move { SchedulerLock::acquire(&root_b, Duration::from_secs(5)).await });

    // Wait for task A to finish, then check that task B's
    // acquisition completed successfully.
    task_a.await.unwrap();
    released.notified().await;
    let guard_b = task_b
        .await
        .unwrap()
        .expect("task B must eventually acquire");
    assert!(guard_b.path().exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_wait_zero_timeout_fails_fast_when_held() {
    // `--no-wait` plumbing passes `Duration::ZERO`: the call
    // must return WorkflowLockTimeout without sleeping when the
    // lock is already held.
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("workflow");

    let acquired = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());

    let acquired_a = acquired.clone();
    let release_a = release.clone();
    let root_a = root.clone();
    let task_a = tokio::spawn(async move {
        let _guard = SchedulerLock::acquire(&root_a, Duration::ZERO)
            .await
            .unwrap();
        acquired_a.notify_one();
        release_a.notified().await;
    });

    acquired.notified().await;

    let root_b = root.clone();
    let started = Instant::now();
    let err = SchedulerLock::acquire(&root_b, Duration::ZERO)
        .await
        .expect_err("no-wait must fail fast");
    let elapsed = started.elapsed();

    assert!(
        matches!(err, WorkflowError::WorkflowLockTimeout { .. }),
        "wrong variant: {err}"
    );
    assert!(
        elapsed < Duration::from_millis(250),
        "no-wait path must not sleep; took {elapsed:?}"
    );

    release.notify_one();
    task_a.await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn acquire_creates_missing_parent_directory() {
    let tmp = TempDir::new().unwrap();
    // Workflow root two levels deep — neither exists yet.
    let root = tmp.path().join("a").join("b").join("workflow");
    assert!(!root.exists());
    let _guard = SchedulerLock::acquire(&root, Duration::ZERO).await.unwrap();
    assert!(root.is_dir());
}

#[test]
fn read_holder_pid_returns_none_for_missing_file() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("missing.lock");
    assert_eq!(read_holder_pid(&path), None);
}

#[test]
fn read_holder_pid_returns_none_for_empty_file() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("empty.lock");
    std::fs::write(&path, b"").unwrap();
    assert_eq!(read_holder_pid(&path), None);
}

#[test]
fn read_holder_pid_returns_none_for_garbage() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("garbage.lock");
    std::fs::write(&path, b"not-a-number\n").unwrap();
    assert_eq!(read_holder_pid(&path), None);
}
