use super::{uploads::Ticket, *};
use crate::cells::{Address, MutationIdentity, runtime::TestRuntime, unix_now_ms};
use futures_util::{StreamExt as _, stream};
use sqlx_core::{query::query, query_as::query_as, query_scalar::query_scalar};
use sqlx_postgres::{PgPool, PgPoolOptions};
use std::time::{Duration, Instant};

fn identity() -> MutationIdentity {
    let now = unix_now_ms().unwrap();
    MutationIdentity {
        request_id: Uuid::now_v7(),
        issued_at_ms: now,
        expires_at_ms: now + 60_000,
    }
}

async fn start() -> std::sync::Arc<TestRuntime> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    TestRuntime::start(listener.local_addr().unwrap()).await
}

fn ticket(payer: Uuid) -> Ticket {
    Ticket {
        payer,
        repository: Uuid::now_v7(),
        worker: Uuid::now_v7(),
        attempt: Uuid::now_v7(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn upload_replay_and_policy_changes_preserve_capacity() {
    let runtime = start().await;
    let client = &runtime.client;
    let target = Address::Billing;
    let payer = Uuid::now_v7();
    client.initialize(target).await.unwrap();
    let writer = ticket(payer);
    assert_eq!(
        client
            .command::<Reserve>(target, identity(), (writer, 10))
            .await
            .unwrap()
            .output,
        None
    );
    client
        .command::<ConfigureUploads>(target, identity(), (payer, 2, 100))
        .await
        .unwrap();
    let id = identity();
    let admitted = client
        .command::<Reserve>(target, id, (writer, 80))
        .await
        .unwrap();
    assert_eq!(admitted.output, Some(true));
    assert_eq!(
        client
            .command::<Reserve>(target, id, (writer, 80))
            .await
            .unwrap(),
        admitted
    );
    assert!(matches!(
        client.command::<Reserve>(target, id, (writer, 81)).await,
        Err(Error::RequestConflict)
    ));
    client
        .command::<ConfigureUploads>(target, identity(), (payer, 1, 40))
        .await
        .unwrap();
    assert!(
        !client
            .command::<Resize>(target, identity(), (writer, 81))
            .await
            .unwrap()
            .output
    );
    assert!(
        client
            .command::<Resize>(target, identity(), (writer, 50))
            .await
            .unwrap()
            .output
    );
    let other = Ticket {
        worker: Uuid::now_v7(),
        ..writer
    };
    assert!(
        !client
            .command::<Release>(target, identity(), other)
            .await
            .unwrap()
            .output
    );
    let status = client
        .query::<Inspect>(target, Some(admitted.receipt), payer)
        .await
        .unwrap()
        .output;
    assert_eq!((status.active, status.reserved), (1, 50));
    assert!(
        client
            .command::<Release>(target, identity(), writer)
            .await
            .unwrap()
            .output
    );
    assert!(
        !client
            .command::<Resize>(target, identity(), (writer, 1))
            .await
            .unwrap()
            .output
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn upload_admission_checks_the_exact_budget_without_integer_overflow() {
    let runtime = start().await;
    let client = &runtime.client;
    let payer = Uuid::now_v7();
    let target = Address::Billing;
    client.initialize(target).await.unwrap();
    client
        .command::<SetEgress>(target, identity(), (payer, 100))
        .await
        .unwrap();
    let first = ticket(payer);
    let second = ticket(payer);
    let reserve = |writer, bytes| client.command::<Reserve>(target, identity(), (writer, bytes));
    assert_eq!(reserve(first, 1).await.unwrap().output, None);
    client
        .command::<ConfigureUploads>(target, identity(), (payer, 3, i64::MAX))
        .await
        .unwrap();
    assert_eq!(reserve(first, 1).await.unwrap().output, Some(true));
    assert_eq!(reserve(first, 1).await.unwrap().output, Some(false));
    assert_eq!(reserve(second, i64::MAX).await.unwrap().output, Some(false));
    assert_eq!(
        reserve(second, i64::MAX - 1).await.unwrap().output,
        Some(true)
    );
    let used = client
        .query::<Inspect>(target, None, payer)
        .await
        .unwrap()
        .output;
    assert_eq!((used.active, used.reserved), (2, i64::MAX));
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_uploads_share_one_budget_per_payer() {
    let runtime = start().await;
    let client = &runtime.client;
    let target = Address::Billing;
    let payers = [Uuid::now_v7(), Uuid::now_v7()];
    client.initialize(target).await.unwrap();
    let queue = batch::Reservations::new(client.clone());
    let reservations = &queue;
    for payer in payers {
        client
            .command::<ConfigureUploads>(target, identity(), (payer, 5, 100))
            .await
            .unwrap();
    }
    let admissions = stream::iter(0..32)
        .map(|index| async move {
            reservations
                .command::<Reserve>(identity(), (ticket(payers[index % 2]), 30))
                .await
                .unwrap()
                .output
        })
        .buffer_unordered(8)
        .collect::<Vec<_>>()
        .await;
    assert_eq!(admissions.iter().filter(|a| **a == Some(true)).count(), 6);
    let stats = queue.finish().await.unwrap();
    assert_eq!(stats.requests, 32);
    assert!(stats.commits < stats.requests);
    for payer in payers {
        let status = client
            .query::<Inspect>(target, None, payer)
            .await
            .unwrap()
            .output;
        assert_eq!((status.active, status.reserved), (3, 90));
    }
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn egress_grants_are_bound_to_one_second_and_one_request() {
    let runtime = start().await;
    let client = &runtime.client;
    let target = Address::Billing;
    let payer = Uuid::now_v7();
    client.initialize(target).await.unwrap();
    let request = (payer, 7, i64::MAX);
    assert_eq!(
        client
            .command::<ReserveEgress>(target, identity(), request)
            .await
            .unwrap()
            .output
            .unwrap()
            .bytes,
        None
    );
    client
        .command::<SetEgress>(target, identity(), (payer, 10))
        .await
        .unwrap();
    assert!(
        client
            .command::<ReserveEgress>(target, identity(), (payer, 7, 0))
            .await
            .unwrap()
            .output
            .is_none()
    );
    let id = identity();
    let initial = client
        .command::<ReserveEgress>(target, id, request)
        .await
        .unwrap();
    assert_eq!(
        initial,
        client
            .command::<ReserveEgress>(target, id, request)
            .await
            .unwrap()
    );
    let first = initial.output.unwrap();
    assert_eq!(first.bytes, Some(7));
    client
        .command::<SetEgress>(target, identity(), (payer, 9))
        .await
        .unwrap();
    let next = client
        .command::<ReserveEgress>(target, identity(), request)
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(
        next.bytes,
        Some(if first.epoch_second == next.epoch_second {
            2
        } else {
            7
        })
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_preserves_upload_custody_and_original_receipts() {
    use crate::cells::runtime;
    use cellar::sdk::ShutdownMode;

    let dir = tempfile::TempDir::new().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let target = Address::Billing;
    let payer = Uuid::now_v7();
    let first = runtime::test_node(dir.path(), addr).await;
    first.client.initialize(target).await.unwrap();
    first
        .client
        .command::<ConfigureUploads>(target, identity(), (payer, 1, 100))
        .await
        .unwrap();
    let writer = ticket(payer);
    let request = identity();
    let queue = batch::Reservations::new(first.client.clone());
    let (created, duplicate) = tokio::join!(
        queue.command::<Reserve>(request, (writer, 100)),
        queue.command::<Reserve>(request, (writer, 100))
    );
    let created = created.unwrap();
    assert_eq!(duplicate.unwrap(), created);
    queue.finish().await.unwrap();
    runtime::finish_shutdown(first.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();

    let restored = runtime::test_node(dir.path(), addr).await;
    let client = &restored.client;
    let replay = client
        .command::<Reserve>(target, request, (writer, 100))
        .await
        .unwrap();
    assert_eq!(created, replay);
    let denied = client
        .command::<Reserve>(target, identity(), (ticket(payer), 1))
        .await
        .unwrap();
    assert_eq!(denied.output, Some(false));
    assert!(
        client
            .command::<Release>(target, identity(), writer)
            .await
            .unwrap()
            .output
    );
    runtime::finish_shutdown(
        restored
            .node
            .shutdown(ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}

#[derive(Clone, Copy)]
enum Ledger<'a> {
    Postgres(&'a PgPool),
    Cellar(&'a batch::Reservations),
}

#[derive(Clone, Copy, Debug)]
enum Work {
    Egress,
    Upload,
}

impl Ledger<'_> {
    async fn run(self, work: Work, payer: Uuid) {
        match work {
            Work::Egress => {
                let bytes = 8 * 1024 * 1024;
                let (granted, micros) = match self {
                    Self::Postgres(pool) => query_as::<_, (Option<i32>, i64)>(
                        "SELECT granted, valid_micros FROM crab_billing_reserve_egress($1,$2,$3)",
                    )
                    .bind(payer)
                    .bind(bytes)
                    .bind(i64::MAX)
                    .fetch_one(pool)
                    .await
                    .unwrap(),
                    Self::Cellar(client) => {
                        let grant = client
                            .command::<ReserveEgress>(identity(), (payer, bytes, i64::MAX))
                            .await
                            .unwrap()
                            .output
                            .unwrap();
                        (grant.bytes, grant.valid_micros)
                    }
                };
                assert_eq!(granted, Some(bytes));
                assert!((1..=1_000_000).contains(&micros));
            }
            Work::Upload => {
                let writer = ticket(payer);
                let initial = 2_i64 << 30;
                let final_size = 16_i64 << 20;
                match self {
                    Self::Postgres(pool) => {
                        for (bytes, resize) in [(initial, false), (final_size, true)] {
                            let accepted: Option<bool> = query_scalar(
                                "SELECT crab_billing_reserve_upload($1,$2,$3,$4,$5,$6)",
                            )
                            .bind(payer)
                            .bind(writer.repository)
                            .bind(writer.worker)
                            .bind(writer.attempt)
                            .bind(bytes)
                            .bind(resize)
                            .fetch_one(pool)
                            .await
                            .unwrap();
                            assert_eq!(accepted, Some(true));
                        }
                        let deleted = query(
                            "DELETE FROM crab_billing_uploads
                             WHERE attempt=$1 AND multipart IS NULL",
                        )
                        .bind(writer.attempt)
                        .execute(pool)
                        .await
                        .unwrap();
                        assert_eq!(deleted.rows_affected(), 1);
                    }
                    Self::Cellar(client) => {
                        assert_eq!(
                            client
                                .command::<Reserve>(identity(), (writer, initial))
                                .await
                                .unwrap()
                                .output,
                            Some(true)
                        );
                        assert!(
                            client
                                .command::<Resize>(identity(), (writer, final_size))
                                .await
                                .unwrap()
                                .output
                        );
                        assert!(
                            client
                                .command::<Release>(identity(), writer)
                                .await
                                .unwrap()
                                .output
                        );
                    }
                }
            }
        }
    }

    async fn measure(self, work: Work, payers: &[Uuid], clients: usize) {
        let sample = |i: usize| async move {
            let start = Instant::now();
            self.run(work, payers[i % payers.len()]).await;
            start.elapsed()
        };
        let _ = stream::iter(0..32)
            .map(sample)
            .buffer_unordered(clients)
            .collect::<Vec<_>>()
            .await;
        let start = Instant::now();
        let mut latency = stream::iter(0..512)
            .map(sample)
            .buffer_unordered(clients)
            .collect::<Vec<Duration>>()
            .await;
        let throughput = latency.len() as f64 / start.elapsed().as_secs_f64();
        latency.sort_unstable();
        let percentile = |p: usize| latency[(latency.len() * p).div_ceil(100) - 1].as_micros();
        let backend = match self {
            Self::Postgres(_) => "postgres",
            Self::Cellar(_) => "cellar",
        };
        println!(
            "{backend} {work:?} payers={} clients={clients} ops/s={throughput:.1} p50_us={} p95_us={} p99_us={}",
            payers.len(),
            percentile(50),
            percentile(95),
            percentile(99)
        );
    }
}

// Cellar still captures the WAL and runs passive checkpoints. Only the
// blocking truncation, which can require a full image, moves further out.
const SHORT_WAL: u32 = 128;
const LONG_WAL: u32 = 2_048;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "capacity benchmark, run with qualify_billing_capacity.py"]
async fn serial_capacity() {
    compare_capacity_ledgers(1, SHORT_WAL).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "capacity benchmark, run with qualify_billing_capacity.py"]
async fn concurrent_capacity() {
    compare_capacity_ledgers(2, SHORT_WAL).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "capacity benchmark, run with qualify_billing_capacity.py"]
async fn concurrent_capacity_longer_wal() {
    compare_capacity_ledgers(2, LONG_WAL).await;
}

async fn compare_capacity_ledgers(depth: usize, truncate_pages: u32) {
    use crate::cells::runtime;
    use cellar::sdk::ShutdownMode;

    let pool = if let Some(file) = std::env::var_os("CRAB_BILLING_BENCH_DATABASE_FILE") {
        let url = std::fs::read_to_string(file).unwrap();
        let parsed = url::Url::parse(url.trim()).unwrap();
        assert_eq!(parsed.host_str(), Some("127.0.0.1"));
        assert_eq!(parsed.path(), "/crab_capacity_benchmark");
        Some(
            PgPoolOptions::new()
                .max_connections(8)
                .connect(url.trim())
                .await
                .unwrap(),
        )
    } else {
        None
    };
    let dir = tempfile::TempDir::new().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let runtime = runtime::start_test_node(
        dir.path(),
        listener.local_addr().unwrap(),
        None,
        None,
        None,
        Some(truncate_pages),
    )
    .await;
    let client = &runtime.client;
    let payers: Vec<_> = (0..8).map(|_| Uuid::now_v7()).collect();
    let target = Address::Billing;
    client.initialize(target).await.unwrap();
    for &payer in &payers {
        if let Some(pool) = &pool {
            query(
                "INSERT INTO crab_billing_accounts
                (organization,authorizing_actor,setup_attempt,created_at,plan_revision)
             VALUES($1,$2,$3,0,1)",
            )
            .bind(payer)
            .bind(Uuid::now_v7())
            .bind(Uuid::now_v7())
            .execute(pool)
            .await
            .unwrap();
            query("INSERT INTO crab_billing_egress(organization,bytes_per_second) VALUES($1,$2)")
                .bind(payer)
                .bind(i64::MAX)
                .execute(pool)
                .await
                .unwrap();
            query(
                "INSERT INTO crab_billing_upload_limits(organization,max_concurrent,staging_bytes)
             VALUES($1,8,$2)",
            )
            .bind(payer)
            .bind(16_i64 << 30)
            .execute(pool)
            .await
            .unwrap();
        }
        client
            .command::<SetEgress>(target, identity(), (payer, i64::MAX))
            .await
            .unwrap();
        client
            .command::<ConfigureUploads>(target, identity(), (payer, 8, 16_i64 << 30))
            .await
            .unwrap();
    }
    for work in [Work::Egress, Work::Upload] {
        for (limit, clients) in [(1, 1), (1, 8), (8, 8)] {
            if let Some(pool) = &pool {
                Ledger::Postgres(pool)
                    .measure(work, &payers[..limit], clients)
                    .await;
            }
            let queue = batch::Reservations::with_depth(client.clone(), depth);
            Ledger::Cellar(&queue)
                .measure(work, &payers[..limit], clients)
                .await;
            let mut stats = queue.finish().await.unwrap();
            let steps = if matches!(work, Work::Upload) { 3 } else { 1 };
            assert_eq!(stats.requests, (512 + 32) * steps);
            stats.gates.sort_unstable();
            let gate_p99 = stats.gates[(stats.commits * 99).div_ceil(100) - 1];
            let mean = |sum: Duration| sum.as_micros() / stats.commits as u128;
            println!(
                "group requests={} commits={} mean_ingress_us={} mean_sql_us={} mean_gate_us={} peak_in_flight={} p99_gate_us={}",
                stats.requests,
                stats.commits,
                mean(stats.ingress),
                mean(stats.transaction),
                mean(stats.gates.iter().sum()),
                stats.peak_in_flight,
                gate_p99.as_micros()
            );
        }
    }
    for payer in payers {
        let status = client
            .query::<Inspect>(target, None, payer)
            .await
            .unwrap()
            .output;
        assert_eq!((status.active, status.reserved), (0, 0));
        if let Some(pool) = &pool {
            let pending: i64 =
                query_scalar("SELECT count(*) FROM crab_billing_uploads WHERE organization=$1")
                    .bind(payer)
                    .fetch_one(pool)
                    .await
                    .unwrap();
            assert_eq!(pending, 0);
        }
    }
    runtime::finish_shutdown(runtime.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
    if let Some(pool) = pool {
        pool.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_batch_isolates_replays_rejections_and_expiry_between_payers() {
    let runtime = start().await;
    let client = &runtime.client;
    let target = Address::Billing;
    client.initialize(target).await.unwrap();
    let payer = Uuid::now_v7();
    let other = Uuid::now_v7();
    for id in [payer, other] {
        client
            .command::<ConfigureUploads>(target, identity(), (id, 1, 100))
            .await
            .unwrap();
    }
    let writer = ticket(payer);
    let id = identity();
    let accepted = client
        .command::<Reserve>(target, id, (writer, 80))
        .await
        .unwrap();
    let expired = MutationIdentity {
        request_id: Uuid::now_v7(),
        issued_at_ms: id.issued_at_ms - 2000,
        expires_at_ms: id.issued_at_ms - 1000,
    };
    let queue = batch::Reservations::new(client.clone());
    let (replayed, conflict, denied, late, independent, wrong_payer) = tokio::join!(
        queue.command::<Reserve>(id, (writer, 80)),
        queue.command::<Reserve>(id, (writer, 81)),
        queue.command::<Reserve>(identity(), (ticket(payer), 10)),
        queue.command::<Release>(expired, writer),
        queue.command::<Reserve>(identity(), (ticket(other), 70)),
        queue.command::<Release>(
            identity(),
            Ticket {
                payer: other,
                ..writer
            }
        ),
    );
    assert_eq!(replayed.unwrap(), accepted);
    assert!(matches!(conflict, Err(Error::RequestConflict)));
    assert_eq!(denied.unwrap().output, Some(false));
    assert!(matches!(late, Err(Error::Expired)));
    assert_eq!(independent.unwrap().output, Some(true));
    assert!(!wrong_payer.unwrap().output);
    queue.finish().await.unwrap();
    for (id, bytes) in [(payer, 80), (other, 70)] {
        let status = client
            .query::<Inspect>(target, None, id)
            .await
            .unwrap()
            .output;
        assert_eq!((status.active, status.reserved), (1, bytes));
    }
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acknowledged_groups_recover_from_bucket_after_process_loss() {
    use crate::cells::runtime;
    use cellar::sdk::ShutdownMode;

    const CHILD: &str = "CRAB_BILLING_CRASH_FIXTURE";
    const COUNT: usize = 64;
    #[derive(Serialize, Deserialize)]
    struct Completed {
        ticket: Ticket,
        resize: MutationIdentity,
        release: MutationIdentity,
        revision: u64,
    }
    #[derive(Serialize, Deserialize)]
    struct Acknowledged {
        receipts: Vec<(MutationIdentity, Ticket, u64)>,
        completed: Vec<Completed>,
        grants: Vec<(MutationIdentity, egress::Grant, u64)>,
    }
    let target = Address::Billing;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();

    if let Some(directory) = std::env::var_os(CHILD) {
        let root = std::path::Path::new(&directory);
        let node = runtime::start_test_node(root, address, None, None, None, Some(LONG_WAL)).await;
        let payer = Uuid::now_v7();
        node.client.initialize(target).await.unwrap();
        node.client
            .command::<ConfigureUploads>(target, identity(), (payer, COUNT as i32, COUNT as i64))
            .await
            .unwrap();
        let queue = batch::Reservations::new(node.client.clone());
        let reservations = &queue;
        let receipts = stream::iter(0..COUNT)
            .map(|_| async move {
                let writer = ticket(payer);
                let request = identity();
                let result = reservations
                    .command::<Reserve>(request, (writer, 1))
                    .await
                    .unwrap();
                assert_eq!(result.output, Some(true));
                (request, writer, result.receipt.revision)
            })
            .buffer_unordered(COUNT)
            .collect::<Vec<_>>()
            .await;
        // Keep the original reservations outstanding while a second payer
        // finishes uploads. The new owner must recover both kinds of custody.
        let other = Uuid::now_v7();
        node.client
            .command::<ConfigureUploads>(target, identity(), (other, 8, 16))
            .await
            .unwrap();
        let completed = stream::iter(0..8)
            .map(|_| async move {
                let ticket = ticket(other);
                let resize = identity();
                let release = identity();
                assert_eq!(
                    reservations
                        .command::<Reserve>(identity(), (ticket, 2))
                        .await
                        .unwrap()
                        .output,
                    Some(true)
                );
                assert!(
                    reservations
                        .command::<Resize>(resize, (ticket, 1))
                        .await
                        .unwrap()
                        .output
                );
                let done = reservations
                    .command::<Release>(release, ticket)
                    .await
                    .unwrap();
                assert!(done.output);
                Completed {
                    ticket,
                    resize,
                    release,
                    revision: done.receipt.revision,
                }
            })
            .buffer_unordered(8)
            .collect::<Vec<_>>()
            .await;
        node.client
            .command::<SetEgress>(target, identity(), (payer, 80))
            .await
            .unwrap();
        let grants = stream::iter(0..8)
            .map(|_| async move {
                let id = identity();
                let granted = reservations
                    .command::<ReserveEgress>(id, (payer, 10, i64::MAX))
                    .await
                    .unwrap();
                let grant = granted.output.unwrap();
                assert_eq!(grant.bytes, Some(10));
                (id, grant, granted.receipt.revision)
            })
            .buffer_unordered(8)
            .collect::<Vec<_>>()
            .await;
        let stats = queue.finish().await.unwrap();
        assert_eq!(stats.peak_in_flight, 2);
        tokio::fs::write(
            root.join("acknowledged.json"),
            serde_json::to_vec(&Acknowledged {
                receipts,
                completed,
                grants,
            })
            .unwrap(),
        )
        .await
        .unwrap();
        // This child must exit without a graceful snapshot or shutdown.
        std::process::exit(0);
    }

    let dir = tempfile::TempDir::new().unwrap();
    let status = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "cells::billing::tests::acknowledged_groups_recover_from_bucket_after_process_loss",
        ])
        .env(CHILD, dir.path())
        .kill_on_drop(true)
        .status()
        .await
        .unwrap();
    assert!(status.success());
    let Acknowledged {
        receipts,
        completed,
        grants,
    } = serde_json::from_slice(
        &tokio::fs::read(dir.path().join("acknowledged.json"))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(receipts.len(), COUNT);

    // Leave only the object bucket available to the next owner. Expire the
    // old lease naturally, without publishing a handoff or rewriting ownership.
    tokio::fs::rename(dir.path().join("node"), dir.path().join("lost-replica"))
        .await
        .unwrap();
    tokio::time::sleep(runtime::SERVING_LEASE + Duration::from_secs(1)).await;
    let restored = runtime::test_node(dir.path(), address).await;
    let status = restored
        .client
        .query::<Inspect>(target, None, receipts[0].1.payer)
        .await
        .unwrap()
        .output;
    assert_eq!(
        (status.active, status.reserved),
        (COUNT as i64, COUNT as i64)
    );
    // The grant window has closed by now. A retry must return the original
    // deadline and revision instead of debiting the new second.
    assert_eq!(grants.len(), 8);
    for (id, grant, revision) in grants {
        let replay = restored
            .client
            .command::<ReserveEgress>(target, id, (receipts[0].1.payer, 10, i64::MAX))
            .await
            .unwrap();
        assert_eq!(
            (replay.output, replay.receipt.revision),
            (Some(grant), revision)
        );
    }
    assert_eq!(completed.len(), 8);
    let finished = restored
        .client
        .query::<Inspect>(target, None, completed[0].ticket.payer)
        .await
        .unwrap()
        .output;
    assert_eq!((finished.active, finished.reserved), (0, 0));
    for item in completed {
        assert!(
            restored
                .client
                .command::<Resize>(target, item.resize, (item.ticket, 1))
                .await
                .unwrap()
                .output
        );
        let done = restored
            .client
            .command::<Release>(target, item.release, item.ticket)
            .await
            .unwrap();
        assert_eq!((done.output, done.receipt.revision), (true, item.revision));
    }
    for (request, writer, revision) in receipts {
        let replay = restored
            .client
            .command::<Reserve>(target, request, (writer, 1))
            .await
            .unwrap();
        assert_eq!(
            (replay.output, replay.receipt.revision),
            (Some(true), revision)
        );
    }
    runtime::finish_shutdown(
        restored
            .node
            .shutdown(ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupted_import_does_not_publish_or_accept_stale_writers() {
    let runtime = start().await;
    let client = &runtime.client;
    let target = Address::Billing;
    client.initialize(target).await.unwrap();
    let begin = || client.command::<ledger::Begin>(target, identity(), "acct_fixture".into());
    let original = begin().await.unwrap().output;
    let manifest = ledger::Manifest {
        generation: original,
        tables: 1,
        rows: 0,
        parts: 0,
        bytes: 0,
        digest: String::new(),
    };
    client
        .command::<ledger::Publish>(target, identity(), manifest)
        .await
        .unwrap();
    let pending = begin().await.unwrap().output;
    let append = || {
        client.command::<ledger::Append>(
            target,
            identity(),
            (
                pending,
                0,
                vec![ledger::Part {
                    relation: "merchant".into(),
                    key: "1".into(),
                    part: 0,
                    payload: "{}".into(),
                }],
            ),
        )
    };
    append().await.unwrap();
    assert!(append().await.is_err());
    let retry = begin().await.unwrap();
    assert!(retry.output > pending);
    assert!(append().await.is_err());
    let current = client
        .query::<ledger::Current>(target, Some(retry.receipt), ())
        .await
        .unwrap();
    assert_eq!(current.output.unwrap().generation, original);
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signed_event_identity_and_paid_invoices_survive_replay() {
    let runtime = start().await;
    let client = &runtime.client;
    let target = Address::Billing;
    client.initialize(target).await.unwrap();
    let event = |created| {
        client.command::<webhooks::RecordEvent>(
            target,
            identity(),
            webhooks::Event {
                id: "evt_test".into(),
                kind: "invoice.paid".into(),
                object: "in_test".into(),
                created,
            },
        )
    };
    assert!(event(1).await.unwrap().output);
    let token = Uuid::now_v7();
    let claim = |id| client.command::<webhooks::Claim>(target, identity(), id);
    let other = Uuid::now_v7();
    let (one, two) = tokio::join!(claim(token), claim(other));
    let first = one.unwrap().output;
    let second = two.unwrap().output;
    let token = if first.is_some() { token } else { other };
    assert_ne!(first.is_some(), second.is_some());
    assert_eq!(first.or(second).unwrap().id, "evt_test");
    assert!(event(1).await.unwrap().output);
    assert!(claim(Uuid::now_v7()).await.unwrap().output.is_none());
    let finish =
        |id| client.command::<webhooks::Finish>(target, identity(), ("evt_test".into(), id, true));
    assert!(!finish(Uuid::now_v7()).await.unwrap().output);
    assert!(finish(token).await.unwrap().output);
    assert!(event(1).await.unwrap().output);
    assert!(claim(Uuid::now_v7()).await.unwrap().output.is_none());
    assert!(!event(2).await.unwrap().output);
    let payer = Uuid::now_v7();
    let pay = |status: &str, total| {
        client.command::<payments::Reconcile>(
            target,
            identity(),
            payments::Payment {
                payer,
                period: 1,
                invoice: Some("in_test".into()),
                total,
                status: status.into(),
                next: None,
                issue: None,
                issue_at: 0,
            },
        )
    };
    for (status, total, accepted) in [
        ("open", 12, true),
        ("uncollectible", 12, true),
        ("paid", 12, true),
        ("open", 12, false),
        ("paid", 13, false),
        ("void", 12, false),
        ("paid", 12, true),
    ] {
        assert_eq!(pay(status, total).await.unwrap().output, accepted);
    }
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn checkout_rejects_superseded_consent_and_retries_confirmed_projection() {
    use checkout::{Apply, BySession, Change, Claim};
    let runtime = start().await;
    let client = &runtime.client;
    let target = Address::Billing;
    client.initialize(target).await.unwrap();
    let payer = Uuid::now_v7();
    let actor = Uuid::now_v7();
    let first = Uuid::now_v7();
    let next = Uuid::now_v7();
    let change = |id, op| client.command::<Apply>(target, identity(), (payer, id, op));
    let (left, right) = tokio::join!(
        change(first, Change::Begin { actor }),
        change(next, Change::Begin { actor })
    );
    let initial = left.unwrap().output.unwrap();
    assert_eq!(right.unwrap().output.unwrap(), initial);
    let first = initial.attempt;
    let next = Uuid::now_v7();
    assert!(
        change(
            first,
            Change::Begin {
                actor: Uuid::now_v7()
            }
        )
        .await
        .unwrap()
        .output
        .is_none()
    );
    let customer = "cus_test".to_owned();
    let session = |name: &str| Change::Session {
        customer: customer.clone(),
        session: name.to_owned(),
    };
    let confirm = |name: &str| Change::Confirm {
        customer: customer.clone(),
        session: name.to_owned(),
    };
    change(first, Change::Customer(customer.clone()))
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(
        change(first, Change::Customer("cus_other".into()))
            .await
            .unwrap()
            .output
            .is_none()
    );
    change(first, session("cs_test_old"))
        .await
        .unwrap()
        .output
        .unwrap();
    change(
        first,
        Change::Replace {
            expired: "cs_test_old".into(),
            next,
        },
    )
    .await
    .unwrap()
    .output
    .unwrap();
    assert!(
        change(first, confirm("cs_test_old"))
            .await
            .unwrap()
            .output
            .is_none()
    );
    assert!(
        client
            .query::<BySession>(target, None, "cs_test_old".into())
            .await
            .unwrap()
            .output
            .is_none()
    );
    let current = "cs_test_new";
    change(next, session(current))
        .await
        .unwrap()
        .output
        .unwrap();
    let confirmed = change(next, confirm(current))
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(confirmed.ready);
    let claim = || client.command::<Claim>(target, identity(), ());
    assert_eq!(claim().await.unwrap().output.as_deref(), Some(current));
    assert_eq!(claim().await.unwrap().output, None);
    assert_eq!(
        client
            .query::<BySession>(target, None, current.into())
            .await
            .unwrap()
            .output,
        Some(confirmed)
    );
    change(next, Change::Projected(current.into()))
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(
        change(next, Change::Begin { actor })
            .await
            .unwrap()
            .output
            .is_none()
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn activation_and_cancellation_survive_stale_acknowledgements_without_postgres() {
    use service::{
        Activate, Approve, Cancel, Claim, Evidence, Inspect as Proof, Next, Projected, Status, Work,
    };
    let runtime = start().await;
    let client = &runtime.client;
    let target = Address::Billing;
    client.initialize(target).await.unwrap();
    let organization = Uuid::now_v7();
    let attempt = Uuid::now_v7();
    let actor = Uuid::now_v7();
    let fingerprint = "a".repeat(64);
    let approval =
        |digest| client.command::<Approve>(target, identity(), (fingerprint.clone(), digest));
    assert!(approval("b".repeat(64)).await.unwrap().output);
    assert!(!approval("c".repeat(64)).await.unwrap().output);
    let cancel = || client.command::<Cancel>(target, identity(), organization);
    assert_eq!(cancel().await.unwrap().output, None);
    let customer = "cus_service".to_owned();
    let session = "cs_test_service".to_owned();
    use checkout::Change;
    for change in [
        Change::Begin { actor },
        Change::Customer(customer.clone()),
        Change::Session {
            customer: customer.clone(),
            session: session.clone(),
        },
        Change::Confirm {
            customer,
            session: session.clone(),
        },
        Change::Projected(session),
    ] {
        client
            .command::<checkout::Apply>(target, identity(), (organization, attempt, change))
            .await
            .unwrap()
            .output
            .unwrap();
    }
    let claim = || client.command::<Claim>(target, identity(), organization);
    let (first, second) = tokio::join!(claim(), claim());
    let claims = [first.unwrap().output, second.unwrap().output]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    assert_eq!(claims, [(attempt, actor)]);
    let activate = |actor, activated| {
        client.command::<Activate>(
            target,
            identity(),
            Evidence {
                organization,
                actor,
                attempt,
                activated,
                deployment: fingerprint.clone(),
                scopes: "[]".into(),
            },
        )
    };
    assert!(
        !activate(actor, unix_now_ms().unwrap() / 1000 - 1)
            .await
            .unwrap()
            .output
    );
    tokio::time::sleep(Duration::from_millis(1050)).await;
    let start = unix_now_ms().unwrap() / 1000;
    assert!(!activate(Uuid::now_v7(), start).await.unwrap().output);
    assert!(activate(actor, start).await.unwrap().output);
    assert!(!activate(actor, start).await.unwrap().output);
    let evidence = client
        .query::<Proof>(target, None, (organization, actor, start))
        .await
        .unwrap()
        .output;
    assert_eq!(evidence.as_deref(), Some("[]"));
    let (a, b) = tokio::join!(cancel(), cancel());
    let deadlines = a.unwrap().output.unwrap();
    assert_eq!(b.unwrap().output, Some(deadlines));
    assert_eq!(deadlines.1 - deadlines.0, 30 * 86400);
    assert_eq!(Some(deadlines), crate::billing::service_deadlines(start));
    let ack =
        |cutoff| client.command::<Projected>(target, identity(), (organization, start, cutoff));
    ack(None).await.unwrap();
    let next = || client.query::<Next>(target, None, ());
    assert!(matches!(next().await.unwrap().output,Some(Work::Project(id)) if id==organization));
    ack(Some(deadlines.0)).await.unwrap();
    assert!(next().await.unwrap().output.is_none());
    let saved = client
        .query::<Status>(target, None, organization)
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(
        (
            saved.activated_at,
            saved.cancellation_at,
            saved.export_ends_at
        ),
        (Some(start), Some(deadlines.0), Some(deadlines.1))
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "release benchmark of physical claims on a growing payer"]
async fn physical_capacity() {
    let runtime = start().await;
    let client = &runtime.client;
    let cell = Address::Billing;
    client.initialize(cell).await.unwrap();
    let organization = Uuid::now_v7();
    let actor = Uuid::now_v7();
    client
        .command::<checkout::Apply>(
            cell,
            identity(),
            (
                organization,
                Uuid::now_v7(),
                checkout::Change::Begin { actor },
            ),
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let scope = physical::Target {
        organization,
        repository: Uuid::now_v7(),
        generation: 1,
        epoch: 1,
    };
    let mut expected = 0;
    // Retain prior batches. Scanning the payer instead of probing by key
    // makes even a small publication progressively more expensive.
    for keys in [1, 16, 128] {
        for clients in [1, 8] {
            let sample = |batch| async move {
                let objects = (0..keys)
                    .map(|i| (format!("payload/{keys}/{clients}/{batch}/{i:064x}"), 1024))
                    .collect();
                let start = Instant::now();
                let result = client
                    .command::<physical::Apply>(
                        cell,
                        identity(),
                        (scope, physical::Change::Reserve(objects)),
                    )
                    .await
                    .unwrap();
                assert_eq!(result.output, physical::Outcome::Applied);
                start.elapsed()
            };
            let start = Instant::now();
            let mut latency = stream::iter(0..256)
                .map(sample)
                .buffer_unordered(clients)
                .collect::<Vec<_>>()
                .await;
            let throughput = latency.len() as f64 / start.elapsed().as_secs_f64();
            latency.sort_unstable();
            let percentile = |p: usize| latency[(latency.len() * p).div_ceil(100) - 1].as_micros();
            println!(
                "cellar Physical keys={keys} clients={clients} batches/s={throughput:.1} p50_us={} p95_us={} p99_us={}",
                percentile(50),
                percentile(95),
                percentile(99)
            );
            expected += keys * 256 * 1024;
            let balance = client
                .query::<physical::Balance>(cell, None, organization)
                .await
                .unwrap()
                .output;
            assert_eq!(balance, Some((None, expected)));
        }
    }
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inventory_is_invisible_until_sealed_and_rejects_conflicting_retries() {
    use publication::{Frontier, Manifest, Part, Seal, Stage};
    let runtime = start().await;
    let client = &runtime.client;
    let target = Address::Billing;
    client.initialize(target).await.unwrap();
    let repository = Uuid::now_v7();
    let activation = "c".repeat(64);
    let part = |index, byte| Part {
        repository,
        activation: activation.clone(),
        index,
        contents: vec![byte; publication::PART_BYTES],
    };
    let seal = || Frontier {
        identity: publication::Identity {
            repository,
            organization: Uuid::now_v7(),
            epoch: 0,
            generation: 1,
            transaction: "a".repeat(64),
            root: "b".repeat(64),
        },
        activation: activation.clone(),
        refs: 1,
        parts: 2,
    };
    let manifest = async || {
        client
            .query::<Manifest>(target, None, (repository, activation.clone()))
            .await
            .unwrap()
            .output
    };
    assert!(
        client
            .command::<Stage>(target, identity(), part(1, 9))
            .await
            .unwrap()
            .output
    );
    assert!(
        !client
            .command::<Seal>(target, identity(), seal())
            .await
            .unwrap()
            .output
    );
    assert!(manifest().await.is_none());
    assert!(
        client
            .command::<Stage>(target, identity(), part(0, 7))
            .await
            .unwrap()
            .output
    );
    assert!(
        client
            .command::<Seal>(target, identity(), seal())
            .await
            .unwrap()
            .output
    );
    assert!(
        !client
            .command::<Stage>(target, identity(), part(0, 1))
            .await
            .unwrap()
            .output
    );
    assert!(
        !client
            .command::<Stage>(target, identity(), part(2, 1))
            .await
            .unwrap()
            .output
    );
    assert_eq!(manifest().await.unwrap().parts, 2);
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_asset_release_rolls_back_the_whole_page_and_cursor() {
    use assets::{Apply, Capture, Change, Evidence, Interval, Intervals, Metadata, Position, Seed};
    let runtime = start().await;
    let client = &runtime.client;
    let target = Address::Billing;
    client.initialize(target).await.unwrap();
    let repo = Uuid::now_v7();
    let baseline = Uuid::now_v7();
    let evidence = |n: i64| Evidence {
        sequence: n,
        digest: format!("{n:064x}"),
        observed_ms: None,
        receipt: serde_json::json!({"sequence":n,"recorded_at_ms":1,"previous":(n>1).then(||format!("{:064x}",n-1))}),
    };
    assert!(
        client
            .command::<Capture>(
                target,
                identity(),
                (repo, None, vec![evidence(1), evidence(2)])
            )
            .await
            .unwrap()
            .output
    );
    let row = |name: &str, opened_sequence| Interval {
        reference: name.into(),
        object_key: "shared".into(),
        opened_sequence,
        closed_sequence: None,
        metadata: Metadata {
            sha256: "a".repeat(64),
            encoded_bytes: 12,
            provider_etag: Some("immutable".into()),
            provider_version: None,
            provider_last_modified_ms: 12,
        },
    };
    let seed = (baseline, vec![row("first", 0)], Some((0, None)));
    assert!(
        client
            .command::<Seed>(target, identity(), seed)
            .await
            .unwrap()
            .output
    );
    let page = |encoded_bytes| {
        let retain = Change::Retain(row("second", 1));
        let release = Change::Release {
            reference: "first".into(),
            object_key: "shared".into(),
            sha256: "a".repeat(64),
            encoded_bytes,
        };
        (
            repo,
            baseline,
            (0, None),
            vec![(evidence(1).digest, retain), (evidence(2).digest, release)],
        )
    };
    let live = async |through| {
        client
            .query::<Intervals>(target, None, (baseline, through, None, true))
            .await
            .unwrap()
            .output
    };
    assert_eq!(
        client
            .command::<Apply>(target, identity(), page(13))
            .await
            .unwrap()
            .output,
        Some(false)
    );
    assert_eq!(
        client
            .query::<Position>(target, None, baseline)
            .await
            .unwrap()
            .output,
        Some((0, None))
    );
    assert_eq!(live(2).await, vec![row("first", 0)]);
    assert_eq!(
        client
            .command::<Apply>(target, identity(), page(12))
            .await
            .unwrap()
            .output,
        Some(true)
    );
    assert_eq!(
        client
            .command::<Apply>(target, identity(), page(12))
            .await
            .unwrap()
            .output,
        None
    );
    assert_eq!(live(1).await, vec![row("first", 0), row("second", 1)]);
    assert_eq!(live(2).await, vec![row("second", 1)]);
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replay_publishes_heads_and_objects_together_and_preserves_missing_clocks() {
    use payload::{
        Begin, Clocks, Heads, INITIAL, Metadata, Page, Publish, SaveHeads, Stage, Step, View,
    };
    let runtime = start().await;
    let client = &runtime.client;
    let target = Address::Billing;
    client.initialize(target).await.unwrap();
    let baseline = Uuid::now_v7();
    let scope = physical::Target {
        organization: Uuid::now_v7(),
        repository: Uuid::now_v7(),
        generation: 1,
        epoch: 0,
    };
    let heads = |step, byte| (baseline, step, vec![("refs/heads/main".into(), vec![byte])]);
    let current = async |cut| {
        client
            .query::<Heads>(target, None, (baseline, cut, None))
            .await
            .unwrap()
            .output
    };
    let objects = async |cut| {
        client
            .query::<Page>(target, None, (baseline, View::Cut(cut), None))
            .await
            .unwrap()
            .output
    };
    let page = |key: &str| {
        (
            key.to_owned(),
            Metadata {
                family: "lfs".into(),
                payload: 8,
                encoded: 8,
                version: None,
                etag: Some("v1".into()),
                modified_ms: 1,
            },
        )
    };
    assert!(
        client
            .command::<SaveHeads>(target, identity(), heads(INITIAL, 1))
            .await
            .unwrap()
            .output
    );
    assert!(
        client
            .command::<Stage>(
                target,
                identity(),
                (baseline, 7, vec![page("keep"), page("close")])
            )
            .await
            .unwrap()
            .output
    );
    assert!(
        client
            .command::<Publish>(target, identity(), (baseline, None, 7))
            .await
            .unwrap()
            .output
    );
    let step = Step {
        step: 8,
        source: "git".into(),
        native_sequence: 8,
        before_digest: "a".repeat(64),
        after_digest: "a".repeat(64),
        evidence_digest: "b".repeat(64),
    };
    assert!(
        client
            .command::<Begin>(target, identity(), (baseline, step))
            .await
            .unwrap()
            .output
    );
    assert!(
        client
            .command::<SaveHeads>(target, identity(), heads(8, 2))
            .await
            .unwrap()
            .output
    );
    assert!(
        client
            .command::<Stage>(
                target,
                identity(),
                (baseline, 8, vec![page("keep"), page("new")])
            )
            .await
            .unwrap()
            .output
    );
    assert_eq!(current(8).await, heads(INITIAL, 1).2);
    assert_eq!(objects(8).await, objects(7).await);
    for _ in 0..2 {
        assert!(
            client
                .command::<Publish>(target, identity(), (baseline, Some(7), 8))
                .await
                .unwrap()
                .output
        );
    }
    assert_eq!(current(7).await, heads(INITIAL, 1).2);
    assert_eq!(current(8).await, heads(8, 2).2);
    let spans = objects(8)
        .await
        .into_iter()
        .map(|r| (r.object_key, r.opened, r.closed))
        .collect::<Vec<_>>();
    assert_eq!(
        spans,
        vec![
            ("close".into(), 7, Some(8)),
            ("keep".into(), 7, None),
            ("new".into(), 8, None)
        ]
    );
    let clocks = client
        .query::<Clocks>(target, None, (scope, baseline, 7, 8))
        .await
        .unwrap()
        .output;
    assert_eq!(clocks.len(), 1);
    assert_eq!(clocks[0].observed_at_ms, None);
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_sweep_rechecks_grace_and_rejects_a_replaced_fence() {
    use history::{Change, Find, Job, Lookup, Record, Update};
    let runtime = start().await;
    let client = &runtime.client;
    let address = Address::Billing;
    client.initialize(address).await.unwrap();
    let repository = Uuid::now_v7();
    let organization = Uuid::now_v7();
    let before = "a".repeat(64);
    let change = async |input| {
        client
            .command::<Update>(address, identity(), (repository, input))
            .await
            .unwrap()
            .output
    };
    let applied = || Record {
        job: Job {
            organization,
            epoch: 1,
            placement: 1,
            before: before.clone(),
            fence: "b".repeat(64),
            expires_at: 1,
            keep_last: 1,
            entered: "c".repeat(64),
            retired: "d".repeat(64),
            released: "e".repeat(64),
        },
        created_us: 1,
        state: "applied".into(),
        pruned_ms: None,
        reclamation: None,
        finished_ms: None,
        retry_ms: 0,
        reclaimed_ms: None,
    };
    assert!(change(Change::Import(applied())).await);
    assert!(change(Change::Import(applied())).await);
    assert!(change(Change::Prune(before.clone())).await);
    assert!(!change(Change::Import(applied())).await);
    let enter = "f".repeat(64);
    let plan = || {
        Change::Plan(
            1,
            before.clone(),
            serde_json::json!({"entered": enter, "organization":organization, "epoch":1})
                .to_string(),
        )
    };
    assert!(!change(plan()).await);
    assert!(change(Change::Age).await);
    assert!(change(plan()).await);
    let scope = physical::Target {
        repository,
        organization,
        generation: 1,
        epoch: 1,
    };
    let stale = "0".repeat(64);
    assert!(!change(Change::Finish(before.clone(), stale.clone())).await);
    assert!(change(Change::Finish(before.clone(), enter.clone())).await);
    assert!(!change(Change::Release(scope, before.clone(), stale)).await);
    assert!(change(Change::Release(scope, before.clone(), enter)).await);
    let latest = client
        .query::<Lookup>(address, None, (repository, Find::Latest))
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(latest.reclaimed_ms.is_some() && latest.reclamation.is_none());
    runtime.shutdown().await.unwrap();
}
