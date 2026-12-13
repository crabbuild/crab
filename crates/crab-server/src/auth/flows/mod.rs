//! Browser-bound login attempts and their sole rejection authority.
use super::*;
use crate::{
    app,
    cells::{Address, CellClient, directory::security_audit as audit},
};
use crab_storage::ETag;
use futures_util::StreamExt;
use object_store::path::Path as ObjectPath;
use session_state::encoded;
use uuid::Uuid;

mod preparation;
#[cfg(test)]
mod tests;
const MAX_FLOW: u64 = 64 * 1024;

#[derive(Default)]
pub(in crate::auth) struct Scan {
    objects: Option<crab_storage::StorageObjectStream>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    delta: audit::Delta,
    digest: [u8; 32],
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum Phase {
    Ready {
        nonce: String,
        verifier: String,
        return_to: Destination,
    },
    Claimed,
    Admitting,
    Rejected {
        pending: Option<Pending>,
    },
    Retired,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    format: u32,
    key: Key,
    issuer: String,
    attempt_id: Uuid,
    provider: AuthProvider,
    expires_at: u64,
    phase: Phase,
}

impl Record {
    fn event(&self, delta: audit::Delta) -> audit::Event {
        audit::Event {
            format: 1,
            source: audit::Source::Flow,
            target: None,
            delta,
        }
    }

    fn rejection(
        &self,
        stage: audit::SignInStage,
        outcome: audit::SignInOutcome,
        at: u64,
    ) -> Result<Pending, AuthError> {
        let delta = audit::Delta {
            id: Uuid::new_v4(),
            occurred_at_ms: at,
            previous_revision: 1,
            revision: 2,
            initiator: audit::Initiator::SignIn,
            change: audit::Change::SignInRejected {
                issuer: self.issuer.clone(),
                attempt_id: self.attempt_id,
                stage,
                outcome,
            },
        };
        let digest = self
            .event(delta.clone())
            .digest()
            .map_err(|error| AuthError::Authority(Box::new(app::Error::Cell(error))))?;
        Ok(Pending { digest, delta })
    }

    fn bytes(&self) -> Result<bytes::Bytes, AuthError> {
        if self.format != 2
            || self.attempt_id.is_nil()
            || self.issuer.is_empty()
            || self.issuer.chars().count() > 4096
            || self.issuer.chars().any(char::is_control)
        {
            return Err(AuthError::Invalid);
        }
        if let Phase::Rejected {
            pending: Some(pending),
        } = &self.phase
            && (!matches!(&pending.delta.change,audit::Change::SignInRejected{issuer,attempt_id,..} if issuer==&self.issuer && attempt_id==&self.attempt_id)
                || pending.delta.previous_revision != 1
                || pending.delta.revision != 2
                || self
                    .event(pending.delta.clone())
                    .digest()
                    .map_err(|error| AuthError::Authority(Box::new(app::Error::Cell(error))))?
                    != pending.digest)
        {
            return Err(AuthError::Invalid);
        }
        encoded(self, MAX_FLOW as usize)
    }
}

pub(super) struct Claim {
    pub(super) flow: Flow,
    record: Record,
    checkpoint: ETag,
}

impl Claim {
    pub(super) async fn reject(
        mut self,
        auth: &Authentication,
        stage: audit::SignInStage,
        error: &AuthError,
    ) -> Result<(), AuthError> {
        let outcome = match error {
            AuthError::Invalid | AuthError::Verification(_) => audit::SignInOutcome::Rejected,
            AuthError::Provider(_) => audit::SignInOutcome::Unavailable,
            // Storage/admission uncertainty is not proof that sign-in failed.
            _ => return Ok(()),
        };
        let pending = self.record.rejection(
            stage,
            outcome,
            now_epoch()?.checked_mul(1000).ok_or(AuthError::Invalid)?,
        )?;
        self.record.phase = Phase::Rejected {
            pending: Some(pending),
        };
        auth.state
            .store
            .update(
                &auth.state.path("flows", &self.record.key),
                self.record.bytes()?,
                self.checkpoint,
            )
            .await?;
        Ok(())
    }

    pub(super) async fn admit(mut self, auth: &Authentication) -> Result<Flow, AuthError> {
        if self.record.expires_at <= now_epoch()? {
            return Err(AuthError::Invalid);
        }
        // Email binding, old-session fencing and new-session persistence may all
        // effect authority. Only the original claim enters this one-way boundary;
        // no error or interruption after it becomes an invented rejection.
        self.record.phase = Phase::Admitting;
        auth.state
            .store
            .update(
                &auth.state.path("flows", &self.record.key),
                self.record.bytes()?,
                self.checkpoint,
            )
            .await?;
        Ok(self.flow)
    }
}

impl Authentication {
    pub(super) async fn store_flow(&self, state_key: Key, flow: Flow) -> Result<(), AuthError> {
        self.require_flow_prepared().await?;
        let mut record = Record {
            format: 2,
            key: state_key,
            issuer: self.issuer().to_owned(),
            attempt_id: Uuid::new_v4(),
            provider: flow.provider,
            expires_at: flow.expires_at,
            phase: Phase::Claimed,
        };
        // Reserve the single largest legal terminal event before admission.
        let pending = record.rejection(
            audit::SignInStage::Verification,
            audit::SignInOutcome::Unavailable,
            i64::MAX as u64,
        )?;
        record.phase = Phase::Rejected {
            pending: Some(pending),
        };
        record.bytes()?;
        record.phase = Phase::Ready {
            nonce: flow.nonce.secret().clone(),
            verifier: flow.verifier.secret().clone(),
            return_to: flow.return_to,
        };
        self.state
            .store
            .create_strict(&self.state.path("flows", &state_key), record.bytes()?)
            .await?;
        Ok(())
    }

