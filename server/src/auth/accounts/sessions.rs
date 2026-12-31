use super::*;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in crate::auth) struct FenceIntent {
    pub delivery_id: Uuid,
    pub target: IdentityKey,
    pub delta: Delta,
    pub digest: [u8; 32],
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct FenceReceipt {
    pub intent: FenceIntent,
}

pub(in crate::auth) struct SessionAuthority {
    pub account: AccountState,
    pub generation: u64,
    pub blocked: bool,
    pub fence: Option<FenceIntent>,
}

impl FenceIntent {
    pub(in crate::auth) fn new(
        target: IdentityKey,
        delivery_id: Uuid,
        before: u64,
    ) -> Result<Self, AuthError> {
        let delta = Delta {
            id: Uuid::new_v4(),
            occurred_at_ms: super::super::now_epoch()?
                .checked_mul(1000)
                .ok_or(AuthError::Invalid)?,
            previous_revision: before,
            revision: before.checked_add(1).ok_or(AuthError::Invalid)?,
            initiator: Initiator::ProviderLogout { delivery_id },
            change: Change::SessionFence,
        };
        let event = Event {
            format: 1,
            source: Source::IdentitySessions,
            target: Some(target.clone()),
            delta: delta.clone(),
        };
        Ok(Self {
            delivery_id,
            target,
            digest: event.digest().map_err(|_| AuthError::Invalid)?,
            delta,
        })
    }

    pub(in crate::auth) fn valid(&self) -> Result<(), AuthError> {
        if self.delivery_id.is_nil()
            || self.delta.initiator
                != (Initiator::ProviderLogout {
                    delivery_id: self.delivery_id,
                })
            || self.delta.change != Change::SessionFence
        {
            return Err(AuthError::Invalid);
        }
        let event = Event {
            format: 1,
            source: Source::IdentitySessions,
            target: Some(self.target.clone()),
            delta: self.delta.clone(),
        };
        if event.digest().map_err(|_| AuthError::Invalid)? != self.digest {
            return Err(AuthError::Invalid);
        }
        Ok(())
    }
}

pub(super) fn validate_fence(
    record: &AccountRecord,
    target: &IdentityKey,
) -> Result<(), AuthError> {
    let mut fences = record
        .outbox
        .iter()
        .filter(|v| v.source == Source::IdentitySessions);
    if let Some(event) = fences.next() {
        if fences.next().is_some() || event.delta.revision != record.session_generation {
            return Err(AuthError::Invalid);
        }
        let Initiator::ProviderLogout { delivery_id } = event.delta.initiator else {
            return Err(AuthError::Invalid);
        };
        FenceIntent {
            delivery_id,
            target: target.clone(),
            delta: event.delta.clone(),
            digest: event.digest,
        }
        .valid()?;
    }
    if record
        .outbox
        .iter()
        .any(|v| !matches!(v.source, Source::Account | Source::IdentitySessions))
    {
        return Err(AuthError::Invalid);
    }
    if let Some(receipt) = &record.pending_session_logout {
        receipt.intent.valid()?;
        if receipt.intent.target != *target
            || receipt.intent.delta.revision != record.session_generation
        {
            return Err(AuthError::Invalid);
        }
    }
    Ok(())
}

pub(super) fn reserve_negatives(record: &AccountRecord) -> Result<(), AuthError> {
    let Some(target) = &record.target else {
        return Ok(());
    };
    let mut reserved = record.clone();
    let uuid = Uuid::from_u128(u128::MAX);
    let changes = [
        (
            Source::Account,
            Initiator::Operator {
                certificate_sha256: [255; 32],
            },
            Change::OperatorHold {
                before: false,
                after: true,
            },
        ),
        (
            Source::Account,
            Initiator::Provisioning,
            Change::ManagedState {
                before: Some(Managed {
                    id: uuid,
                    version: u64::MAX - 1,
                    active: true,
                }),
                after: Managed {
                    id: uuid,
                    version: u64::MAX,
                    active: false,
                },
            },
        ),
        (
            Source::IdentitySessions,
            Initiator::ProviderLogout { delivery_id: uuid },
            Change::SessionFence,
        ),
    ];
    for (source, initiator, change) in changes {
        if record.outbox.iter().any(|v| {
            matches!(
                (&v.delta.change, &change),
                (
                    Change::OperatorHold { after: true, .. },
                    Change::OperatorHold { .. }
                ) | (
                    Change::ManagedState {
                        after: Managed { active: false, .. },
                        ..
                    },
                    Change::ManagedState { .. }
                ) | (Change::SessionFence, Change::SessionFence)
            )
        }) {
            continue;
        }
        let delta = Delta {
            id: uuid,
            occurred_at_ms: i64::MAX as u64,
            previous_revision: u64::MAX - 1,
            revision: u64::MAX,
            initiator,
            change,
        };
        let event = Event {
            format: 1,
            source,
            target: Some(target.clone()),
            delta: delta.clone(),
        };
        let digest = event.digest().map_err(|_| AuthError::Invalid)?;
        if source == Source::IdentitySessions && reserved.pending_session_logout.is_none() {
            reserved.pending_session_logout = Some(FenceReceipt {
                intent: FenceIntent {
                    delivery_id: uuid,
                    target: target.clone(),
                    delta: delta.clone(),
                    digest,
                },
            });
        }
        reserved.outbox.push(PendingEvent {
            source,
            delta,
            digest,
        });
    }
    super::super::session_state::encoded(&reserved, MAX_ACCOUNT_BYTES)?;
    Ok(())
}

impl AuthState {
    pub(in crate::auth) async fn session_authority(
        &self,
        issuer: &str,
        subject: &str,
    ) -> Result<SessionAuthority, AuthError> {
        self.session_authority_at(&self.account_path(issuer, subject))
            .await
    }

    pub(in crate::auth) async fn session_authority_at(
        &self,
        path: &ObjectPath,
    ) -> Result<SessionAuthority, AuthError> {
        let (record, _) = self.read_record(path).await?;
        let pending = record
            .outbox
            .iter()
            .find(|v| v.source == Source::IdentitySessions);
        let fence = record
            .pending_session_logout
            .as_ref()
            .map(|v| v.intent.clone())
            .or_else(|| {
                let event = pending?;
                let Initiator::ProviderLogout { delivery_id } = event.delta.initiator else {
                    return None;
                };
                Some(FenceIntent {
                    delivery_id,
                    target: record.target.clone()?,
                    delta: event.delta.clone(),
                    digest: event.digest,
                })
            });
        Ok(SessionAuthority {
            account: self.effective(&record),
            generation: record.session_generation,
            blocked: fence.is_some() || record.session_generation == u64::MAX,
            fence,
        })
    }

    pub(in crate::auth) async fn install_session_fence(
        &self,
        intent: &FenceIntent,
    ) -> Result<(), AuthError> {
        intent.valid()?;
        let path = self.account_path(&intent.target.issuer, &intent.target.subject);
        for _ in 0..8 {
            let (mut record, etag) = self.read_record(&path).await?;
            if record
                .pending_session_logout
                .as_ref()
                .is_some_and(|v| v.intent == *intent)
            {
                return Ok(());
            }
            if record.session_generation != intent.delta.previous_revision
                || record.pending_session_logout.is_some()
                || record
                    .outbox
                    .iter()
                    .any(|v| v.source == Source::IdentitySessions)
            {
                return Err(AuthError::AccountChanged);
            }
            if record.target.as_ref().is_some_and(|v| *v != intent.target) {
                return Err(AuthError::Invalid);
            }
            record.target = Some(intent.target.clone());
            record.session_generation = intent.delta.revision;
            record.pending_session_logout = Some(FenceReceipt {
                intent: intent.clone(),
            });
            record.outbox.push(PendingEvent {
                source: Source::IdentitySessions,
                delta: intent.delta.clone(),
                digest: intent.digest,
            });
            match self.write_record(&path, &record, etag).await {
                Err(AuthError::AccountChanged) => continue,
                result => return result,
            }
        }
        Err(AuthError::AccountChanged)
    }

    // Replay Fenced must be durable before calling this exact-receipt cleanup.
    pub(in crate::auth) async fn clear_session_fence_receipt(
        &self,
        intent: &FenceIntent,
    ) -> Result<(), AuthError> {
        let path = self.account_path(&intent.target.issuer, &intent.target.subject);
        for _ in 0..8 {
            let (mut record, etag) = self.read_record(&path).await?;
            let Some(receipt) = &record.pending_session_logout else {
                return Ok(());
            };
            if receipt.intent != *intent {
                return if receipt.intent.delta.revision > intent.delta.revision {
                    Ok(())
                } else {
                    Err(AuthError::AccountChanged)
                };
            }
            record.pending_session_logout = None;
            match self.write_record(&path, &record, etag).await {
                Err(AuthError::AccountChanged) => continue,
                result => return result,
            }
        }
        Err(AuthError::AccountChanged)
    }
}
