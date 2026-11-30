use super::*;
use crab_storage::StorageError;
use serde::{Deserialize, Serialize};

pub(crate) const PREFIX: &str = ".crab/http-server/v2/audit/membership-actors";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in crate::catalog::audit) struct Record {
    pub(in crate::catalog::audit) format: u32,
    pub(in crate::catalog::audit) source: String,
    pub(in crate::catalog::audit) position: Position,
    pub(in crate::catalog::audit) event_digest: String,
    pub(in crate::catalog::audit) authority: AccountAuthority,
}

impl Record {
    fn new(source: String, event: &AccessAudit, bytes: &[u8], authority: AccountAuthority) -> Self {
        Self {
            format: 1,
            source,
            position: event.position(),
            event_digest: blake3::hash(bytes).to_hex().to_string(),
            authority,
        }
    }

    fn valid(&self, source: &str, event: &AccessAudit, bytes: &[u8]) -> bool {
        self.format == 1
            && self.source == source
            && self.position == event.position()
            && self.event_digest == blake3::hash(bytes).to_hex().as_str()
            && CapturedAudit {
                event: event.clone(),
                authority: self.authority,
            }
            .valid()
    }
}

impl CatalogStore {
    pub(crate) fn audit_source(&self) -> Result<String, CatalogError> {
        let target = self
            .root
            .store
            .target_identity()
            .ok_or(CatalogError::Invalid(
                "Catalog audit authority requires a provider-bound storage transport",
            ))?;
        Ok(blake3::Hash::from_bytes(blake3::derive_key(
            "crab catalog audit authority source v1",
            &serde_json::to_vec(&(target, &self.root.provider_namespace, &self.root.prefix))?,
        ))
        .to_hex()
        .to_string())
    }

    pub(crate) fn audit_authority_path(&self, source: &str, position: Position) -> String {
        format!(
            "{PREFIX}/{source}/{}-{}.json",
            position.revision, position.id
        )
    }

    pub(crate) async fn audit_authority(
        &self,
        event: &AccessAudit,
        bytes: &[u8],
    ) -> Result<AccountAuthority, CatalogError> {
        self.audit_authority_record(event, bytes)
            .await?
            .map(|record| record.authority)
            .ok_or(CatalogError::Invalid(
                "Prepare retained catalog audit authority before serving",
            ))
    }

    pub(in crate::catalog::audit) async fn audit_authority_record(
        &self,
        event: &AccessAudit,
        bytes: &[u8],
    ) -> Result<Option<Record>, CatalogError> {
        let source = self.audit_source()?;
        let path = self.audit_authority_path(&source, event.position());
        let (body, _) = match self
            .root
            .store
            .get_with_etag_bounded(&self.root.path(&path), 8 * 1024)
            .await
        {
            Ok(value) => value,
            Err(StorageError::NotFound { .. }) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let record: Record = serde_json::from_slice(&body)?;
        if !record.valid(&source, event, bytes) {
            return Err(CatalogError::Invalid(
                "Catalog audit authority source differs",
            ));
        }
        Ok(Some(record))
    }

    pub(crate) async fn write_audit_authority(
        &self,
        event: &AccessAudit,
        bytes: &[u8],
        authority: AccountAuthority,
    ) -> Result<(), CatalogError> {
        let source = self.audit_source()?;
        let record = Record::new(source.clone(), event, bytes, authority);
        if !record.valid(&source, event, bytes)
            || serde_json::from_slice::<AccessAudit>(bytes)? != *event
        {
            return Err(CatalogError::Invalid("Catalog audit authority is invalid"));
        }
        let path = self
            .root
            .path(&self.audit_authority_path(&source, event.position()));
        let expected = bytes::Bytes::from(serde_json::to_vec(&record)?);
        match self.root.store.create_strict(&path, expected.clone()).await {
            Ok(()) => Ok(()),
            Err(StorageError::StateConflict { .. }) => {
                let (body, _) = self
                    .root
                    .store
                    .get_with_etag_bounded(&path, 8 * 1024)
                    .await?;
                if body != expected {
                    return Err(CatalogError::Invalid(
                        "Immutable catalog audit authority differs",
                    ));
                }
                Ok(())
            }
            Err(error) => Err(error.into()),
        }
    }
}
