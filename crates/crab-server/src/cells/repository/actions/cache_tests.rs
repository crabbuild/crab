use super::*;
use crate::{
    app,
    cells::action_artifacts,
    server::management::action_sources,
    tests::{auth_state::DelayedAuth, http::Harness},
};
use bytes::Bytes;
use std::{sync::Arc, time::Duration};

fn entry(repository: Uuid, key: &str) -> Entry {
    let mut archive = Artifact::new(0, 1, String::new(), 7, b"payload").unwrap();
    archive.cache = true;
    Entry {
        source: Key {
            repository,
            run: Uuid::now_v7(),
            attempt: 1,
        },
        archive,
        key: key.into(),
        scope: "main".into(),
        epoch: 1,
    }
}

fn query(key: &str) -> Query {
    Query {
        key: key.into(),
        version: "a".repeat(64),
        restore: String::new(),
    }
}

fn matching(ctx: &Transaction<'_>, repo: Uuid) -> Result<()> {
    let first = entry(repo, "linux-1");
    let second = entry(repo, "linux-1");
    assert!(reserve(ctx, &first)?);
    assert!(reserve(ctx, &first)?);
    assert!(reserve(ctx, &second)?);
    let mut request = query("linux-1");
    assert!(find(ctx, "main", &request, 0)?.is_none());
    assert!(publish(ctx, first.source, 1, &[first.archive.id]).is_err());
    assert!(publish(ctx, second.source, 0, &[first.archive.id]).is_err());
    for item in [&second, &first] {
        publish(ctx, item.source, 0, &[item.archive.id])?;
    }
    assert!(find(ctx, "pull", &request, 0)?.is_none());
    assert_eq!(
        find(ctx, "main", &request, 0)?.unwrap().archive.id,
        second.archive.id
    );
    assert!(!reserve(ctx, &entry(repo, "linux-1"))?);
    for key in ["linux-2", "other-1"] {
        let item = entry(repo, key);
        assert!(reserve(ctx, &item)?);
        publish(ctx, item.source, 0, &[item.archive.id])?;
    }
    request.restore = "other-%\nlinux-\nother-".into();
    assert_eq!(find(ctx, "main", &request, 0)?.unwrap().key, "linux-1");
    request.key = "linux-3".into();
    assert_eq!(find(ctx, "main", &request, 0)?.unwrap().key, "linux-2");
    retire(ctx, first.source)?;
    let abandoned = due(ctx)?.unwrap();
    assert_eq!(abandoned.id, first.archive.id);
    assert_eq!(
        find(ctx, "main", &query("linux-1"), 0)?.unwrap().archive.id,
        second.archive.id
    );
    retire(ctx, second.source)?;
    assert!(due(ctx)?.is_none());
    ctx.query(
        "UPDATE actions_cache SET expires=? WHERE id=?",
        &[Integer(ctx.now_ms()), object(second.archive.id)],
    )?;
    rearm(ctx)?;
    assert!(find(ctx, "main", &query("linux-1"), 0)?.is_none());
    assert_eq!(due(ctx)?.unwrap().id, second.archive.id);
    Ok(())
}

fn capacity(ctx: &mut Transaction<'_>, repo: Uuid, bytes: u64) -> Result<()> {
    // Only the first three producers retire. One remains held by a restore.
    let count = MAX_ENTRIES.min(MAX_BYTES / bytes);
    let mut records = Vec::new();
    for i in 0..count {
        let mut item = entry(repo, &format!("deps-{i}"));
        item.archive.bytes = bytes;
        assert!(reserve(ctx, &item)?);
        if i < 3 {
            publish(ctx, item.source, 0, &[item.archive.id])?;
            records.push(item);
        }
    }
    assert!(due(ctx)?.is_none());
    let mut extra = entry(repo, "overflow");
    extra.archive.bytes = bytes;
    assert!(!reserve(ctx, &extra)?);
    // A Cellar transaction has a fixed clock. Age the publications, then
    // touch the older eligible entry to distinguish LRU from upload order.
    ctx.query(
        "UPDATE actions_cache SET accessed=accessed-1 WHERE published IS NOT NULL",
        &[],
    )?;
    assert!(find(ctx, "main", &query("deps-1"), 0)?.is_some());
    let hold = ctx.now_ms() + 600_000;
    assert!(find(ctx, "main", &query("deps-0"), hold)?.is_some());
    for item in &records {
        retire(ctx, item.source)?;
    }
    let selected = due(ctx)?.unwrap();
    assert_eq!(selected.id, records[2].archive.id);
    assert!(find(ctx, "main", &query("deps-2"), 0)?.is_none());
    assert_eq!(due(ctx)?.unwrap().id, records[1].archive.id);
    assert!(due(ctx)?.is_none());
    assert!(!reserve(ctx, &extra)?);
    let stale = Collect {
        epoch: selected.epoch + 1,
        ..selected
    };
    Collect::execute(ctx, stale)?;
    assert!(!reserve(ctx, &extra)?);
    Collect::execute(ctx, selected)?;
    Collect::execute(ctx, selected)?;
    assert!(reserve(ctx, &extra)?);
    assert!(find(ctx, "main", &query("deps-0"), hold)?.is_some());
    Ok(())
}

