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
    let current = captured.record().root();
    if args.linked_refs {
        current.require_current_format()?;
    }
    let target_format = if args.linked_refs {
        3
    } else {
        current.format().max(2)
    };
    let root = if args.apply {
        // Await through cancellation: the shared owner drains readers and its
        // writer fence before returning, including a proved committed root.
        let limit = super::RESTORE_CHECKPOINT_BYTES;
        let root = if args.linked_refs {
            Box::pin(crab_remote::checkpoint::upgrade_linked_refs(
                layout, limit, cancel,
            ))
            .await?
        } else {
            Box::pin(crab_remote::checkpoint::upgrade_repository_format(
                layout, limit, cancel,
            ))
            .await?
        };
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
        target_format,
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
#[path = "format_upgrade_tests.rs"]
mod tests;
