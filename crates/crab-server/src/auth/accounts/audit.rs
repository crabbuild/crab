use super::*;
use crate::{
    app,
    cells::{Address, directory::security_audit},
};
use futures_util::StreamExt;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Preparation {
    Missing,
    Preparing,
    Ready,
}
#[derive(Default, Serialize)]
pub(crate) struct ReconcileProgress {
    pub(crate) attempted: u32,
    pub(crate) acknowledged: u32,
    pub(crate) failed: u32,
    pub(crate) sweep_complete: bool,
}
#[derive(Default)]
pub(crate) struct AccountAuditScan {
    objects: Option<crab_storage::StorageObjectStream>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Legacy {
    revision: u64,
    suspended: bool,
    #[serde(default)]
    managed: Option<Managed>,
}

impl Authentication {
    fn preparation_path(&self) -> ObjectPath {
        ObjectPath::from(format!("{}/security-audit/accounts-v2", self.state.prefix))
    }
    pub(crate) async fn account_audit_preparation(&self) -> Result<Preparation, AuthError> {
        match self
            .state
            .store
            .get_with_etag_bounded(&self.preparation_path(), 1024)
            .await
        {
            Ok((body, _)) => Ok(serde_json::from_slice(&body)?),
            Err(StorageError::NotFound { .. }) => Ok(Preparation::Missing),
            Err(error) => Err(error.into()),
        }
    }
    pub(crate) async fn prepare_account_audit(&self) -> Result<Preparation, AuthError> {
        let path = self.preparation_path();
        let status = self.account_audit_preparation().await?;
        if status == Preparation::Ready {
            return Ok(status);
        }
        if status == Preparation::Missing {
            match self
                .state
                .store
                .create_strict(
                    &path,
                    Bytes::from(serde_json::to_vec(&Preparation::Preparing)?),
                )
                .await
            {
                Ok(_) | Err(StorageError::StateConflict { .. }) => (),
                Err(error) => return Err(error.into()),
            }
        }
        let (_, checkpoint) = self.state.store.get_with_etag_bounded(&path, 1024).await?;
        let mut scan = self
            .state
            .account_audit_preparation_scan
            .try_lock()
            .map_err(|_| AuthError::Busy)?;
        let objects = scan.objects.get_or_insert_with(|| {
            self.state
                .store
                .list_stream(&ObjectPath::from(self.state.account_prefix.clone()))
        });
        // Limit examined records, including already-converted ones. Eight bounded
        // GETs read at most 512 KiB per frame, independent of prefix lifetime size.
        for _ in 0..8 {
            let Some(meta) = objects.next().await else {
                scan.objects = None;
                self.state
                    .store
                    .update(
                        &path,
                        Bytes::from(serde_json::to_vec(&Preparation::Ready)?),
                        checkpoint,
                    )
                    .await?;
                return Ok(Preparation::Ready);
            };
            let outcome = async {
                let meta = meta?;
                let (body, etag) = self
                    .state
                    .store
                    .get_with_etag_bounded(&meta.location, MAX_ACCOUNT_BYTES as u64)
                    .await?;
                let value: serde_json::Value = serde_json::from_slice(&body)?;
                if value.get("format").is_some() {
                    let record: AccountRecord = serde_json::from_slice(&body)?;
                    record.validate()?;
                    if record.target.as_ref().is_some_and(|target| {
                        self.state.account_path(&target.issuer, &target.subject) != meta.location
                    }) {
                        return Err(AuthError::Invalid);
                    }
                    return Ok(());
                }
                if body.len() > 1024 {
                    return Err(AuthError::Invalid);
                }
                let old: Legacy = serde_json::from_slice(&body)?;
                // Only explicit preparation reads legacy bodies. Opaque keys do
                // not prove an identity or justify synthetic historical events.
                let record = AccountRecord {
                    revision: old.revision,
                    suspended: old.suspended,
                    managed: old.managed,
                    ..AccountRecord::default()
                };
                self.state
                    .write_record(&meta.location, &record, Some(etag))
                    .await
            }
            .await;
            if let Err(error) = outcome {
                // A consumed but unconverted object must be revisited before EOF
                // can certify readiness, including after a failed conditional PUT.
                scan.objects = None;
                return Err(error);
            }
        }
        Ok(Preparation::Preparing)
    }
    pub(crate) async fn account_audit_pending(&self, subject: &str) -> Result<usize, AuthError> {
        validate_subject(subject)?;
        let (record, _) = self
            .state
            .read_record(&self.state.account_path(self.issuer(), subject))
            .await?;
        Ok(record.outbox.len())
    }
    pub(crate) async fn reconcile_account_audit(
        &self,
        cells: &crate::cells::CellClient,
    ) -> Result<ReconcileProgress, AuthError> {
        let mut scan = self
            .state
            .account_audit_scan
            .try_lock()
            .map_err(|_| AuthError::Busy)?;
        let objects = scan.objects.get_or_insert_with(|| {
            self.state
                .store
                .list_stream(&ObjectPath::from(self.state.account_prefix.clone()))
        });
        let mut progress = ReconcileProgress::default();
        // Keep the provider stream between frames, not a guessed lexicographic
        // key cursor. Failed objects cannot monopolize the next frame.
        for _ in 0..8 {
            let Some(meta) = objects.next().await else {
                scan.objects = None;
                progress.sweep_complete = true;
                break;
            };
            let meta = match meta {
                Ok(meta) => meta,
                Err(error) => {
                    scan.objects = None;
                    return Err(error.into());
                }
            };
            let outcome = async {
                let (record, _) = self.state.read_record(&meta.location).await?;
                let Some(target) = record.target.as_ref() else {
                    return Ok::<_, AuthError>(false);
                };
                let Some(pending) = record.outbox.first() else {
                    return Ok(false);
                };
                let ack = app::command_output(
                    cells
                        .command::<security_audit::Append>(
                            Address::Directory,
                            app::mutation_identity()
                                .map_err(|e| AuthError::Authority(Box::new(e)))?,
                            security_audit::AppendInput {
                                event: pending.event(target),
                                digest: pending.digest,
                            },
                        )
                        .await,
                )
                .map_err(|e| AuthError::Authority(Box::new(e)))?;
                if ack.id != pending.delta.id || ack.digest != pending.digest {
                    return Err(AuthError::Invalid);
                }
                self.state
                    .acknowledge_account_event(&meta.location, &ack)
                    .await?;
                Ok(true)
            }
            .await;
            progress.attempted += 1;
            match outcome {
                Ok(true) => progress.acknowledged += 1,
                Ok(false) => (),
                Err(error) => {
                    // Display stays redacted; the exact source key identifies a
                    // permanently malformed record without logging its payload.
                    tracing::warn!(error = %error, record = %meta.location, "account security event delivery will retry");
                    progress.failed += 1;
                }
            }
        }
        Ok(progress)
    }
}

#[cfg(test)]
mod tests;

impl AuthState {
    async fn acknowledge_account_event(
        &self,
        path: &ObjectPath,
        ack: &security_audit::Ack,
    ) -> Result<(), AuthError> {
        if ack.sequence == 0 {
            return Err(AuthError::Invalid);
        }
        for _ in 0..8 {
            let (mut current, etag) = self.read_record(path).await?;
            let Some(index) = current
                .outbox
                .iter()
                .position(|v| v.delta.id == ack.id && v.digest == ack.digest)
            else {
                if current.outbox.iter().any(|v| v.delta.id == ack.id) {
                    return Err(AuthError::Invalid);
                }
                return Ok(());
            };
            current.outbox.remove(index);
            match self.write_record(path, &current, etag).await {
                Ok(()) => return Ok(()),
                Err(AuthError::AccountChanged) => continue,
                Err(error) => return Err(error),
            }
        }
        Err(AuthError::AccountChanged)
    }
}
