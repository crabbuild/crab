use super::*;
use crate::{
    cells::{action_artifacts::Delete, actions::Key},
    tests::{auth_state::DelayedAuth, http::Harness},
};
use std::sync::Arc;
use uuid::Uuid;

fn file(path: &str, bytes: &[u8]) -> File {
    File {
        path: path.into(),
        size: bytes.len(),
        sha256: format!("{:x}", Sha256::digest(bytes)),
    }
}

#[test]
fn artifact_archive_is_repeatable_and_ranges_reconstruct_every_file() {
    let payload = vec![42; PACK_CHUNK_BYTES * 2 + 11];
    let build = || {
        let files = vec![file("dist/a", &[]), file("dist/sub/b", &payload)];
        assert_eq!(selection(&files, "dist", false).unwrap(), payload.len());
        archive(files, "dist", payload.clone()).unwrap()
    };
    let body = build();
    assert_eq!(body, build());
    let files = offsets(body.clone()).unwrap();
    assert_eq!(files[0][0], "a");
    assert_eq!(files[0][2], 0);
    assert_eq!(files[1][0], "sub/b");
    let start = files[1][1].as_u64().unwrap() as usize;
    assert_eq!(&body[start..start + payload.len()], payload);
    let single = archive(vec![file("dist/sub/b", &payload)], "dist/sub/b", payload).unwrap();
    assert_eq!(offsets(single).unwrap()[0][0], "b");
}

#[test]
fn artifact_archive_rejects_invalid_inventory_and_changed_files() {
    for name in [
        "dist/../bad",
        "dist/.private",
        "elsewhere",
        "dist/a\\b",
        "dist/.git/HEAD",
        "dist//file",
        "dist/./file",
    ] {
        assert!(
            selection(&[file(name, b"")], "dist", false).is_err(),
            "{name}"
        );
    }
    assert!(selection(&[file("dist/.private", b"")], "dist", true).is_ok());
    assert!(selection(&[file("a", b""), file("A", b"")], ".", true).is_err());
    let mut large = file("a", b"");
    large.size = MAX_CONTENT + 1;
    assert!(selection(&[large], ".", false).is_err());
    assert!(archive(vec![file("a", b"first")], ".", b"other".to_vec()).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn artifact_storage_is_immutable_scoped_verified_and_collected_by_exact_key() {
    let origin = Arc::new(DelayedAuth::default());
    let h = Harness::new_with_store(false, false, crab_storage::Store::new(origin.clone())).await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let key = Key {
        repository: repo.id,
        run: Uuid::now_v7(),
        attempt: 1,
    };
    let calls = || std::mem::take(&mut *origin.requests.lock().unwrap());
    let body = archive(vec![file("a", b"first")], ".", b"first".to_vec()).unwrap();
    let mut upload = Artifact::new(0, 0, "bundle".into(), 1, &body).unwrap();
    calls();
    upload
        .store(&h.server, &repo, key, body.clone())
        .await
        .unwrap();
    let created = calls();
    eprintln!("artifact create {created:?}");
    assert_eq!(created.puts, 1);
    assert_eq!(created.lists, 0);
    assert!(created.gets + created.heads <= 2);
    assert!(upload.read(&repo, key).await.is_err());
    upload
        .store(&h.server, &repo, key, body.clone())
        .await
        .unwrap();
    assert!(
        upload
            .store(&h.server, &repo, key, Bytes::from_static(b"changed"))
            .await
            .is_err()
    );
    upload.sealed = true;
    assert!(upload.read(&repo, Key { attempt: 2, ..key }).await.is_err());
    let mut bad = upload.clone();
    bad.sha256 = "0".repeat(64);
    assert!(bad.read(&repo, key).await.is_err());
    bad.expires_ms = 1;
    calls();
    assert!(bad.read(&repo, key).await.is_err());
    assert_eq!(upload.read(&repo, key).await.unwrap(), body);
    let reads = calls();
    eprintln!("artifact read {reads:?}");
    assert_eq!(reads.gets, 1);
    assert_eq!(reads.heads + reads.lists, 0);
    assert_eq!(reads.read_bytes, body.len() as u64);
    for epoch in [
        repo.ownership_epoch + 1,
        repo.ownership_epoch,
        repo.ownership_epoch,
    ] {
        let (done, ack) = tokio::sync::oneshot::channel();
        let result = Delete {
            key,
            id: upload.id,
            epoch,
            done,
        }
        .collect(&h.server)
        .await;
        if epoch == repo.ownership_epoch {
            result.unwrap();
            ack.await.unwrap();
        } else {
            assert!(result.is_err());
            assert!(ack.await.is_err());
            assert_eq!(upload.read(&repo, key).await.unwrap(), body);
        }
    }
    let deletes = calls();
    assert_eq!(deletes.deletes, 2);
    assert_eq!(deletes.lists, 0);
    assert!(upload.read(&repo, key).await.is_err());
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn artifact_alarm_retries_the_same_key_and_preserves_log_expiry() {
    use crate::cells::{application, runtime};
    use cellar::sdk::{Cell, HandlerFuture, Invocation, Output, Registry, ShutdownMode};

    // Run against real Cellar storage, advancing only the transaction clock.
    // Roll back the fixture before forwarding the original initialization.
    struct Probe(Arc<dyn Cell>);
    impl Cell for Probe {
        fn invoke(self: Arc<Self>, context: Context, event: Invocation) -> HandlerFuture<Output> {
            Box::pin(async move {
                let storage = context.storage()?;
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
                self.0.clone().invoke(context, event).await
            })
        }
    }
    let app = application::compiled(None).unwrap();
    let router = app.clone();
    let mut registry = Registry::new(move |ctx, event| router.clone().invoke(ctx, event));
    for &(_, class) in runtime::CELL_BINDINGS {
        let app = app.clone();
        registry = registry
            .cell(class, move |ctx, id| {
                Ok(Arc::new(Probe(app.create_cell(ctx, id)?)))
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
