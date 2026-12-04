#![cfg(feature = "publication")]

use crab_read::capsule_protocol::{CapsuleReadLimits, CapsuleRepositoryView};
use crab_storage::{Store, StoreLayout};
use std::{path::Path, sync::Arc};
use tokio_util::sync::CancellationToken;

const LIMIT: u64 = 8 * 1024 * 1024;
const LIMITS: CapsuleReadLimits = CapsuleReadLimits {
    max_capsule_bytes: LIMIT,
    max_frontier_bytes: LIMIT,
};

async fn fixture() -> StoreLayout<Store> {
    let layout = StoreLayout::new(
        Store::new(Arc::new(object_store::memory::InMemory::new())),
        "legacy-format-upgrade".into(),
    );
    let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../crab-metadata/tests/fixtures/capsule-v1/repository");
    let mut pending = vec![directory.clone()];
    while let Some(path) = pending.pop() {
        for entry in std::fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                pending.push(entry.path());
                continue;
            }
            let path = entry.path();
            let relative = path.strip_prefix(&directory).unwrap().to_str().unwrap();
            layout
                .store()
                .put_overwrite(
                    &layout.repo_path(relative),
                    std::fs::read(path).unwrap().into(),
                )
                .await
                .unwrap();
        }
    }
    layout
}

async fn view(layout: &StoreLayout<Store>) -> CapsuleRepositoryView {
    let root = crab_write::capsule_protocol::open_root(layout)
        .await
        .unwrap();
    crab_read::capsule_protocol::open_view_from_root(layout, root, LIMITS)
        .await
        .unwrap()
}

async fn readme(layout: &StoreLayout<Store>, view: &CapsuleRepositoryView) -> Vec<u8> {
    let runtime = Arc::new(crab_remote_git::RemoteGitRuntime::default());
    let cancel = CancellationToken::new();
    let repository = view
        .git_repository_from_store(
            layout.clone(),
            crab_remote_git::RepositoryIdentity::new("test", "format-upgrade", 1).unwrap(),
            runtime.clone(),
            crab_remote_git::RepositoryOptions::default(),
            LIMIT,
            &cancel,
            None,
        )
        .await
        .unwrap();
    let operation = repository
        .operation(crab_remote_git::OperationKind::Content, &cancel)
        .await
        .unwrap();
    let result = async {
        let snapshot = repository
            .snapshot(&crab_remote_git::Revision::parse("main")?, &operation)
            .await?;
        snapshot
            .read_blob(
                &crab_remote_git::GitPath::new(b"README".to_vec())?,
                &operation,
            )
            .await
    }
    .await;
    let blob = operation.finish(result).await.unwrap();
    runtime.shutdown().await;
    blob.bytes.to_vec()
}

#[tokio::test(flavor = "multi_thread")]
async fn born_repository_upgrade_preserves_exact_refs_visibility_and_git_bytes() {
    let layout = fixture().await;
    let before = view(&layout).await;
    let original = readme(&layout, &before).await;
    assert_eq!(original, b"legacy repository bytes\n");
    let upgraded = crab_remote::checkpoint::upgrade_repository_format(
        &layout,
        LIMIT,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(upgraded.record().root().format(), 2);
    assert_ne!(
        upgraded.record().root().ref_epoch(),
        before.root().root().ref_epoch()
    );
    let after = view(&layout).await;
    assert_eq!(after.refs(), before.refs());
    assert_eq!(
        after.git_visibility_index().await.unwrap().ref_closures(),
        before.git_visibility_index().await.unwrap().ref_closures()
    );
    assert_eq!(readme(&layout, &after).await, original);
    let retry = crab_remote::checkpoint::upgrade_repository_format(
        &layout,
        LIMIT,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(retry.record().digest(), upgraded.record().digest());
}

#[tokio::test(flavor = "multi_thread")]
async fn upgraded_repository_ignores_a_late_v1_ref_head_write() {
    let layout = fixture().await;
    let before = view(&layout).await;
    let ref_key = crab_metadata::capsule_protocol::capsule_ref_name_key("refs/heads/main");
    let path = layout.capsule_ref_head_path(&ref_key);
    let stale = layout.store().get_with_etag(&path).await.unwrap().0;
    crab_remote::checkpoint::upgrade_repository_format(&layout, LIMIT, &CancellationToken::new())
        .await
        .unwrap();
    // A paused v1 process can still CAS the retired head key. Its epoch cannot
    // authorize that state in the upgraded root, even if the write arrives late.
    let old_tip = &before.refs()["refs/heads/main"];
    let old_field = format!("\"oid\":\"{old_tip}\"");
    let stale = std::str::from_utf8(&stale)
        .unwrap()
        .replace(&old_field, &format!("\"oid\":\"{}\"", "f".repeat(40)));
    layout
        .store()
        .put_overwrite(&path, stale.into_bytes().into())
        .await
        .unwrap();
    let after = view(&layout).await;
    assert_eq!(after.refs(), before.refs());
    assert_eq!(readme(&layout, &after).await, b"legacy repository bytes\n");
}
