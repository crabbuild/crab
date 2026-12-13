use super::*;
use crate::{
    app,
    cells::{Address, CellClient},
};
use futures_util::StreamExt;

#[derive(Default)]
pub(in crate::auth) struct Scan {
    objects: Option<crab_storage::StorageObjectStream>,
}

impl Authentication {
    pub(in crate::auth) async fn reconcile_credentials(
        &self,
        cells: &CellClient,
        family: Family,
        scan: &mut Scan,
        maximum: usize,
    ) -> Result<super::super::accounts::audit::ReconcileProgress, AuthError> {
        let mut progress = super::super::accounts::audit::ReconcileProgress::default();
        // Migration admissions must remain untouched before explicit preparation
        // completes. Delivery of existing sources needs no derivation key.
        match self
            .state
            .store
            .get_with_etag_bounded(&self.credential_preparation_path(), 1024)
            .await
        {
            Ok((body, _)) => {
                let record: super::preparation::PreparationRecord = serde_json::from_slice(&body)?;
                if record.format != 2
                    || record.state != super::super::accounts::audit::Preparation::Ready
                {
                    progress.sweep_complete = true;
                    return Ok(progress);
                }
            }
            Err(StorageError::NotFound { .. }) => {
                progress.sweep_complete = true;
                return Ok(progress);
            }
            Err(error) => return Err(error.into()),
        }
        let objects = scan.objects.get_or_insert_with(|| {
            self.state
                .store
                .list_stream(&self.state.primary_prefix(family))
        });
        for _ in 0..maximum {
            let Some(meta) = objects.next().await else {
                scan.objects = None;
                progress.sweep_complete = true;
                break;
            };
            let result = async {
                let meta = meta?;
                let id = meta
                    .location
                    .filename()
                    .and_then(|name| name.strip_suffix(".json"))
                    .and_then(|id| Uuid::parse_str(id).ok())
                    .ok_or(AuthError::CredentialIntegrity)?;
                if self.state.primary_path(family, id) != meta.location {
                    return Err(AuthError::CredentialIntegrity);
                }
                let (mut primary, _) = self
                    .state
                    .primary(family, id)
                    .await?
                    .ok_or(AuthError::CredentialIntegrity)?;
                if matches!(
                    primary.phase,
                    CredentialRequestState::Active | CredentialRequestState::Pending
                ) {
                    let reason = self.state.credential_retirement_reason(&primary).await?;
                    if let Some(reason) = reason {
                        self.state
                            .revoke_credential(
                                &primary.target,
                                family,
                                id,
                                Initiator::CredentialMaintenance,
                                reason,
                            )
                            .await?;
                        primary = self
                            .state
                            .primary(family, id)
                            .await?
                            .ok_or(AuthError::CredentialIntegrity)?
                            .0;
                    }
                }
                if let Some(pending) = primary.outbox.first() {
                    let ack = app::command_output(
                        cells
                            .command::<audit::Append>(
                                Address::Directory,
                                app::mutation_identity()
                                    .map_err(|error| AuthError::Authority(Box::new(error)))?,
                                audit::AppendInput {
                                    event: primary.event(pending.delta.clone()),
                                    digest: pending.digest,
                                },
                            )
                            .await,
                    )
                    .map_err(|error| AuthError::Authority(Box::new(error)))?;
                    self.state.ack_credential(family, id, &ack).await?;
                    return Ok(true);
                }
                self.state.cleanup_credential(family, id).await?;
                Ok::<_, AuthError>(false)
            }
            .await;
            progress.attempted += 1;
            match result {
                Ok(true) => progress.acknowledged += 1,
                Ok(false) => (),
                Err(error) => {
                    progress.failed += 1;
                    tracing::warn!(error = %error, "credential security event delivery will retry");
                }
            }
        }
        Ok(progress)
    }
}

impl AuthState {
    pub(super) async fn ack_credential(
        &self,
        family: Family,
        id: Uuid,
        ack: &audit::Ack,
    ) -> Result<(), AuthError> {
        if ack.sequence == 0 {
            return Err(AuthError::CredentialIntegrity);
        }
        for _ in 0..super::super::STATE_CAS_ATTEMPTS {
            let (mut primary, checkpoint) = self
                .primary(family, id)
                .await?
                .ok_or(AuthError::CredentialIntegrity)?;
            let Some(index) = primary
                .outbox
                .iter()
                .position(|event| event.delta.id == ack.id)
            else {
                return Ok(());
            };
            if primary.outbox[index].digest != ack.digest {
                return Err(AuthError::CredentialIntegrity);
            }
            primary.outbox.remove(index);
            match self
                .store
                .update(&self.primary_path(family, id), primary.bytes()?, checkpoint)
                .await
            {
                Ok(_) => return Ok(()),
                Err(StorageError::StateConflict { .. }) => (),
                Err(error) => return Err(error.into()),
            }
        }
        Err(AuthError::CredentialConflict)
    }

