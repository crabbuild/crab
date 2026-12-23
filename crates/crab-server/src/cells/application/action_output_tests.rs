use super::*;
use crate::{
    cells::{
        action_artifacts::{self, Artifact},
        action_logs::{self, Page, Record},
        action_output::{Delete, Target},
        actions::{Key, Run},
        runtime, unix_now_ms,
    },
    tests::{auth_state::DelayedAuth, http::Harness},
};
use cellar::sdk::ShutdownMode;
use serde_json::json;

type Check = Arc<dyn Fn(Storage) -> HandlerFuture<()> + Send + Sync>;

async fn with_storage(check: Check) {
    // Run against real Cellar storage, advancing only the transaction clock.
    struct Probe(Arc<dyn Cell>, Check);
    impl Cell for Probe {
        fn invoke(self: Arc<Self>, context: Context, event: Invocation) -> HandlerFuture<Output> {
            Box::pin(async move {
                (self.1)(context.storage()?).await?;
                self.0.clone().invoke(context, event).await
            })
        }
    }
    let app = compiled(None).unwrap();
    let router = app.clone();
    let mut registry = Registry::new(move |ctx, event| router.clone().invoke(ctx, event));
    for &(_, class) in runtime::CELL_BINDINGS {
        let app = app.clone();
        let check = check.clone();
        registry = registry
            .cell(class, move |ctx, id| {
                Ok(Arc::new(Probe(app.create_cell(ctx, id)?, check.clone())))
            })
            .unwrap();
    }
    let local = tempfile::tempdir().unwrap();
    let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cells = runtime::test_node_with_application(
        local.path(),
        public.local_addr().unwrap(),
        Arc::new(registry),
    )
    .await;
    let result = cells.client.initialize(Uuid::now_v7()).await;
    runtime::finish_shutdown(cells.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
    result.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_job_retry_never_collects_the_original_artifact() {
    with_storage(Arc::new(|storage| {
        Box::pin(async move {
            storage.transaction_sync(|s| {
                let ctx = Transaction::alarm(s, unix_now_ms()?);
                let mut saved = Artifact::new(0, 2, "saved".into(), 1, b"data")?;
                saved.sealed = true;
                saved.source_attempt = Some(1);
                let expires = saved.expires_ms;
                action_artifacts::inherit(&ctx, &[saved])?;
                assert_eq!(action_artifacts::visible(&ctx)?.len(), 1);
                let expired = Transaction::alarm(s, expires);
                assert!(action_artifacts::visible(&expired)?.is_empty());
                assert_eq!(action_artifacts::schedule(&expired, None)?, None);
                assert_eq!(s.get_alarm()?, None);
                s.rollback()?;
                Ok(())
            })?;
            Ok(())
        })
    }))
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn artifact_alarm_retries_the_same_key_and_preserves_log_expiry() {
    with_storage(Arc::new(|storage| {
        Box::pin(async move {
            storage.transaction_sync(|s| {
                let now = unix_now_ms()?;
                let ctx = Transaction::alarm(s, now);
                let pending = Artifact::new(0, 1, "partial".into(), 1, b"x")?;
                assert!(pending.reserve(&ctx).is_err());
                ctx.put_document("actions/v1/permits", &[0])?;
                pending.reserve(&ctx)?;
                let replay = Artifact::new(0, 1, "partial".into(), 1, b"x")?;
                assert_eq!(replay.reserve(&ctx)?, pending);
                let saved = Artifact::new(0, 2, "saved".into(), 1, b"y")?;
                saved.reserve(&ctx)?;
                ctx.put_document("actions/v1/permits", &[0usize; 0])?;
                assert!(saved.seal(&ctx).is_err());
                ctx.put_document("actions/v1/permits", &[0])?;
                saved.seal(&ctx)?;
                assert_eq!(action_artifacts::visible(&ctx)?.len(), 1);
                let log_expiry = Some(now + 120_000);
                for time in [now, now + 60_000] {
                    let tick = Transaction::alarm(s, time);
                    assert_eq!(
                        action_artifacts::schedule(&tick, log_expiry)?,
                        Some(pending.id)
                    );
                    assert_eq!(s.get_alarm()?, Some(time + 60_000));
                }
                action_artifacts::collected(&ctx, pending.id)?;
                assert_eq!(action_artifacts::schedule(&ctx, log_expiry)?, None);
                assert_eq!(s.get_alarm()?, log_expiry);
                assert_eq!(action_artifacts::schedule(&ctx, None)?, None);
                assert_eq!(s.get_alarm()?, Some(saved.expires_ms));
                let expired = Transaction::alarm(s, saved.expires_ms);
                assert!(action_artifacts::visible(&expired)?.is_empty());
                assert_eq!(action_artifacts::schedule(&expired, None)?, Some(saved.id));
                action_artifacts::collected(&expired, saved.id)?;
                assert_eq!(action_artifacts::schedule(&expired, None)?, None);
                assert_eq!(s.get_alarm()?, None);
                s.rollback()?;
                Ok(())
            })?;
            Ok(())
        })
    }))
    .await;
}

// Store a run whose only job holds its permit.
fn granted(s: &Storage, now: i64) -> crate::cells::Result<Run> {
    let source = "on: workflow_dispatch\njobs:\n  ci:\n    runs-on: ubuntu-latest\n    steps: [{run: exit}]\n";
    let plan = crate::actions::plan::fixture(source).unwrap();
    let run = Run {
        key: Key {
            repository: Uuid::now_v7(),
            run: Uuid::now_v7(),
            attempt: 1,
        },
        workflow: Uuid::now_v7(),
        event: Uuid::now_v7(),
        source_transaction: "source".into(),
        push: None,
        pull: None,
        full_name: "team/private".into(),
        path: ".github/workflows/ci.yml".into(),
        reference: "refs/heads/main".into(),
        commit: "a".repeat(40),
        owner_epoch: 1,
        plan_digest: plan.digest()?,
        enrollment: Some("issuer".into()),
        queued_ms: now,
        source_expires_ms: now + 100_000,
        queue_deadline_ms: now + 10_000,
        deadline_ms: now + 100_000,
    };
    let ctx = &mut Transaction::alarm(s, now);
    actions::initialize(ctx, run.key, true)?;
    let capture = actions::Capture {
        run: run.clone(),
        plan,
        replay: Default::default(),
    };
    actions::Start::execute(ctx, capture)?;
    let jobs = [0].into();
    actions::Grant::execute(
        ctx,
        actions::Grant {
            run: run.clone(),
            jobs,
        },
    )?;
    Ok(run)
}

fn ended(s: &Storage, now: i64) -> crate::cells::Result<String> {
    match actions::due(&Transaction::alarm(s, now))? {
        Some(actions::Work::Finish(_, status)) => Ok(status),
        _ => panic!("the run must end"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_run_that_never_started_ends_at_its_queue_deadline() {
    with_storage(Arc::new(|storage| {
        Box::pin(async move {
            for started in [false, true] {
                storage.transaction_sync(|s| {
                    let run = granted(s, unix_now_ms()?)?;
                    if started {
                        let ctx = Transaction::alarm(s, run.queued_ms);
                        actions::begin_open(&ctx, 0, "sandbox")?;
                    }
                    let work = actions::due(&Transaction::alarm(s, run.queue_deadline_ms))?;
                    let dispatched = matches!(work, Some(actions::Work::Dispatch(..)));
                    assert_eq!(dispatched, started);
                    assert_eq!(ended(s, run.deadline_ms)?, "timed_out");
                    s.rollback()?;
                    Ok(())
                })?;
            }
            Ok(())
        })
    }))
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revoked_run_ends_as_cancelled_unless_it_already_has_a_result() {
    with_storage(Arc::new(|storage| {
        Box::pin(async move {
            for (late, expected) in [(false, "cancelled"), (true, "timed_out")] {
                storage.transaction_sync(|s| {
                    let run = granted(s, unix_now_ms()?)?;
                    if late {
                        ended(s, run.queue_deadline_ms)?;
                    }
                    actions::revoke(&Transaction::alarm(s, run.queued_ms))?;
                    assert_eq!(ended(s, run.queued_ms)?, expected);
                    s.rollback()?;
                    Ok(())
                })?;
            }
            Ok(())
        })
    }))
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn attempt_alarms_never_delete_repository_owned_cache_objects() {
    with_storage(Arc::new(|storage| {
        Box::pin(async move {
            storage.transaction_sync(|s| {
                let ctx = Transaction::alarm(s, unix_now_ms()?);
                ctx.put_document("actions/v1/permits", &[0])?;
                let mut cache = Artifact::new(0, 0, String::new(), 7, b"payload")?;
                cache.cache = true;
                cache.reserve(&ctx)?;
                cache.seal(&ctx)?;
                assert!(action_artifacts::visible(&ctx)?.is_empty());
                assert_eq!(action_artifacts::schedule(&ctx, None)?, None);
                assert_eq!(s.get_alarm()?, None);
                let expired = Transaction::alarm(s, cache.expires_ms);
                assert_eq!(action_artifacts::schedule(&expired, None)?, None);
                action_artifacts::release_caches(&expired)?;
                assert!(action_artifacts::ledger(&expired)?.is_empty());
                s.rollback()?;
                Ok(())
            })?;
            Ok(())
        })
    }))
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn log_intents_survive_lost_puts_and_expire_with_unpublished_pages() {
    let origin = Arc::new(DelayedAuth::default());
    let h = Harness::new_with_store(false, false, crab_storage::Store::new(origin.clone())).await;
    let server = h.server.clone();
    with_storage(Arc::new(move |storage| {
        let origin = origin.clone();
        let server = server.clone();
        check_logs(storage, origin, server)
    }))
    .await;
    h.close().await;
}

fn check_logs(
    storage: Storage,
    origin: Arc<DelayedAuth>,
    server: Arc<crate::server::Server>,
) -> HandlerFuture<()> {
    Box::pin(async move {
        let repo = server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        let key = Key {
            repository: repo.id,
            run: Uuid::now_v7(),
            attempt: 1,
        };
        let now = unix_now_ms()?;
        let run = Run {
            key,
            workflow: Uuid::now_v7(),
            event: Uuid::now_v7(),
            source_transaction: "source".into(),
            push: None,
            pull: None,
            full_name: "team/private".into(),
            path: ".github/workflows/ci.yml".into(),
            reference: "refs/heads/main".into(),
            commit: "a".repeat(40),
            owner_epoch: repo.ownership_epoch,
            plan_digest: "b".repeat(64),
            enrollment: Some("issuer".into()),
            queued_ms: now,
            source_expires_ms: now + 100,
            queue_deadline_ms: now + 1000,
            deadline_ms: now + 2000,
        };
        storage.transaction_sync(|s| {
            let ctx = Transaction::alarm(s, now);
            ctx.put_document(actions::STATE, &run)?;
            let job = json!({
                "id":"build", "workflow":"ci", "runner":"ubuntu-latest","contents_read":true,
                "continue_on_error":false, "needs":[], "matrix":{}, "timeout_minutes":1,
                "max_parallel":1,"fail_fast":true,"state":"running"
            });
            ctx.put_document("actions/v1/jobs/00", &job)?;
            ctx.put_document("actions/v1/permits", &[0])?;
            Ok(())
        })?;
        let diagnostic = "::error file=src/lib.rs,line=12,col=4::Invalid field";
        let approved = [
            "build ready".to_owned(),
            diagnostic.to_owned(),
            "::error file=hidden,line=3::Unobserved".to_owned(),
        ];
        let record = |index, partial| Record {
            run: &run,
            job: 0,
            index,
            label: Some("Build project"),
            approved: &approved,
            partial,
            seal: false,
            error: None,
        };
        let next = || {
            storage.transaction_sync(|s| {
                Ok(action_logs::position(&Transaction::alarm(s, now), &run, 0)?)
            })
        };
        assert_eq!(next()?, Some((0, 0)));
        let page = |cursor, at| {
            storage.transaction_sync(|s| {
                Ok(Page::execute(
                    &mut Transaction::alarm(s, at),
                    Page {
                        run: run.clone(),
                        job: "build".into(),
                        cursor,
                    },
                )?)
            })
        };
        let calls = || std::mem::take(&mut *origin.requests.lock().unwrap());
        let first = action_logs::path(&repo, key, 0, 0);
        for cursor in 0..9 {
            let partial = cursor < 7;
            let receipt = record(usize::from(cursor == 8), partial);
            let lines = if partial {
                vec![None; 256]
            } else {
                vec![Some(0), None, Some(1)]
            };
            let mut value = json!({
                "part":cursor%8, "exit":if cursor == 7 { Some(2) } else { None },
                "stdout":{"bytes":512, "lines":lines},
                "stderr":{"bytes":0, "lines":[]}
            });
            if cursor == 7 {
                assert_eq!(next()?, Some((0, 7)));
                value["notice"] = json!("timeout");
            }
            let reserve = |value| {
                storage
                    .transaction_sync(|s| Ok(receipt.reserve(&Transaction::alarm(s, now), value)?))
            };
            let request = reserve(value.clone())?;
            storage.sync().await?;
            if cursor == 0 {
                *origin.fail_create_reply.lock().unwrap() = Some(first.clone());
                let _ = request.store(&server, &run, 0).await;
                assert!(origin.fail_create_reply.lock().unwrap().is_none());
                assert!(page(0, now)?.is_none());
                let mut changed = value.clone();
                changed["stdout"]["bytes"] = json!(513);
                assert!(reserve(changed).is_err());
            }
            let retry = reserve(value)?;
            calls();
            let retry = retry.store(&server, &run, 0).await?;
            let cost = calls();
            assert_eq!((cost.puts, cost.lists), (1, 0));
            assert!(cost.gets + cost.heads <= 2 && cost.written_bytes <= 4096);
            if cursor == 8 {
                storage.put_json("actions/v1/permits", &json!([]))?;
                assert!(
                    storage
                        .transaction_sync(|s| Ok(
                            receipt.commit(&Transaction::alarm(s, now), retry)?
                        ))
                        .is_err()
                );
                break;
            }
            storage
                .transaction_sync(|s| Ok(receipt.commit(&Transaction::alarm(s, now), retry)?))?;
        }
        assert_eq!(next()?, Some((1, 0)));
        calls();
        let response = page(7, now)?.unwrap().read(&repo, key).await?;
        assert_eq!(response["annotations"], json!({(diagnostic):7}));
        assert_eq!(response["steps"], json!([[0, 0]]));
        assert_eq!(response["labels"], json!(["Build project"]));
        assert_eq!(response["failures"], json!({"0":[7,2]}));
        assert_eq!(response["step"]["recorded_ms"], now);
        assert_eq!(
            response["step"]["stdout"]["lines"],
            json!(["build ready", "[redacted]", diagnostic])
        );
        assert_eq!(
            response["step"]["stderr"],
            json!({
                "bytes":0, "times_ms":[now],
                "lines":["Error: The step reached its time limit."]
            })
        );
        assert!(page(8, now)?.unwrap().read(&repo, key).await?["step"].is_null());
        let read = calls();
        assert_eq!((read.gets, read.heads, read.lists), (1, 0, 0));
        assert!(read.read_bytes <= 4096);
        let (body, _) = repo.store.get_with_etag_bounded(&first, 4096).await?;
        assert!(!String::from_utf8_lossy(&body).contains("build ready"));
        repo.store
            .put_overwrite(&first, vec![0; body.len()].into())
            .await?;
        assert!(page(0, now)?.unwrap().read(&repo, key).await.is_err());
        storage.transaction_sync(|s| Ok(action_logs::schedule(&Transaction::alarm(s, now))?))?;
        let at = now + 12_000;
        calls();
        let expired = page(0, at)?.unwrap().read(&repo, key).await?;
        assert_eq!(expired["pages"], 8);
        assert_eq!(calls().gets, 0);
        let tick = || {
            storage
                .transaction_sync(|s| Ok(action_logs::cleanup(&Transaction::alarm(s, at), &run)?))
        };
        let delete = async |target| {
            let (done, ack) = tokio::sync::oneshot::channel();
            let result = Delete { key, target, done }.collect(&server).await;
            (result, ack.await)
        };
        // A lost reply in the middle of a batch must leave its cursor
        // uncommitted. The next alarm replays even the already absent pages.
        *origin.fail_delete_reply.lock().unwrap() = Some(action_logs::path(&repo, key, 0, 3));
        let (result, ack) = delete(tick()?.1.unwrap()).await;
        assert!(result.is_err() && ack.is_err());
        let partial = calls();
        assert_eq!((partial.deletes, partial.lists), (4, 0));
        assert_eq!(page(0, at)?.unwrap().read(&repo, key).await?, expired);
        for (start, end) in [(0, 8), (8, 9)] {
            let target = Target::Logs { job: 0, start, end };
            assert_eq!(tick()?, (Some(at + 60_000), Some(target)));
            assert_eq!(tick()?.1, Some(target));
            let (result, ack) = delete(target).await;
            result?;
            ack?;
            storage.transaction_sync(|s| Ok(target.collected(&Transaction::alarm(s, at))?))?;
        }
        let collected = calls();
        assert_eq!((collected.deletes, collected.lists), (9, 0));
        assert_eq!(tick()?, (None, None));
        let purged = page(0, at)?.unwrap().read(&repo, key).await?;
        assert_eq!(purged["purged"], true);
        assert_eq!(expired["sha256"], purged["sha256"]);
        Ok(())
    })
}