    pub(super) async fn take_flow(&self, key: Key) -> Result<Claim, AuthError> {
        let (mut record, checkpoint) = self.state.flow_record(key).await?;
        if record.expires_at <= now_epoch()? || record.issuer != self.issuer() {
            return Err(AuthError::Invalid);
        }
        let Phase::Ready {
            nonce,
            verifier,
            return_to,
        } = std::mem::replace(&mut record.phase, Phase::Claimed)
        else {
            return Err(AuthError::Invalid);
        };
        let checkpoint = self
            .state
            .store
            .update(&self.state.path("flows", &key), record.bytes()?, checkpoint)
            .await
            .map_err(|error| match error {
                StorageError::StateConflict { .. } => AuthError::Invalid,
                other => other.into(),
            })?;
        Ok(Claim {
            flow: Flow {
                provider: record.provider,
                nonce: Nonce::new(nonce),
                verifier: PkceCodeVerifier::new(verifier),
                return_to,
                expires_at: record.expires_at,
            },
            record,
            checkpoint,
        })
    }

    pub(in crate::auth) async fn reconcile_flows(
        &self,
        cells: &CellClient,
        scan: &mut Scan,
        maximum: usize,
        prefixes: &accounts::audit::AuditPrefixes,
    ) -> Result<accounts::audit::ReconcileProgress, AuthError> {
        let mut progress = accounts::audit::ReconcileProgress::default();
        if self.flow_preparation().await? != accounts::audit::Preparation::Ready {
            progress.sweep_complete = true;
            return Ok(progress);
        }
        let stream = scan.objects.get_or_insert_with(|| {
            prefixes.stream(
                &self.state,
                &ObjectPath::from(format!("{}/flows", self.state.prefix)),
            )
        });
        for _ in 0..maximum {
            let Some(meta) = stream.next().await else {
                scan.objects = None;
                progress.sweep_complete = true;
                break;
            };
            let result = async {
                let meta = meta?;
                let key = flow_key(&meta.location, &self.state)?;
                let (mut record, checkpoint) = self.state.flow_record(key).await?;
                if let Phase::Rejected {
                    pending: Some(pending),
                } = &record.phase
                {
                    let ack = app::command_output(
                        cells
                            .command::<audit::Append>(
                                Address::Directory,
                                app::mutation_identity()
                                    .map_err(|e| AuthError::Authority(Box::new(e)))?,
                                audit::AppendInput {
                                    event: record.event(pending.delta.clone()),
                                    digest: pending.digest,
                                },
                            )
                            .await,
                    )
                    .map_err(|e| AuthError::Authority(Box::new(e)))?;
                    if ack.id != pending.delta.id
                        || ack.digest != pending.digest
                        || ack.sequence == 0
                    {
                        return Err(AuthError::Invalid);
                    }
                    record.phase = Phase::Rejected { pending: None };
                    self.state
                        .store
                        .update(&meta.location, record.bytes()?, checkpoint)
                        .await?;
                    return Ok(true);
                }
                if record.expires_at <= now_epoch()?
                    && matches!(record.phase, Phase::Ready { .. } | Phase::Claimed)
                {
                    // Expiry retires an unadmitted claim, never manufactures a
                    // callback failure. The CAS also fences its late admission.
                    record.phase = Phase::Retired;
                    self.state
                        .store
                        .update(&meta.location, record.bytes()?, checkpoint)
                        .await?;
                }
                Ok::<_, AuthError>(false)
            }
            .await;
            progress.attempted += 1;
            match result {
                Ok(true) => progress.acknowledged += 1,
                Ok(false) => (),
                Err(error) => {
                    progress.failed += 1;
                    tracing::warn!(error=%error,"login attempt audit delivery will retry");
                }
            }
        }
        Ok(progress)
    }
}

impl AuthState {
    async fn flow_record(&self, key: Key) -> Result<(Record, ETag), AuthError> {
        let (body, checkpoint) = self
            .store
            .get_with_etag_bounded(&self.path("flows", &key), MAX_FLOW)
            .await
            .map_err(|error| match error {
                StorageError::NotFound { .. } => AuthError::Invalid,
                other => other.into(),
            })?;
        let record: Record = serde_json::from_slice(&body)?;
        record.bytes()?;
        if record.key != key {
            return Err(AuthError::Invalid);
        }
        Ok((record, checkpoint))
    }
}

fn flow_key(path: &ObjectPath, state: &AuthState) -> Result<Key, AuthError> {
    let key = *blake3::Hash::from_hex(path.filename().ok_or(AuthError::Invalid)?)
        .map_err(|_| AuthError::Invalid)?
        .as_bytes();
    if state.path("flows", &key) != *path {
        return Err(AuthError::Invalid);
    }
    Ok(key)
}
