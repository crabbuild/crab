use super::*;
use crate::{
    app,
    cells::action_artifacts,
    server::management::action_sources,
    tests::{auth_state::DelayedAuth, git, http::Harness},
};
use axum::http::{Method, StatusCode, header};
use bytes::Bytes;
use serde_json::{Value, json};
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

#[test]
fn a_pull_request_reads_what_pushes_to_its_base_branch_saved() {
    let (id, oid) = (Uuid::now_v7(), "c".repeat(40));
    let run = |reference: &str, origin: Value| -> Run {
        let mut run = json!({
            "key": {"repository": id, "run": id, "attempt": 1},
            "workflow": id, "event": id, "source_transaction": "t",
            "full_name": "team/private", "path": ".github/workflows/ci.yml",
            "reference": reference, "commit": oid, "owner_epoch": 1,
            "plan_digest": "", "queued_ms": 0, "source_expires_ms": 0,
            "queue_deadline_ms": 0, "deadline_ms": 0,
        });
        let run = run.as_object_mut().unwrap();
        run.extend(origin.as_object().unwrap().clone());
        serde_json::from_value(run.clone().into()).unwrap()
    };
    let pull = |base: &str| {
        let origin = json!({"activity": "opened", "number": 1, "version": 1, "base_ref": base,
            "base_oid": oid, "head_ref": "refs/heads/topic", "head_oid": oid});
        run("refs/pull/1/merge", json!({"pull": origin}))
    };
    let main = "refs/heads/main";
    let push = run(main, json!({"push": {"plan": ""}}));
    let query = query("linux-1");
    let saved = query.scope(&push, push.trigger(), main).unwrap();
    for (run, shared) in [
        (push, true),
        (run(main, json!({"schedule":"30 5 * * *"})), true),
        (pull(main), true),
        (pull("refs/heads/next"), false),
        // The inputs of a manual run could change what others read.
        (run(main, json!({})), false),
    ] {
        assert_eq!(query.readable(&run).unwrap() == saved, shared, "{run:?}");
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
    request.key = "other".into();
    assert_eq!(find(ctx, "main", &request, 0)?.unwrap().key, "other-1");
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

fn removal(ctx: &mut Transaction<'_>, repo: Uuid) -> Result<()> {
    let request = query("linux-1");
    let old = entry(repo, "linux-1");
    let remove = |ctx: &mut Transaction<'_>, epoch| {
        let id = old.archive.id;
        caches::Remove::execute(ctx, caches::Remove { epoch, id })
    };
    assert!(matches!(remove(ctx, 1)?, MutationResult::Success(false)));
    assert!(reserve(ctx, &old)?);
    assert!(matches!(remove(ctx, 1)?, MutationResult::Success(false)));
    publish(ctx, old.source, 0, &[old.archive.id])?;
    assert!(find(ctx, "main", &request, ctx.now_ms() + 600_000)?.is_some());
    retire(ctx, old.source)?;
    assert!(matches!(remove(ctx, 2)?, MutationResult::Success(false)));
    assert!(matches!(remove(ctx, 1)?, MutationResult::Success(true)));
    assert!(matches!(remove(ctx, 1)?, MutationResult::Success(false)));
    assert!(find(ctx, "main", &request, 0)?.is_none());
    // The key is free at once, but an active restore keeps its object.
    let new = entry(repo, "linux-1");
    assert!(reserve(ctx, &new)?);
    publish(ctx, new.source, 0, &[new.archive.id])?;
    assert!(due(ctx)?.is_none());
    ctx.query("UPDATE actions_cache SET held=0", &[])?;
    rearm(ctx)?;
    assert_eq!(due(ctx)?.unwrap().id, old.archive.id);
    assert_eq!(
        find(ctx, "main", &request, 0)?.unwrap().archive.id,
        new.archive.id
    );
    Ok(())
}

#[derive(Serialize, Deserialize)]
pub(in crate::cells::repository) enum Exercise {
    Matching(Uuid),
    Capacity(Uuid, u64),
    Removal(Uuid),
    Save(Entry, bool),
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
            Self::Removal(repo) => removal(ctx, repo)?,
            Self::Save(item, published) => {
                assert!(reserve(ctx, &item)?);
                if published {
                    publish(ctx, item.source, 0, &[item.archive.id])?;
                }
            }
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
async fn removal_frees_the_key_and_waits_for_active_restores() {
    let server = crate::tests::server::fixture().await;
    let repo = server.repositories.values()[0].id;
    let result = server
        .cells()
        .unwrap()
        .command::<Exercise>(
            repo,
            app::mutation_identity().unwrap(),
            Exercise::Removal(repo),
        )
        .await;
    crate::tests::server::close(&server).await;
    assert_eq!(result.unwrap().output, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn writers_page_and_remove_caches_that_readers_cannot_see() {
    const ROUTE: &str = "/api/repos/team/private/actions";
    let h = Harness::new(false).await;
    let alice = h.login().await;
    let send = async |method, path: &str, cookie: &str, body| {
        let response = h.write(method, path, cookie, body).await;
        response.error_for_status().unwrap().json::<Value>().await
    };
    let rules = "/api/repos/team/private/settings/branch-protections";
    let body = json!({"expected_version":0,"rules":[]});
    send(Method::PUT, rules, &alice, body).await.unwrap();
    let body = json!({"owner":"team","repository":"private","access":"write"});
    let token = send(Method::POST, "/api/git-token", &alice, body).await;
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    git::success(path, &["init", "--initial-branch=main", "."]).await;
    std::fs::create_dir_all(path.join(".github/workflows")).unwrap();
    let workflow =
        "on: workflow_dispatch\njobs: {ci: {runs-on: ubuntu-latest, steps: [{run: make}]}}\n";
    std::fs::write(path.join(".github/workflows/ci.yml"), workflow).unwrap();
    git::success(path, &["add", "."]).await;
    git::success(path, &["commit", "-m", "ci"]).await;
    let remote = format!("{}/git/team/private.git", h.origin);
    let token = token.unwrap()["token"].as_str().unwrap().to_owned();
    assert!(git::with_http_token(path, &token, &["push", &remote, "main"]).await);
    let commit = git::success(path, &["rev-parse", "HEAD"]).await;
    let body = json!({"submission_id":Uuid::now_v7(),"expected_commit":commit});
    let dispatch = format!("{ROUTE}/workflows/ci.yml/dispatch");
    let accepted = send(Method::POST, &dispatch, &alice, body).await.unwrap();
    let source: Key = serde_json::from_value(accepted["run"]["key"].clone()).unwrap();

    let repo = h.server.repositories.values()[0].clone();
    let cell = app::repository_cell(&h.server, &repo).unwrap();
    let save = async |key, published| {
        let mut item = entry(repo.id, key);
        item.source = source;
        item.epoch = repo.ownership_epoch;
        let id = item.archive.id;
        cell.client
            .command::<Exercise>(
                repo.id,
                app::mutation_identity().unwrap(),
                Exercise::Save(item, published),
            )
            .await
            .unwrap();
        id
    };
    save("npm-1", true).await;
    let second = save("npm-2", true).await;
    save("npm-3", true).await;
    let hidden = save("npm-4", false).await;
    let page = async |query: &str| h.json(&format!("{ROUTE}/caches{query}"), &alice).await;
    let keys = |page: &Value| -> Vec<String> {
        let caches = page["caches"].as_array().unwrap();
        let key = |cache: &Value| cache["key"].as_str().unwrap().to_owned();
        caches.iter().map(key).collect()
    };
    let first = page("?limit=2").await;
    assert_eq!(keys(&first), ["npm-3", "npm-2"]);
    assert_eq!(
        first["caches"][0]["run"],
        json!({"id":source.run,"attempt":1,"path":".github/workflows/ci.yml",
            "event":"workflow_dispatch","reference":"refs/heads/main"})
    );
    let last = page(&format!("?limit=2&before={}", first["next"])).await;
    assert_eq!(keys(&last), ["npm-1"]);
    assert!(last["next"].is_null());
    let remove = async |id: Uuid, cookie: &str| {
        let path = format!("{ROUTE}/caches/{id}");
        h.write(Method::DELETE, &path, cookie, json!({}))
            .await
            .status()
    };
    assert_eq!(remove(hidden, &alice).await, StatusCode::NOT_FOUND);
    assert_eq!(remove(second, &alice).await, StatusCode::NO_CONTENT);
    assert_eq!(remove(second, &alice).await, StatusCode::NOT_FOUND);
    let rest = page("").await;
    assert_eq!(keys(&rest), ["npm-3", "npm-1"]);
    // The quota stays charged until storage confirms the delete.
    assert_eq!(
        rest["usage"],
        json!({"entries":4,"bytes":28,"max_entries":512,"max_bytes":5_368_709_120_u64})
    );

    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let read = h
        .http
        .get(format!("{}{ROUTE}/caches", h.origin))
        .header(header::COOKIE, &bob)
        .send()
        .await
        .unwrap();
    assert_eq!(read.status(), StatusCode::FORBIDDEN);
    assert_eq!(remove(second, &bob).await, StatusCode::FORBIDDEN);
    h.close().await;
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
