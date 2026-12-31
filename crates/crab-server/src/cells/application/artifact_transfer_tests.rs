use super::*;
use crate::{
    cells::{
        action_output::{Delete, Target},
        actions::Key,
    },
    tests::{
        auth_state::DelayedAuth,
        http::{Harness, organizations},
    },
};
use std::sync::Arc;
use uuid::Uuid;

fn file(path: &str, bytes: &[u8]) -> File {
    File {
        path: path.into(),
        mode: 0o644,
        size: bytes.len(),
        sha256: format!("{:x}", Sha256::digest(bytes)),
    }
}

#[test]
fn artifact_archive_is_repeatable_and_ranges_reconstruct_every_file() {
    let payload = vec![42; CHUNK_BYTES * 2 + 11];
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
fn browser_trace_archive_preserves_hidden_source_and_enforces_both_limits() {
    let base = "packages/ui/node_modules/.cache/browser-tests";
    let name = format!("{base}/failed/trace.zip");
    let payload = vec![1; MAX_CONTENT];
    let mut files = vec![file(&name, &payload)];
    assert!(selection(&files, base, false).is_err());
    assert_eq!(selection(&files, base, true).unwrap(), MAX_CONTENT);
    files.push(file(&format!("{base}/extra"), b"x"));
    assert!(selection(&files, base, true).is_err());
    files.pop();
    let body = archive(files, base, payload).unwrap();
    assert!(body.len() as u64 <= action_artifacts::MAX_ARCHIVE);
    assert_eq!(offsets(body).unwrap()[0][0], "failed/trace.zip");
    let mut files: Vec<_> = (0..MAX_FILES)
        .map(|n| file(&format!("out/{n}"), b"x"))
        .collect();
    assert_eq!(selection(&files, "out", true).unwrap(), MAX_FILES);
    files.push(file("out/extra", b"x"));
    assert!(selection(&files, "out", true).is_err());
}

#[test]
fn full_cache_offsets_fit_the_verified_side_file_and_archive_budget() {
    let mut files = (0..MAX_FILES)
        .map(|i| file(&format!(".npm/{i:011}"), b"x"))
        .collect::<Vec<_>>();
    assert_eq!(selection(&files, ".npm", true).unwrap(), MAX_FILES);
    files.push(file(".npm/extra", b"x"));
    assert!(selection(&files, ".npm", true).is_err());
    files.pop();
    files[0].mode = 0o751;
    let body = archive(files, ".", vec![b'x'; MAX_FILES]).unwrap();
    assert!(body.len() <= MAX_FILES + CHUNK_BYTES);
    let table = offsets(body).unwrap();
    assert_eq!(table.as_array().unwrap().len(), MAX_FILES);
    assert_eq!(table[0][3], 0o751);
    assert_eq!(table[1][3], 0o644);
    assert!(serde_json::to_vec(&table).unwrap().len() <= READ_BYTES);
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
    let mut unsafe_mode = file("a", b"");
    unsafe_mode.mode = 0o4755;
    assert!(selection(&[unsafe_mode], ".", true).is_err());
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
    let mut borrowed = upload.clone();
    borrowed.source_attempt = Some(key.attempt);
    assert!(borrowed.read(&repo, key).await.is_err());
    assert_eq!(
        borrowed
            .read(&repo, Key { attempt: 2, ..key })
            .await
            .unwrap(),
        body
    );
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
    for repository in [Uuid::now_v7(), repo.id, repo.id] {
        let (done, ack) = tokio::sync::oneshot::channel();
        let result = Delete {
            key: Key { repository, ..key },
            target: Target::Artifact(upload.id),
            done,
        }
        .collect(&h.server)
        .await;
        if repository == repo.id {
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
async fn an_artifact_expires_while_its_repository_is_deleted() {
    let h = Harness::new(false).await;
    let (organization, ..) = organizations::bootstrap(&h).await;
    let alice = h.login().await;
    let repo = organizations::repository(&h, organization, &alice, "library").await;
    let key = Key {
        repository: repo.id,
        run: Uuid::now_v7(),
        attempt: 1,
    };
    let body = Bytes::from_static(b"bundle");
    let mut upload = Artifact::new(0, 0, "bundle".into(), 1, &body).unwrap();
    upload
        .store(&h.server, &repo, key, body.clone())
        .await
        .unwrap();
    upload.sealed = true;
    organizations::delete(&h, &alice, &repo).await;
    assert_eq!(upload.read(&repo, key).await.unwrap(), body);
    let (done, ack) = tokio::sync::oneshot::channel();
    let target = Target::Artifact(upload.id);
    let request = Delete { key, target, done };
    request.collect(&h.server).await.unwrap();
    ack.await.unwrap();
    assert!(upload.read(&repo, key).await.is_err());
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_artifact_delete_waits_for_alarm_redelivery_and_preserves_the_next_attempt() {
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
    let next = Key { attempt: 2, ..key };
    let body = Bytes::from_static(b"bundle");
    let mut upload = Artifact::new(0, 0, "bundle".into(), 1, &body).unwrap();
    for attempt in [key, next] {
        upload
            .store(&h.server, &repo, attempt, body.clone())
            .await
            .unwrap();
    }
    upload.sealed = true;
    let delete = async || {
        let (done, ack) = tokio::sync::oneshot::channel();
        let result = Delete {
            key,
            target: Target::Artifact(upload.id),
            done,
        }
        .collect(&h.server)
        .await;
        (result, ack.await)
    };
    let calls = || std::mem::take(&mut *origin.requests.lock().unwrap());
    *origin.fail_delete_reply.lock().unwrap() = Some(action_artifacts::path(&repo, key, upload.id));
    calls();
    let (result, ack) = delete().await;
    assert!(result.is_err() && ack.is_err());
    assert_eq!(calls().deletes, 1);
    assert!(upload.read(&repo, key).await.is_err());
    let (result, ack) = delete().await;
    result.unwrap();
    ack.unwrap();
    assert_eq!(calls().deletes, 1);
    assert_eq!(upload.read(&repo, next).await.unwrap(), body);
    h.close().await;
}
