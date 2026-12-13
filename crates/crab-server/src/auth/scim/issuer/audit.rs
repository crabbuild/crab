use super::*;
use crate::{
    app,
    auth::AuthError,
    cells::{
        Address, CellClient,
        directory::{IdentityKey, security_audit as events},
    },
};

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PendingDeletion {
    pub(super) delta: events::Delta,
    pub(super) digest: [u8; 32],
}

impl PendingDeletion {
    pub(super) fn event(&self, issuer: &str, user: &User) -> events::Event {
        events::Event {
            format: 1,
            source: events::Source::ScimUser,
            target: Some(IdentityKey {
                issuer: issuer.into(),
                subject: user.external_id.clone(),
            }),
            delta: self.delta.clone(),
        }
    }

    fn build(
        issuer: &str,
        user: &User,
        previous: u64,
        occurred_at_ms: u64,
        id: Uuid,
    ) -> Result<Self> {
        if previous.checked_add(1) != Some(user.version) {
            return Err(Error::busy());
        }
        let delta = events::Delta {
            id,
            occurred_at_ms,
            previous_revision: previous,
            revision: user.version,
            initiator: events::Initiator::Provisioning,
            change: events::Change::ScimUserDeleted {
                resource_id: user.id,
                version: user.version,
            },
        };
        let mut pending = Self {
            delta,
            digest: [0; 32],
        };
        pending.digest = pending
            .event(issuer, user)
            .digest()
            .map_err(Error::unavailable)?;
        Ok(pending)
    }

    pub(super) fn new(issuer: &str, user: &User, previous: u64) -> Result<Self> {
        let occurred = crate::auth::now_epoch()
            .map_err(Error::unavailable)?
            .checked_mul(1000)
            .ok_or_else(Error::capacity)?;
        Self::build(issuer, user, previous, occurred, Uuid::new_v4())
    }

    pub(super) fn reserved(issuer: &str, user: &User) -> Result<Self> {
        Self::build(issuer, user, u64::MAX - 1, i64::MAX as u64, Uuid::max())
    }

    pub(super) fn validate(&self, issuer: &str, user: &User) -> Result<()> {
        if !user.deleted
            || self.delta.previous_revision.checked_add(1) != Some(user.version)
            || !matches!(&self.delta.change,events::Change::ScimUserDeleted{resource_id,version} if *resource_id==user.id && *version==user.version)
            || self
                .event(issuer, user)
                .digest()
                .map_err(Error::unavailable)?
                != self.digest
        {
            return Err(Error::busy());
        }
        Ok(())
    }
}

#[derive(Default)]
pub(in crate::auth) struct Scan {
    after: Option<Uuid>,
}

impl Authentication {
    pub(in crate::auth) async fn reconcile_scim_deletions(
        &self,
        cells: &CellClient,
        scan: &mut Scan,
        maximum: usize,
    ) -> std::result::Result<crate::auth::accounts::audit::ReconcileProgress, AuthError> {
        let mut progress = crate::auth::accounts::audit::ReconcileProgress::default();
        let (snapshot, _) = self.scim_snapshot().await.map_err(|error| {
            AuthError::Authority(Box::new(app::Error::Provisioning(Box::new(error))))
        })?;
        // This cursor belongs to the canonical bounded BTreeMap, not provider
        // LIST order. Every row gets service; failed delivery cannot pin it.
        let rows: Vec<_> = snapshot
            .users
            .iter()
            .filter(|(id, _)| scan.after.is_none_or(|after| **id > after))
            .take(maximum)
            .map(|(id, row)| (*id, row.clone()))
            .collect();
        progress.sweep_complete = rows.len() < maximum;
        scan.after = if progress.sweep_complete {
            None
        } else {
            rows.last().map(|(id, _)| *id)
        };
        for (id, row) in rows {
            progress.attempted += 1;
            let result = async {
                let Some(pending) = row.deletion else {
                    return Ok(false);
                };
                let ack = app::command_output(
                    cells
                        .command::<events::Append>(
                            Address::Directory,
                            app::mutation_identity()?,
                            events::AppendInput {
                                event: pending.event(&snapshot.issuer, &row.resource),
                                digest: pending.digest,
                            },
                        )
                        .await,
                )?;
                if ack.id != pending.delta.id || ack.digest != pending.digest || ack.sequence == 0 {
                    return Err(app::Error::Provisioning(Box::new(Error::busy())));
                }
                self.ack_scim_deletion(id, &ack)
                    .await
                    .map_err(|error| app::Error::Provisioning(Box::new(error)))?;
                Ok::<_, app::Error>(true)
            }
            .await;
            match result {
                Ok(true) => progress.acknowledged += 1,
                Ok(false) => (),
                Err(error) => {
                    progress.failed += 1;
                    tracing::warn!(error=%error,"SCIM deletion audit delivery will retry");
                }
            }
        }
        Ok(progress)
    }

    pub(super) async fn ack_scim_deletion(&self, id: Uuid, ack: &events::Ack) -> Result<()> {
        if ack.sequence == 0 {
            return Err(Error::busy());
        }
        for _ in 0..ATTEMPTS {
            let (mut snapshot, etag) = self.scim_snapshot().await?;
            let Some(row) = snapshot.users.get_mut(&id) else {
                return Ok(());
            };
            let Some(pending) = &row.deletion else {
                return Ok(());
            };
            if pending.delta.id != ack.id {
                return Ok(());
            }
            if pending.digest != ack.digest {
                return Err(Error::busy());
            }
            row.deletion = None;
            // Only source acknowledgement metadata changes. Spending the
            // provisioning counter here could strand delivery at its limit.
            // Removing a unique event changes ETag and cannot recreate an ABA.
            if self.write_scim_snapshot(&snapshot, etag).await? {
                return Ok(());
            }
        }
        Err(Error::busy())
    }
}