    pub(super) async fn cleanup_credential(
        &self,
        family: Family,
        id: Uuid,
    ) -> Result<(), AuthError> {
        let (primary, _) = self
            .primary(family, id)
            .await?
            .ok_or(AuthError::CredentialIntegrity)?;
        if !matches!(
            primary.phase,
            CredentialRequestState::Revoked | CredentialRequestState::Cancelled
        ) || !primary.outbox.is_empty()
        {
            return Ok(());
        }
        // The permanent terminal primary fences every delayed writer. Neither
        // an old index PUT nor a material PUT can make these bytes grant again.
        self.delete_if_present(&self.material_path(family, id))
            .await?;
        for _ in 0..super::super::STATE_CAS_ATTEMPTS {
            let Some((mut index, checkpoint)) = self.index(&primary.target, family).await? else {
                return Ok(());
            };
            if !index.ids.remove(&id) {
                return Ok(());
            }
            index.revision = index
                .revision
                .checked_add(1)
                .ok_or(AuthError::CredentialIntegrity)?;
            match self
                .store
                .update(
                    &self.index_path(&primary.target, family),
                    index.bytes()?,
                    checkpoint,
                )
                .await
            {
                Ok(_) => return Ok(()),
                Err(StorageError::StateConflict { .. }) => (),
                Err(error) => return Err(error.into()),
            }
        }
        Err(AuthError::CredentialConflict)
    }

    pub(super) async fn revoke_credential(
        &self,
        target: &IdentityKey,
        family: Family,
        id: Uuid,
        actor: Initiator,
        reason: audit::CredentialRevocation,
    ) -> Result<(), AuthError> {
        for _ in 0..super::super::STATE_CAS_ATTEMPTS {
            let Some((mut primary, checkpoint)) = self.primary(family, id).await? else {
                return Ok(());
            };
            if primary.target != *target {
                return Ok(());
            }
            match primary.phase {
                CredentialRequestState::Pending => {
                    primary.cancellation = Some(match (&actor, reason) {
                        (
                            Initiator::Browser { sign_in_id },
                            audit::CredentialRevocation::Explicit,
                        ) => Cancellation::browser(*sign_in_id)?,
                        (
                            Initiator::CredentialMaintenance,
                            audit::CredentialRevocation::AccountChanged
                            | audit::CredentialRevocation::Expired,
                        ) => {
                            if self.credential_retirement_reason(&primary).await? != Some(reason) {
                                return Err(AuthError::CredentialConflict);
                            }
                            Cancellation::ineligible(reason)?
                        }
                        _ => return Err(AuthError::CredentialIntegrity),
                    });
                    primary.phase = CredentialRequestState::Cancelled;
                    primary.revision = primary
                        .revision
                        .checked_add(1)
                        .ok_or(AuthError::CredentialIntegrity)?;
                }
                CredentialRequestState::Active => {
                    primary.phase = CredentialRequestState::Revoked;
                    let account_revision = primary
                        .facts
                        .as_ref()
                        .ok_or(AuthError::CredentialIntegrity)?
                        .account_revision;
                    primary.push(
                        actor.clone(),
                        audit::Change::CredentialRevoked {
                            credential_id: id,
                            account_revision,
                            reason,
                        },
                    )?;
                }
                CredentialRequestState::Cancelled => {
                    return self.cleanup_credential(family, id).await;
                }
                _ => return Ok(()),
            }
            match self
                .store
                .update(&self.primary_path(family, id), primary.bytes()?, checkpoint)
                .await
            {
                Ok(_) => {
                    if primary.phase == CredentialRequestState::Cancelled {
                        self.cleanup_credential(family, id).await?;
                    }
                    return Ok(());
                }
                Err(StorageError::StateConflict { .. }) => continue,
                Err(error) => return Err(AuthError::CredentialUncertain(Box::new(error.into()))),
            }
        }
        Err(AuthError::CredentialConflict)
    }
}
