use super::{
    AuthError, Authentication, IdentityContext, PersonalCredential, Principal,
    account_credentials::Credential,
};
use crate::RepositoryAccess;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct CredentialCapture {
    pub credential: PersonalCredential,
    pub account: Uuid,
    pub identity: IdentityContext,
    pub created_at: u64,
    pub expires_at: u64,
    pub account_revision: u64,
    pub provisioning_revision: u64,
    pub repository_ceiling: Option<RepositoryAccess>,
    pub organization_read: bool,
    pub authority: [u8; 32],
}

impl CredentialCapture {
    pub(in crate::auth) fn from_record<C: Credential>(
        record: &C,
        key: &[u8; 32],
    ) -> Result<Option<Self>, AuthError> {
        let issued = record.issued();
        let mut capture = Self {
            credential: record.personal_credential(),
            account: issued.account,
            identity: issued.context.clone(),
            created_at: issued.created_at,
            expires_at: issued.expires_at,
            account_revision: issued.account_revision,
            provisioning_revision: issued.provisioning_revision,
            repository_ceiling: record.repository_ceiling(),
            organization_read: record.organization_read(),
            authority: [0; 32],
        };
        let mut digest = blake3::Hasher::new_keyed(key);
        digest.update(b"crab personal credential issuance capture v1\0");
        digest.update(&serde_json::to_vec(&capture)?);
        // Same-ID recreation has fresh secret-version material even if every
        // public issuance field matches. Only this keyed commitment escapes.
        digest.update(&record.capture_material()?);
        capture.authority = *digest.finalize().as_bytes();
        if capture.validate_shape().is_err() {
            return Ok(None);
        }
        Ok(Some(capture))
    }

    pub(crate) fn validate_shape(&self) -> Result<(), AuthError> {
        let id = match self.credential {
            PersonalCredential::PersonalToken { id } | PersonalCredential::S3Key { id } => id,
        };
        if id.is_nil()
            || self.account.is_nil()
            || self.created_at == 0
            || self.expires_at <= self.created_at
            || self.authority == [0; 32]
            || matches!(self.credential, PersonalCredential::S3Key { .. }) && self.organization_read
        {
            return Err(AuthError::Invalid);
        }
        self.identity.validate_shape()
    }
}

impl Authentication {
    pub(in crate::auth) async fn credential_capture(
        &self,
        account: Uuid,
        credential: PersonalCredential,
    ) -> Result<Option<CredentialCapture>, AuthError> {
        if account.is_nil() {
            return Err(AuthError::Invalid);
        }
        let captured = match credential {
            PersonalCredential::PersonalToken { id } => self
                .state
                .owned_live_credential::<super::personal_tokens::StoredToken>(account, id)
                .await?
                .as_ref()
                .map(|record| CredentialCapture::from_record(record, &self.cursor_key()))
                .transpose()?
                .flatten(),
            PersonalCredential::S3Key { id } => self
                .state
                .owned_live_credential::<super::s3_keys::StoredKey>(account, id)
                .await?
                .as_ref()
                .map(|record| CredentialCapture::from_record(record, &self.cursor_key()))
                .transpose()?
                .flatten(),
        };
        Ok(captured)
    }

    pub(in crate::auth) async fn refresh_credential_capture(
        &self,
        captured: &CredentialCapture,
    ) -> Result<(), AuthError> {
        captured.validate_shape()?;
        let Some(current) = self
            .credential_capture(captured.account, captured.credential)
            .await?
        else {
            return Err(AuthError::Invalid);
        };
        if current != *captured {
            return Err(AuthError::AccountChanged);
        }
        Ok(())
    }

    pub(in crate::auth) async fn verified_credential_capture(
        &self,
        principal: &Principal,
    ) -> Result<CredentialCapture, AuthError> {
        let captured = principal.personal_capture().ok_or(AuthError::Invalid)?;
        self.refresh_credential_capture(captured).await?;
        Ok(captured.clone())
    }
}
