use super::*;
use crate::{
    app,
    cells::{Address, directory::security_audit as audit},
};
use futures_util::StreamExt;

#[derive(Default)]
pub(in crate::auth) struct Scan {
    children: bool,
    children_ready: bool,
    objects: Option<crab_storage::StorageObjectStream>,
}

impl Authentication {
    pub(in crate::auth) async fn reconcile_session_audit(
        &self,
        cells: &crate::cells::CellClient,
        scan: &mut Scan,
        maximum: u32,
        finish_sessions: bool,
        prefixes: &accounts::audit::AuditPrefixes,
    ) -> Result<accounts::audit::ReconcileProgress, AuthError> {
        let mut progress = accounts::audit::ReconcileProgress::default();
        while progress.attempted < maximum {
            let children = scan.children;
            let stream = scan.objects.get_or_insert_with(|| {
                prefixes.stream(
                    &self.state,
                    &ObjectPath::from(format!(
                        "{}/{}",
                        self.state.prefix,
                        if children {
                            "git-tokens"
                        } else {
                            "identity-sessions"
                        }
                    )),
                )
            });
            let Some(item) = stream.next().await else {
                scan.objects = None;
                scan.children = !children;
                scan.children_ready = false;
                if !children && finish_sessions {
                    continue;
                }
                progress.sweep_complete = children;
                break;
            };
            let location = match item {
                Ok(meta) => meta.location,
                Err(e) => {
                    scan.objects = None;
                    return Err(e.into());
                }
            };
            // Preparation owns legacy children until the parent and all its
            // descriptors are converted. Probe once per nonempty child scan.
            if children && !scan.children_ready {
                if let Err(error) = self.require_session_prepared().await {
                    *scan = Scan::default();
                    if matches!(error, AuthError::AuditPending) {
                        break;
                    }
                    return Err(error);
                }
                scan.children_ready = true;
            }
            let result = async {
                if children {
                    self.state.cleanup_orphan_child(&location).await?;
                    return Ok(false);
                }
                let (mut marker, _) = self.state.marker(&location).await?;
                let authority = self
                    .state
                    .session_authority(&marker.issuer, &marker.subject)
                    .await?;
                if marker.expires_at <= now_epoch()?
                    || authority.account.suspended
                    || authority.account.revision != marker.account_revision
                    || authority.generation != marker.session_generation
                {
                    self.state
                        .revoke_marker(&location, Initiator::SessionMaintenance)
                        .await?;
                    marker = self.state.marker(&location).await?.0;
                }
                if let Some(pending) = marker.outbox.first() {
                    let ack = app::command_output(
                        cells
                            .command::<audit::Append>(
                                Address::Directory,
                                app::mutation_identity()
                                    .map_err(|e| AuthError::Authority(Box::new(e)))?,
                                audit::AppendInput {
                                    event: marker.event(pending.delta.clone()),
                                    digest: pending.digest,
                                },
                            )
                            .await,
                    )
                    .map_err(|e| AuthError::Authority(Box::new(e)))?;
                    self.state.ack_session_event(&location, &ack).await?;
                    return Ok::<_, AuthError>(true);
                }
                self.state.cleanup_session(&location).await?;
                Ok(false)
            }
            .await;
            progress.attempted += 1;
            match result {
                Ok(true) => progress.acknowledged += 1,
                Ok(false) => (),
                Err(error) => {
                    tracing::warn!(error = %error, "session security event delivery will retry");
                    progress.failed += 1;
                }
            }
        }
        Ok(progress)
    }
}

impl AuthState {
    async fn cleanup_orphan_child(&self, path: &ObjectPath) -> Result<(), AuthError> {
        let (body, _) = self.store.get_with_etag_bounded(path, 64 * 1024).await?;
        let child: StoredGitToken = serde_json::from_slice(&body)?;
        if child.format != 3 {
            return Err(AuthError::Invalid);
        }
        if child.expires_at > now_epoch()? {
            return Ok(());
        }
        match self
            .store
            .get_with_etag_bounded(&self.path("sessions", &child.session_key), 64 * 1024)
            .await
        {
            Ok((body, _)) => {
                let parent: StoredSession = serde_json::from_slice(&body)?;
                if parent.format != 2 {
                    return Err(AuthError::Invalid);
                }
                let marker_path = self.identity_session_path(
                    &parent.identity.issuer,
                    &parent.identity.subject,
                    &child.session_key,
                );
                match self.marker(&marker_path).await {
                    Ok((marker, _))
                        if marker.children.iter().any(|v| v.audit_id == child.audit_id) =>
                    {
                        return Ok(());
                    }
                    Ok(_) | Err(AuthError::Storage(StorageError::NotFound { .. })) => (),
                    Err(e) => return Err(e),
                }
            }
            Err(StorageError::NotFound { .. }) => (),
            Err(e) => return Err(e.into()),
        }
        // Static children omitted by the sole inventory never grant. An expired
        // orphan is collectible only after checking retained marker evidence.
        self.delete_if_present(path).await
    }

    async fn ack_session_event(
        &self,
        path: &ObjectPath,
        ack: &crate::cells::directory::security_audit::Ack,
    ) -> Result<(), AuthError> {
        if ack.sequence == 0 {
            return Err(AuthError::Invalid);
        }
        for _ in 0..STATE_CAS_ATTEMPTS {
            let (mut marker, etag) = self.marker(path).await?;
            let Some(index) = marker.outbox.iter().position(|v| v.delta.id == ack.id) else {
                return Ok(());
            };
            if marker.outbox[index].digest != ack.digest {
                return Err(AuthError::Invalid);
            }
            marker.outbox.remove(index);
            match self.store.update(path, marker.bytes()?, etag).await {
                Err(StorageError::StateConflict { .. }) => continue,
                result => return result.map(drop).map_err(Into::into),
            }
        }
        Err(AuthError::Busy)
    }

    async fn cleanup_session(&self, path: &ObjectPath) -> Result<(), AuthError> {
        let (mut marker, etag) = self.marker(path).await?;
        // Pending descriptors reserve migration inputs, not revoked children.
        // Only explicit revocation may release them before activation.
        if marker.phase == Phase::Pending {
            return Ok(());
        }
        // An issue event is still source evidence even after expiry/revocation.
        // Never delete its parent, descriptor or static child before exact ACK.
        if !marker.outbox.is_empty() {
            return Ok(());
        }
        for child in marker.children.iter().filter(|v| !v.active) {
            self.delete_if_present(&self.path("git-tokens", &child.key))
                .await?;
        }
        if marker.children.iter().any(|v| !v.active) {
            marker.children.retain(|v| v.active);
            self.store.update(path, marker.bytes()?, etag).await?;
        }
        if marker.phase == Phase::Revoked {
            self.delete_if_present(&self.path("sessions", &marker.session_key))
                .await?;
            // Tombstones fence delayed writes until the immutable credential
            // expiry. Authority never reactivates a retained Revoked marker.
            if marker.expires_at <= now_epoch()? {
                self.delete_if_present(path).await?;
            }
        }
        Ok(())
    }
}
