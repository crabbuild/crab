//! Storage shared by the credentials an account issues to itself.
//!
//! Each credential is one record plus an entry in its account's index. The
//! index entry is written first, so a crash never leaves a usable credential
//! that its account cannot list or revoke. Issuance pins two independent revisions:
//! UUID suspension permanently retires every account credential; a provisioning
//! change retires only credentials of that qualified identity. Every record also
//! pins its connection generation and binding incarnation. Account-only records
//! stay in their retired namespaces and require explicit credential reissue.

use bytes::Bytes;
use crab_storage::StorageError;
use futures_util::StreamExt;
use object_store::path::Path as ObjectPath;
use serde::{Serialize, de::DeserializeOwned};
use uuid::Uuid;

use super::{AuthError, AuthState, Authentication, IdentityContext, Principal, Session, now_epoch};
use crate::server::Server;

const MAX_PER_ACCOUNT: usize = 50;
const MAX_NAME_CHARS: usize = 100;
const MAX_LIFETIME_DAYS: u64 = 366;
const DAY: u64 = 24 * 60 * 60;
// Two 4096-character context/identity fields plus subject and names can exceed
// 32 KiB in UTF-8. Writes and reads share one bounded serialized-record budget.
pub(super) const CREDENTIAL_RECORD_BYTES: usize = 64 * 1024;
const ORPHAN_GRACE_SECONDS: u64 = 10 * 60;

/// One family of stored credentials. The names form its storage layout.
pub(super) trait Credential: Serialize + DeserializeOwned {
    /// Directory holding one record per credential.
    const RECORDS: &'static str;
    /// Directory holding each account's index.
    const INDEX: &'static str;
    fn issued(&self) -> Issued<'_>;
    fn personal_credential(&self) -> super::PersonalCredential;
    fn repository_ceiling(&self) -> Option<crate::RepositoryAccess>;
    fn organization_read(&self) -> bool;
    // Version material stays inside the keyed capture; never serialize it into
    // Tenant approvals or use it as an exposed cache/log key.
    fn capture_material(&self) -> Result<Vec<u8>, serde_json::Error>;
}

/// The issuance facts of a stored record that every use checks.
pub(super) struct Issued<'a> {
    /// Whether the record is in its family's current format.
    pub(super) current: bool,
    pub(super) id: Uuid,
    pub(super) account: Uuid,
    pub(super) issuer: &'a str,
    pub(super) subject: &'a str,
    pub(super) context: &'a IdentityContext,
    pub(super) created_at: u64,
    pub(super) expires_at: u64,
    pub(super) account_revision: u64,
    pub(super) provisioning_revision: u64,
}

impl Issued<'_> {
    fn owned_by(&self, account: Uuid) -> bool {
        self.account == account
    }
}

/// An interactive browser's exact durable authority captured before credential creation.
pub(super) struct CredentialIssuer<'a> {
    session: &'a Session,
    account_revision: u64,
    provisioning_revision: u64,
}
impl CredentialIssuer<'_> {
    pub(super) fn revisions(&self) -> (u64, u64) {
        (self.account_revision, self.provisioning_revision)
    }
    pub(super) fn account(&self) -> Uuid {
        self.session.account
    }
}

/// A validated new credential, before its family adds its own fields.
pub(super) struct Issuance {
    pub(super) id: Uuid,
    pub(super) account: Uuid,
    pub(super) issuer: String,
    pub(super) subject: String,
    pub(super) account_name: String,
    pub(super) context: IdentityContext,
    pub(super) name: String,
    pub(super) created_at: u64,
    pub(super) expires_at: u64,
    pub(super) account_revision: u64,
    pub(super) provisioning_revision: u64,
}

pub(super) fn expired(expires_at: u64) -> bool {
    now_epoch().is_ok_and(|now| now >= expires_at)
}

impl AuthState {
    fn credential_path<C: Credential>(&self, id: Uuid) -> ObjectPath {
        ObjectPath::from(format!(
            "{}/{}/{}.json",
            self.prefix,
            C::RECORDS,
            id.simple()
        ))
    }

    fn credential_index<C: Credential>(&self, account: Uuid) -> ObjectPath {
        ObjectPath::from(format!(
            "{}/{}/{}/",
            self.prefix,
            C::INDEX,
            account.simple()
        ))
    }

