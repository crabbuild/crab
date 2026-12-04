use crab_metadata::capsule_protocol::RootSnapshot;
use crab_storage::StoreLayout;
use tokio_util::sync::CancellationToken;

use crate::cmd::history_recovery::{
    HISTORY_SCHEMA_VERSION, HISTORY_UPGRADE_SCHEMA, HistoryUpgradeArgs, HistoryUpgradePayload,
};
use crate::core::error::{CrabError, Result, check_cancelled};
use crate::core::output::{OutputMode, emit_json};
use crate::storage::Store;

pub(super) async fn upgrade(
    store: &Store,
    layout: &StoreLayout<crab_storage::Store>,
    captured: RootSnapshot,
    args: &HistoryUpgradeArgs,
    cancel: &CancellationToken,
) -> Result<HistoryUpgradePayload> {
    // A protected store's native facade does not convey origin-write authority.
    // Never let maintenance bypass its staged publication or captured view.
    if store.storage_scope().is_some() || store.staging_write_prefix().is_some() {
        return Err(CrabError::Configuration {
            key: "repository format upgrade authority".into(),
            origin: "format upgrades require direct unscoped origin authority; ask the repository service operator to perform the offline upgrade".into(),
        });
    }
    check_cancelled(cancel)?;
    let root = if args.apply {
        // Await through cancellation: the shared owner drains readers and its
        // writer fence before returning, including a proved committed root.
        let root = crab_remote::checkpoint::upgrade_repository_format(
            layout,
            super::RESTORE_CHECKPOINT_BYTES,
            cancel,
        )
        .await?;
        if root.record().root().repository_id() != captured.record().root().repository_id() {
            return Err(CrabError::CorruptObject {
                path: layout.capsule_root_path().to_string(),
                reason: "repository identity changed during the offline format upgrade".into(),
            });
        }
        root
    } else {
        captured
    };
    Ok(HistoryUpgradePayload {
        applied: args.apply,
        format: root.record().root().format(),
        target_format: 2,
        repository_id: root.record().root().repository_id().to_owned(),
        root_digest: root.record().digest().to_owned(),
        ref_epoch: root.record().root().ref_epoch().to_owned(),
    })
}

pub(super) fn emit(payload: &HistoryUpgradePayload, mode: OutputMode) -> Result<()> {
    match mode {
        OutputMode::Json | OutputMode::Jsonl => {
            emit_json(HISTORY_UPGRADE_SCHEMA, HISTORY_SCHEMA_VERSION, payload)?;
        }
        OutputMode::Text => {
            let action = if payload.applied {
                "applied"
            } else {
                "preview"
            };
            println!(
                "repository format upgrade {action}: format={} target_format={} repository_id={} root_digest={} ref_epoch={}",
                payload.format,
                payload.target_format,
                payload.repository_id,
                payload.root_digest,
                payload.ref_epoch,
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::StoreLayout as CliStoreLayout;
    use crab_read::capsule_protocol::CapsuleReadLimits;
    use std::{path::Path, sync::Arc};

    async fn fixture() -> (Store, StoreLayout<crab_storage::Store>, RootSnapshot) {
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        let router = CliStoreLayout::new(store.clone(), "legacy-upgrade".into());
        let layout = StoreLayout::with_global_prefix(
            store.as_storage().clone(),
            router.repo_prefix().to_owned(),
            router.global_prefix().to_owned(),
        );
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../crates/crab-metadata/tests/fixtures/capsule-v1/repository");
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
        let root = crab_metadata::capsule_protocol::load_root(&layout)
            .await
            .unwrap();
        (store, layout, root)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn preview_reports_the_authenticated_root_without_changing_it() {
        let (store, layout, root) = fixture().await;
        let expected = HistoryUpgradePayload {
            applied: false,
            format: 1,
            target_format: 2,
            repository_id: root.record().root().repository_id().to_owned(),
            root_digest: root.record().digest().to_owned(),
            ref_epoch: root.record().root().ref_epoch().to_owned(),
        };
        let actual = upgrade(
            &store,
            &layout,
            root,
            &HistoryUpgradeArgs {
                apply: false,
                json: true,
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(actual, expected);
        assert_eq!(
            crab_metadata::capsule_protocol::load_root(&layout)
                .await
                .unwrap()
                .record()
                .digest(),
            expected.root_digest
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn apply_returns_the_exact_upgraded_root_and_retries_without_a_new_epoch() {
        let (store, layout, root) = fixture().await;
        let before = crab_read::capsule_protocol::open_view_from_root(
            &layout,
            root.clone(),
            CapsuleReadLimits {
                max_capsule_bytes: super::super::RESTORE_CHECKPOINT_BYTES,
                max_frontier_bytes: super::super::RESTORE_CHECKPOINT_BYTES,
            },
        )
        .await
        .unwrap();
        let old_epoch = root.record().root().ref_epoch().to_owned();
        let identity = root.record().root().repository_id().to_owned();
        let args = HistoryUpgradeArgs {
            apply: true,
            json: true,
        };
        let receipt = upgrade(&store, &layout, root, &args, &CancellationToken::new())
            .await
            .unwrap();
        let current = crab_metadata::capsule_protocol::load_root(&layout)
            .await
            .unwrap();
        assert_eq!(
            receipt,
            HistoryUpgradePayload {
                applied: true,
                format: 2,
                target_format: 2,
                repository_id: identity,
                root_digest: current.record().digest().to_owned(),
                ref_epoch: current.record().root().ref_epoch().to_owned(),
            }
        );
        assert_ne!(receipt.ref_epoch, old_epoch);
        let after = crab_read::capsule_protocol::open_view_from_root(
            &layout,
            current.clone(),
            CapsuleReadLimits {
                max_capsule_bytes: super::super::RESTORE_CHECKPOINT_BYTES,
                max_frontier_bytes: super::super::RESTORE_CHECKPOINT_BYTES,
            },
        )
        .await
        .unwrap();
        assert_eq!(after.refs(), before.refs());
        let retry = upgrade(&store, &layout, current, &args, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(retry, receipt);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn protected_authority_cannot_preview_or_upgrade_the_origin() {
        let (store, layout, root) = fixture().await;
        let scoped = store
            .clone()
            .with_storage_scope(crab_types::storage::StorageScope {
                repo_prefix: "view".into(),
                global_prefix: "view/.crab".into(),
                source_repo: "source".into(),
                scope_hash: "scope".into(),
            });
        let staged = store.clone().with_staging_writes("staged".into());
        for authority in [scoped, staged] {
            for apply in [false, true] {
                let result = upgrade(
                    &authority,
                    &layout,
                    root.clone(),
                    &HistoryUpgradeArgs { apply, json: true },
                    &CancellationToken::new(),
                )
                .await;
                assert!(matches!(result, Err(CrabError::Configuration { .. })));
                assert!(authority.staged_writes().is_empty());
            }
        }
        assert_eq!(
            crab_metadata::capsule_protocol::load_root(&layout)
                .await
                .unwrap()
                .record()
                .digest(),
            root.record().digest()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cancelled_apply_leaves_the_original_root_authoritative() {
        let (store, layout, root) = fixture().await;
        let cancel = CancellationToken::new();
        cancel.cancel();
        let result = upgrade(
            &store,
            &layout,
            root.clone(),
            &HistoryUpgradeArgs {
                apply: true,
                json: false,
            },
            &cancel,
        )
        .await;
        assert!(matches!(result, Err(CrabError::Cancelled)));
        assert_eq!(
            crab_metadata::capsule_protocol::load_root(&layout)
                .await
                .unwrap()
                .record()
                .digest(),
            root.record().digest()
        );
    }
}