#[derive(Serialize, Deserialize)]
pub(in crate::cells::repository) enum Exercise {
    Matching(Uuid),
    Capacity(Uuid, u64),
    Abandon(Entry),
    Count,
}

impl Mutation for Exercise {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 65_512;
    type Input = Self;
    type Output = u64;

    fn execute(ctx: &mut Transaction<'_>, input: Self) -> Result<MutationResult<u64>> {
        match input {
            Self::Matching(repo) => matching(ctx, repo)?,
            Self::Capacity(repo, bytes) => capacity(ctx, repo, bytes)?,
            Self::Abandon(item) => {
                assert!(reserve(ctx, &item)?);
                retire(ctx, item.source)?;
            }
            Self::Count => {}
        }
        let rows = ctx.query("SELECT count(*) FROM actions_cache", &[])?.rows;
        Ok(MutationResult::Success(result_u64_from_row(&rows[0], 0)?))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cache_index_preserves_exact_matches_prefix_order_and_first_success() {
    let server = crate::tests::server::fixture().await;
    let repo = server.repositories.values()[0].id;
    let result = server
        .cells()
        .unwrap()
        .command::<Exercise>(
            repo,
            app::mutation_identity().unwrap(),
            Exercise::Matching(repo),
        )
        .await;
    crate::tests::server::close(&server).await;
    assert_eq!(result.unwrap().output, 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn pressure_respects_retirement_read_holds_and_acknowledged_quota() {
    for bytes in [1, 16 << 20] {
        let server = crate::tests::server::fixture().await;
        let repo = server.repositories.values()[0].id;
        let result = server
            .cells()
            .unwrap()
            .command::<Exercise>(
                repo,
                app::mutation_identity().unwrap(),
                Exercise::Capacity(repo, bytes),
            )
            .await;
        crate::tests::server::close(&server).await;
        assert_eq!(result.unwrap().output, MAX_ENTRIES.min(MAX_BYTES / bytes));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_cache_delete_retries_the_same_storage_key_before_releasing_quota() {
    let origin = Arc::new(DelayedAuth::default());
    let mut h =
        Harness::new_with_store(false, false, crab_storage::Store::new(origin.clone())).await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let mut item = entry(repo.id, "lost");
    item.epoch = repo.ownership_epoch;
    let id = item.archive.id;
    let key = item.source;
    let other = Key { attempt: 2, ..key };
    for source in [key, other] {
        item.archive
            .store(&h.server, &repo, source, Bytes::from_static(b"payload"))
            .await
            .unwrap();
    }
    let cell = app::repository_cell(&h.server, &repo).unwrap();
    let command = async |input| {
        cell.client
            .command::<Exercise>(repo.id, app::mutation_identity().unwrap(), input)
            .await
            .unwrap()
            .output
    };
    *origin.fail_delete_reply.lock().unwrap() = Some(action_artifacts::path(&repo, key, id));
    let calls = || std::mem::take(&mut *origin.requests.lock().unwrap());
    calls();
    assert_eq!(command(Exercise::Abandon(item.clone())).await, 1);
    let worker = tokio::spawn(action_sources::run(
        h.server.clone(),
        h.source_work.take().unwrap(),
    ));
    let result = tokio::time::timeout(Duration::from_secs(45), async {
        while origin.requests.lock().unwrap().deletes == 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let charged = command(Exercise::Count).await;
        while command(Exercise::Count).await != 0 {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        charged
    })
    .await;
    let cost = calls();
    item.archive.sealed = true;
    let retained = item.archive.read(&repo, other).await;
    h.server.cancellation.cancel();
    let stopped = worker.await;
    h.close().await;
    stopped.unwrap().unwrap();
    assert_eq!(result.unwrap(), 1);
    assert_eq!(cost.deletes, 2);
    assert_eq!(cost.lists, 0);
    assert_eq!(retained.unwrap(), Bytes::from_static(b"payload"));
}