    fn credential_index_entry<C: Credential>(&self, account: Uuid, id: Uuid) -> ObjectPath {
        ObjectPath::from(format!(
            "{}/{}",
            self.credential_index::<C>(account),
            id.simple()
        ))
    }

    async fn read_credential<C: Credential>(&self, id: Uuid) -> Result<Option<C>, AuthError> {
        match self
            .store
            .get_with_etag_bounded(
                &self.credential_path::<C>(id),
                CREDENTIAL_RECORD_BYTES as u64,
            )
            .await
        {
            Ok((body, _)) => {
                // Retired or malformed local records grant no authority. Storage
                // and native authority failures retain their source separately.
                let Ok(record) = serde_json::from_slice::<C>(&body) else {
                    return Ok(None);
                };
                let issued = record.issued();
                if !issued.current
                    || issued.id != id
                    || issued.account.is_nil()
                    || issued.context.validate_shape().is_err()
                {
                    return Ok(None);
                }
                Ok(Some(record))
            }
            Err(StorageError::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Reads an unexpired credential pinned to its current connection, binding
    /// and independent account and provisioning revisions.
    pub(super) async fn live_credential<C: Credential>(
        &self,
        id: Uuid,
    ) -> Result<Option<C>, AuthError> {
        let Some(record) = self.read_credential::<C>(id).await? else {
            return Ok(None);
        };
        let live = self.credential_live(record.issued()).await?;
        Ok(live.then_some(record))
    }

    pub(super) async fn owned_live_credential<C: Credential>(
        &self,
        account: Uuid,
        id: Uuid,
    ) -> Result<Option<C>, AuthError> {
        let Some(record) = self.read_credential::<C>(id).await? else {
            return Ok(None);
        };
        // Ownership precedes foreign source probes: another account's record
        // must remain indistinguishable from absence even if its authority fails.
        if !record.issued().owned_by(account) {
            return Ok(None);
        }
        let live = self.credential_live(record.issued()).await?;
        Ok(live.then_some(record))
    }

    async fn credential_live(&self, issued: Issued<'_>) -> Result<bool, AuthError> {
        if expired(issued.expires_at) {
            return Ok(false);
        }
        let identity = crate::cells::directory::IdentityKey {
            issuer: issued.issuer.to_owned(),
            subject: issued.subject.to_owned(),
        };
        let (account, provisioning) = tokio::try_join!(
            self.account_state(issued.account),
            self.validate_identity_context(issued.context, issued.account, &identity),
        )?;
        let Some(provisioning) = provisioning else {
            return Ok(false);
        };
        Ok(!account.suspended
            && account.revision == issued.account_revision
            && !provisioning.state.suspended(provisioning.required)
            && provisioning.state.revision() == issued.provisioning_revision)
    }

    async fn credential_ids<C: Credential>(
        &self,
        account: Uuid,
    ) -> Result<Vec<(Uuid, u64)>, AuthError> {
        let mut entries = self.store.list_stream(&self.credential_index::<C>(account));
        let mut ids = Vec::new();
        while let Some(entry) = entries.next().await {
            let entry = entry?;
            // Bound the listing even if the index was written past the cap.
            if ids.len() > MAX_PER_ACCOUNT {
                break;
            }
            if let Some(id) = entry
                .location
                .filename()
                .and_then(|name| Uuid::try_parse(name).ok())
            {
                let written = u64::try_from(entry.last_modified.timestamp()).unwrap_or(0);
                ids.push((id, written));
            }
        }
        Ok(ids)
    }

    /// Validates a new credential for an active account below the cap.
    pub(super) async fn issue<C: Credential>(
        &self,
        issuer: &CredentialIssuer<'_>,
        name: &str,
        lifetime_days: Option<u64>,
    ) -> Result<Issuance, AuthError> {
        let account_id = issuer.session.account;
        let identity = &issuer.session.identity;
        if account_id.is_nil() {
            return Err(AuthError::Invalid);
        }
        if !issuer.session.active() {
            return Err(AuthError::AccountChanged);
        }
        let name = name.trim();
        let lifetime = lifetime_days.unwrap_or(30);
        if name.is_empty()
            || name.chars().count() > MAX_NAME_CHARS
            || name.chars().any(char::is_control)
            || !(1..=MAX_LIFETIME_DAYS).contains(&lifetime)
        {
            return Err(AuthError::Invalid);
        }
        if self.credential_ids::<C>(account_id).await?.len() >= MAX_PER_ACCOUNT {
            return Err(AuthError::Busy);
        }
        // Keep the browser's pins even if a hold is resumed while this request
        // is in flight. Adopting fresh revisions would revive retired authority.
        let current = self.session_issuance(issuer.session).await?;
        if current != Some((issuer.account_revision, issuer.provisioning_revision)) {
            return Err(AuthError::AccountChanged);
        }
        let created_at = now_epoch()?;
        Ok(Issuance {
            id: Uuid::now_v7(),
            account: account_id,
            issuer: identity.issuer.clone(),
            subject: identity.subject.clone(),
            // The issuing session's display name, recorded as attribution
            // fallback; Directory profiles still supply public names.
            account_name: identity.name.chars().take(160).collect(),
            context: issuer.session.context.identity.clone(),
            name: name.to_owned(),
            created_at,
            expires_at: created_at + lifetime * DAY,
            account_revision: issuer.account_revision,
            provisioning_revision: issuer.provisioning_revision,
        })
    }

    pub(super) async fn store_credential<C: Credential>(
        &self,
        record: &C,
    ) -> Result<(), AuthError> {
        let issued = record.issued();
        if !issued.current
            || issued.account.is_nil()
            || issued.id.is_nil()
            || issued.context.validate_shape().is_err()
        {
            return Err(AuthError::Invalid);
        }
        let body = serde_json::to_vec(record)?;
        if body.len() > CREDENTIAL_RECORD_BYTES {
            return Err(AuthError::Invalid);
        }
        let index = self.credential_index_entry::<C>(issued.account, issued.id);
        self.store.create_strict(&index, Bytes::new()).await?;
        if let Err(error) = self
            .store
            .create_strict(&self.credential_path::<C>(issued.id), Bytes::from(body))
            .await
        {
            let _ = self.delete_if_present(&index).await;
            return Err(error.into());
        }
        Ok(())
    }

    /// The account's credentials, newest first.
    pub(super) async fn list_credentials<C: Credential>(
        &self,
        account: Uuid,
    ) -> Result<Vec<C>, AuthError> {
        let mut records = Vec::new();
        let now = now_epoch()?;
        for (id, written) in self.credential_ids::<C>(account).await? {
            match self.read_credential::<C>(id).await? {
                Some(record) if record.issued().owned_by(account) => records.push(record),
                // A creation that never published its record names no
                // credential. Collect it only after any in-flight creation.
                None if written + ORPHAN_GRACE_SECONDS < now => {
                    self.delete_if_present(&self.credential_index_entry::<C>(account, id))
                        .await?;
                }
                _ => {}
            }
        }
        records.sort_by_key(|record| std::cmp::Reverse(record.issued().created_at));
        Ok(records)
    }

    pub(super) async fn revoke_credential<C: Credential>(
        &self,
        account: Uuid,
        id: Uuid,
    ) -> Result<(), AuthError> {
        // Another account's credential is indistinguishable from an absent one.
        if let Some(record) = self.read_credential::<C>(id).await?
            && record.issued().owned_by(account)
        {
            // Deleting the record revokes the credential; the index follows.
            self.delete_if_present(&self.credential_path::<C>(id))
                .await?;
        }
        self.delete_if_present(&self.credential_index_entry::<C>(account, id))
            .await
    }
}

/// The account managing its credentials. Only an interactive browser session
/// qualifies, so a leaked credential cannot mint, list, or revoke others.
pub(super) async fn manager<'a>(
    server: &'a Server,
    principal: &'a Principal,
) -> Result<(&'a Authentication, CredentialIssuer<'a>), AuthError> {
    let auth = server.auth.as_ref().ok_or(AuthError::Invalid)?;
    let session = principal.user_session().ok_or(AuthError::Invalid)?;
    if session.context.identity.connection.owner
        != crate::cells::directory::connections::Owner::Platform
    {
        return Err(AuthError::Invalid);
    }
    let account = crate::repository::access::credential_account(server, principal)
        .await
        .map_err(|error| AuthError::Authority(Box::new(error)))?
        .ok_or(AuthError::AccountMissing)?;
    if account != session.account {
        return Err(AuthError::Invalid);
    }
    let (account_revision, provisioning_revision) = auth
        .state
        .session_issuance(session)
        .await?
        .ok_or(AuthError::Invalid)?;
    Ok((
        auth,
        CredentialIssuer {
            session,
            account_revision,
            provisioning_revision,
        },
    ))
}

#[cfg(test)]
mod tests;
