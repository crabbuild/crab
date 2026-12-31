use super::*;
use accounts::audit::Preparation;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Legacy {
    provider: AuthProvider,
    #[serde(rename = "nonce")]
    _nonce: String,
    #[serde(rename = "verifier")]
    _verifier: String,
    #[serde(rename = "return_to")]
    _return_to: String,
    expires_at: u64,
    #[serde(rename = "consumed")]
    _consumed: bool,
}

impl Authentication {
    fn flow_preparation_path(&self) -> ObjectPath {
        ObjectPath::from(format!("{}/security-audit/flows-v2", self.state.prefix))
    }

    pub(in crate::auth) async fn flow_preparation(&self) -> Result<Preparation, AuthError> {
        match self
            .state
            .store
            .get_with_etag_bounded(&self.flow_preparation_path(), 1024)
            .await
        {
            Ok((body, _)) => Ok(serde_json::from_slice(&body)?),
            Err(StorageError::NotFound { .. }) => Ok(Preparation::Preparing),
            Err(error) => Err(error.into()),
        }
    }

    pub(in crate::auth) async fn require_flow_prepared(&self) -> Result<(), AuthError> {
        if self.flow_preparation().await? != Preparation::Ready {
            return Err(AuthError::AuditPending);
        }
        Ok(())
    }

    pub(in crate::auth) async fn prepare_flows(&self) -> Result<Preparation, AuthError> {
        let path = self.flow_preparation_path();
        match self.state.store.get_with_etag_bounded(&path, 1024).await {
            Ok((body, _))
                if serde_json::from_slice::<Preparation>(&body)? == Preparation::Ready =>
            {
                return Ok(Preparation::Ready);
            }
            Ok(_) => (),
            Err(StorageError::NotFound { .. }) => match self
                .state
                .store
                .create_strict(&path, encoded(&Preparation::Preparing, 1024)?)
                .await
            {
                Ok(()) | Err(StorageError::StateConflict { .. }) => (),
                Err(e) => return Err(e.into()),
            },
            Err(e) => return Err(e.into()),
        }
        let (_, checkpoint) = self.state.store.get_with_etag_bounded(&path, 1024).await?;
        let mut scan = self
            .state
            .flow_preparation_scan
            .try_lock()
            .map_err(|_| AuthError::Busy)?;
        let stream = scan.objects.get_or_insert_with(|| {
            self.state
                .store
                .list_stream(&ObjectPath::from(format!("{}/flows", self.state.prefix)))
        });
        for _ in 0..3 {
            let Some(item) = stream.next().await else {
                self.state
                    .store
                    .update(&path, encoded(&Preparation::Ready, 1024)?, checkpoint)
                    .await?;
                *scan = Scan::default();
                return Ok(Preparation::Ready);
            };
            let result = async {
                let meta = item?;
                let key = flow_key(&meta.location, &self.state)?;
                let (body, checkpoint) = self
                    .state
                    .store
                    .get_with_etag_bounded(&meta.location, MAX_FLOW)
                    .await?;
                let value: serde_json::Value = serde_json::from_slice(&body)?;
                if value.get("format").is_some() {
                    let record: Record = serde_json::from_slice(&body)?;
                    record.bytes()?;
                    if record.key != key || record.issuer != self.issuer() {
                        return Err(AuthError::Invalid);
                    }
                    return Ok(());
                }
                let old: Legacy = serde_json::from_slice(&body)?;
                // Legacy attempts have no issuer/attempt provenance. Drained
                // preparation requires a fresh sign-in, not guessed continuation.
                let phase = Phase::Retired;
                let record = Record {
                    format: 2,
                    key,
                    issuer: self.issuer().to_owned(),
                    attempt_id: Uuid::new_v4(),
                    provider: old.provider,
                    expires_at: old.expires_at,
                    phase,
                };
                self.state
                    .store
                    .update(&meta.location, record.bytes()?, checkpoint)
                    .await?;
                Ok::<_, AuthError>(())
            }
            .await;
            if let Err(error) = result {
                *scan = Scan::default();
                return Err(error);
            }
        }
        Ok(Preparation::Preparing)
    }
}
