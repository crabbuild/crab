use super::*;
use crate::{
    actions::plan::MAX_STEPS,
    cells::{
        action_artifacts::{self, Artifact},
        action_logs::{self, Page, Record, Visible},
        action_output::{Delete, Target},
        actions::{Key, Run},
        runtime, unix_now_ms,
    },
    tests::{auth_state::DelayedAuth, http::Harness},
};
use cellule::sdk::ShutdownMode;
use serde_json::json;

type Check = Arc<dyn Fn(Storage) -> HandlerFuture<()> + Send + Sync>;

pub(in crate::cells) async fn with_storage(check: Check) {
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
        schedule: None,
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

// Store a run of this repository whose only job holds its permit.
fn dispatched(
    storage: &Storage,
    repo: &crate::repository::Repository,
    now: i64,
) -> crate::cells::Result<Run> {
    storage
        .transaction_sync(|s| {
            let mut run = granted(s, now)?;
            run.key.repository = repo.id;
            run.owner_epoch = repo.ownership_epoch;
            Transaction::alarm(s, now).put_document(actions::STATE, &run)?;
            Ok(run)
        })
        .map_err(Error::sdk)
}

fn read_page(
    storage: &Storage,
    run: &Run,
    cursor: usize,
    at: i64,
) -> crate::cells::Result<Option<action_logs::Receipt>> {
    storage
        .transaction_sync(|s| {
            let page = Page {
                run: run.clone(),
                job: "ci[0]".into(),
                cursor,
            };
            Ok(Page::execute(&mut Transaction::alarm(s, at), page)?)
        })
        .map_err(Error::sdk)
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
        let now = unix_now_ms()?;
        let run = dispatched(&storage, &repo, now)?;
        let key = run.key;
        let diagnostic = "::error file=src/lib.rs,line=12,col=4::Invalid field";
        let visible = Visible::Lines(vec![
            "build ready".to_owned(),
            diagnostic.to_owned(),
            "::error file=hidden,line=3::Unobserved".to_owned(),
        ]);
        let record = |index, partial| Record {
            run: &run,
            job: 0,
            index,
            label: Some("Build project"),
            visible: &visible,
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
        let page = |cursor, at| read_page(&storage, &run, cursor, at);
        let calls = || std::mem::take(&mut *origin.requests.lock().unwrap());
        let first = action_logs::path(&repo, key, 0, 0);
        for cursor in 0..9 {
            let partial = cursor < 7;
            let receipt = record(usize::from(cursor == 8), partial);
            // The number of an approved line, or none for any other.
            let lines = if partial {
                vec![None; 256]
            } else {
                vec![Some(0), None, Some(1)]
            };
            let times = vec![now; lines.len()];
            let mut value = json!({
                "part":cursor%8, "exit":if cursor == 7 { Some(2) } else { None },
                "stdout":{"bytes":512, "lines":lines, "times_ms":times},
                "stderr":{"bytes":0, "lines":[], "times_ms":[]}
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
            assert!(cost.gets + cost.heads <= 2 && cost.written_bytes <= 6 * 1024);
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
        let (body, _) = repo.store.get_with_etag_bounded(&first, 6 * 1024).await?;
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

#[tokio::test(flavor = "multi_thread")]
async fn readers_follow_a_page_before_it_is_complete() {
    let h = Harness::new(false).await;
    let server = h.server.clone();
    with_storage(Arc::new(move |storage| {
        let server = server.clone();
        check_open_page(storage, server)
    }))
    .await;
    h.close().await;
}

fn check_open_page(storage: Storage, server: Arc<crate::server::Server>) -> HandlerFuture<()> {
    Box::pin(async move {
        let repo = server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        let now = unix_now_ms()?;
        let run = dispatched(&storage, &repo, now)?;
        let visible = Visible::Text;
        let record = |index, partial| Record {
            run: &run,
            job: 0,
            index,
            label: Some("Build"),
            visible: &visible,
            partial,
            seal: false,
            error: None,
        };
        let page = |part, exit: Option<u8>, lines: &[&str]| {
            let bytes = lines.iter().map(|line| line.len() + 1).sum::<usize>();
            json!({
                "part":part, "exit":exit,
                "stdout":{"bytes":bytes, "lines":lines, "times_ms":vec![now; lines.len()]},
                "stderr":{"bytes":0, "lines":[], "times_ms":[]}
            })
        };
        let append = |index, value| {
            storage.transaction_sync(|s| {
                Ok(record(index, true).append(&Transaction::alarm(s, now), value)?)
            })
        };
        let read = async |cursor| match read_page(&storage, &run, cursor, now)? {
            Some(receipt) => receipt.read(&repo, run.key).await.map(Some),
            None => Ok(None),
        };
        assert!(read(0).await?.is_none());
        append(0, page(0, None, &["compiling"]))?;
        append(0, page(0, None, &["linking"]))?;
        // A viewer that knows only complete pages waits for this one.
        let live = read(0).await?.unwrap();
        assert!(live["step"].is_null() && live["next"] == 0 && live["eof"] == false);
        assert_eq!(live["open"]["label"], "Build");
        assert_eq!(live["open"]["stdout"]["bytes"], 18);
        assert_eq!(
            live["open"]["stdout"]["lines"],
            json!(["compiling", "linking"])
        );
        // Lines of another page, or a result, need the complete page first.
        assert!(append(0, page(1, None, &["early"])).is_err());
        assert!(append(1, page(0, None, &["early"])).is_err());
        assert!(append(0, page(0, Some(0), &["ended"])).is_err());
        assert!(append(0, page(0, None, &["\u{1b}[31m"])).is_err());
        // The complete page has each line once, also if its delivery repeats.
        for _ in 0..2 {
            let last = page(0, Some(0), &["finished"]);
            let request = storage.transaction_sync(|s| {
                Ok(record(0, false).reserve(&Transaction::alarm(s, now), last)?)
            })?;
            let stored = request.store(&server, &run, 0).await?;
            storage.transaction_sync(|s| {
                Ok(record(0, false).commit(&Transaction::alarm(s, now), stored)?)
            })?;
        }
        let stored = read(0).await?.unwrap();
        assert!(stored["open"].is_null());
        assert_eq!(
            stored["step"]["stdout"]["lines"],
            json!(["compiling", "linking", "finished"])
        );
        assert!(read(1).await?.unwrap()["open"].is_null());
        append(1, page(0, None, &["next step"]))?;
        assert_eq!(read(1).await?.unwrap()["open"]["index"], 1);
        // A run can end before the page is complete. The lines stay readable
        // until the log expires, and leave nothing behind.
        storage.transaction_sync(|s| Ok(action_logs::schedule(&Transaction::alarm(s, now))?))?;
        let open = read(1).await?.unwrap();
        assert_eq!(open["open"]["stdout"]["lines"], json!(["next step"]));
        let at = now + 12_000;
        let expired = read_page(&storage, &run, 1, at)?.unwrap();
        assert_eq!(expired.read(&repo, run.key).await?["expired"], true);
        let leftovers = storage.transaction_sync(|s| {
            let ctx = Transaction::alarm(s, at);
            // A checkpoint can exceed the limit of a document.
            s.put_json(
                "actions/v1/command/a",
                &json!("a".repeat(MAX_DOCUMENT_BYTES)),
            )?;
            let (_, target) = action_logs::cleanup(&ctx, &run)?;
            target.unwrap().collected(&ctx)?;
            assert_eq!(action_logs::cleanup(&ctx, &run)?, (None, None));
            Ok(["actions/v1/command/", "actions/v1/log"]
                .map(|prefix| ctx.documents_after::<Value>(prefix, None, 8).unwrap().len()))
        })?;
        // The expiry and the receipt of the expired log.
        assert_eq!(leftovers, [0, 2]);
        Ok(())
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_log_has_a_page_for_every_step_of_the_longest_job() {
    let h = Harness::new(false).await;
    let server = h.server.clone();
    with_storage(Arc::new(move |storage| {
        let server = server.clone();
        check_long_job(storage, server)
    }))
    .await;
    h.close().await;
}

fn check_long_job(storage: Storage, server: Arc<crate::server::Server>) -> HandlerFuture<()> {
    Box::pin(async move {
        let repo = server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
        let now = unix_now_ms()?;
        let run = dispatched(&storage, &repo, now)?;
        let last = MAX_STEPS - 1;
        for index in 0..=last {
            let record = Record {
                run: &run,
                job: 0,
                index,
                label: None,
                visible: &Visible::Text,
                partial: false,
                seal: index == last,
                error: None,
            };
            let none = json!({"bytes":0, "lines":[], "times_ms":[]});
            let page = json!({"part":0, "exit":0, "stdout":none, "stderr":none});
            let request = storage
                .transaction_sync(|s| Ok(record.reserve(&Transaction::alarm(s, now), page)?))?;
            let stored = request.store(&server, &run, 0).await?;
            storage
                .transaction_sync(|s| Ok(record.commit(&Transaction::alarm(s, now), stored)?))?;
        }
        let page = read_page(&storage, &run, last, now)?.unwrap();
        let page = page.read(&repo, run.key).await?;
        assert_eq!(page["step"]["index"], last);
        assert_eq!(page["complete"], true);
        Ok(())
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_log_without_a_complete_page_expires() {
    with_storage(Arc::new(|storage| {
        Box::pin(async move {
            storage.transaction_sync(|s| {
                let now = unix_now_ms()?;
                let run = granted(s, now)?;
                let ctx = Transaction::alarm(s, now);
                let line = json!({"bytes":2, "lines":[null], "times_ms":[now]});
                let none = json!({"bytes":0, "lines":[], "times_ms":[]});
                let record = Record {
                    run: &run,
                    job: 0,
                    index: 0,
                    label: None,
                    visible: &Visible::Lines(vec![]),
                    partial: true,
                    seal: false,
                    error: None,
                };
                let lines = json!({"part":0, "exit":null, "stdout":line, "stderr":none});
                record.append(&ctx, lines)?;
                action_logs::schedule(&ctx)?;
                let late = Transaction::alarm(s, now + 12_000);
                let soon = (Some(now + 12_000), None);
                assert_eq!(action_logs::cleanup(&late, &run)?, soon);
                assert_eq!(action_logs::cleanup(&late, &run)?, (None, None));
                s.rollback()?;
                Ok(())
            })?;
            Ok(())
        })
    }))
    .await;
}
