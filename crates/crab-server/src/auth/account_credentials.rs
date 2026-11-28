//! Storage shared by the credentials an account issues to itself.
//!
//! Each credential is one record plus an entry in its account's index. The
//! index entry is written first, so a crash never leaves a usable credential
//! that its account cannot list or revoke. Issuance pins the account revision:
//! suspension or a provisioning change revokes every credential for good.

use bytes::Bytes;
use crab_storage::StorageError;
use futures_util::StreamExt;
use object_store::path::Path as ObjectPath;
use serde::{Serialize, de::DeserializeOwned};
use uuid::Uuid;

use super::{AuthError, AuthState, Authentication, Identity, Principal, now_epoch};
use crate::server::Server;

const MAX_PER_ACCOUNT: usize = 50;
const MAX_NAME_CHARS: usize = 100;
const MAX_LIFETIME_DAYS: u64 = 366;
const DAY: u64 = 24 * 60 * 60;
const ORPHAN_GRACE_SECONDS: u64 = 10 * 60;

/// One family of stored credentials. The names form its storage layout.
pub(super) trait Credential: Serialize + DeserializeOwned {
    /// Directory holding one record per credential.
    const RECORDS: &'static str;
    /// Directory holding each account's index.
    const INDEX: &'static str;
    /// Hash context naming an account's index directory.
    const INDEX_CONTEXT: &'static str;

    fn issued(&self) -> Issued<'_>;
}

/// The issuance facts of a stored record that every use checks.
pub(super) struct Issued<'a> {
    /// Whether the record is in its family's current format.
    pub(super) current: bool,
    pub(super) id: Uuid,
    pub(super) issuer: &'a str,
    pub(super) subject: &'a str,
    pub(super) created_at: u64,
    pub(super) expires_at: u64,
    pub(super) account_revision: u64,
}

impl Issued<'_> {
    fn owned_by(&self, identity: &Identity) -> bool {
        self.issuer == identity.issuer && self.subject == identity.subject
    }
}

/// A validated new credential, before its family adds its own fields.
pub(super) struct Issuance {
    pub(super) id: Uuid,
    pub(super) issuer: String,
    pub(super) subject: String,
    pub(super) account_name: String,
    pub(super) name: String,
    pub(super) created_at: u64,
    pub(super) expires_at: u64,
    pub(super) account_revision: u64,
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

    fn credential_index<C: Credential>(&self, issuer: &str, subject: &str) -> ObjectPath {
        let mut digest = blake3::Hasher::new_derive_key(C::INDEX_CONTEXT);
        digest.update(&(issuer.len() as u64).to_le_bytes());
        digest.update(issuer.as_bytes());
        digest.update(subject.as_bytes());
        ObjectPath::from(format!(
            "{}/{}/{}/",
            self.prefix,
            C::INDEX,
            digest.finalize().to_hex()
        ))
    }

    fn credential_index_entry<C: Credential>(
        &self,
        issuer: &str,
        subject: &str,
        id: Uuid,
    ) -> ObjectPath {
        ObjectPath::from(format!(
            "{}/{}",
            self.credential_index::<C>(issuer, subject),
            id.simple()
        ))
    }

    async fn read_credential<C: Credential>(&self, id: Uuid) -> Result<Option<C>, AuthError> {
        match self
            .store
            .get_with_etag_bounded(&self.credential_path::<C>(id), 8 * 1024)
            .await
        {
            Ok((body, _)) => {
                let record: C = serde_json::from_slice(&body)?;
                let issued = record.issued();
                if !issued.current || issued.id != id {
                    return Err(AuthError::Invalid);
                }
                Ok(Some(record))
            }
            Err(StorageError::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Reads a credential that may act now: unexpired, issued by `issuer`,
    /// and pinned to its account's current, unsuspended revision. Only
    /// storage failures are errors, so callers can tell them from refusals.
    pub(super) async fn live_credential<C: Credential>(
        &self,
        issuer: &str,
        id: Uuid,
    ) -> Result<Option<C>, AuthError> {
        let record: C = match self.read_credential(id).await {
            Ok(Some(record)) => record,
            Ok(None) | Err(AuthError::Invalid | AuthError::Json(_)) => return Ok(None),
            Err(error) => return Err(error),
        };
        let issued = record.issued();
        if issued.issuer != issuer || expired(issued.expires_at) {
            return Ok(None);
        }
        let account = self.account_state(issued.issuer, issued.subject).await?;
        let live = !account.suspended && account.revision == issued.account_revision;
        Ok(live.then_some(record))
    }

    async fn credential_ids<C: Credential>(
        &self,
        issuer: &str,
        subject: &str,
    ) -> Result<Vec<(Uuid, u64)>, AuthError> {
        let mut entries = self
            .store
            .list_stream(&self.credential_index::<C>(issuer, subject));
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
        identity: &Identity,
        name: &str,
        lifetime_days: Option<u64>,
    ) -> Result<Issuance, AuthError> {
        let account = self
            .account_state(&identity.issuer, &identity.subject)
            .await?;
        if account.suspended {
            return Err(AuthError::Suspended);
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
        if self
            .credential_ids::<C>(&identity.issuer, &identity.subject)
            .await?
            .len()
            >= MAX_PER_ACCOUNT
        {
            return Err(AuthError::Busy);
        }
        let created_at = now_epoch()?;
        Ok(Issuance {
            id: Uuid::now_v7(),
            issuer: identity.issuer.clone(),
            subject: identity.subject.clone(),
            // The issuing session's display name, recorded as attribution
            // fallback; Directory profiles still supply public names.
            account_name: identity.name.chars().take(160).collect(),
            name: name.to_owned(),
            created_at,
            expires_at: created_at + lifetime * DAY,
            account_revision: account.revision,
        })
    }

    pub(super) async fn store_credential<C: Credential>(
        &self,
        record: &C,
    ) -> Result<(), AuthError> {
        let issued = record.issued();
        let index = self.credential_index_entry::<C>(issued.issuer, issued.subject, issued.id);
        self.store.create_strict(&index, Bytes::new()).await?;
        if let Err(error) = self
            .store
            .create_strict(
                &self.credential_path::<C>(issued.id),
                Bytes::from(serde_json::to_vec(record)?),
            )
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
        identity: &Identity,
    ) -> Result<Vec<C>, AuthError> {
        let mut records = Vec::new();
        let now = now_epoch()?;
        for (id, written) in self
            .credential_ids::<C>(&identity.issuer, &identity.subject)
            .await?
        {
            match self.read_credential::<C>(id).await? {
                Some(record) if record.issued().owned_by(identity) => records.push(record),
                // A creation that never published its record names no
                // credential. Collect it only after any in-flight creation.
                None if written + ORPHAN_GRACE_SECONDS < now => {
                    self.delete_if_present(&self.credential_index_entry::<C>(
                        &identity.issuer,
                        &identity.subject,
                        id,
                    ))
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
        identity: &Identity,
        id: Uuid,
    ) -> Result<(), AuthError> {
        // Another account's credential is indistinguishable from an absent one.
        if let Some(record) = self.read_credential::<C>(id).await?
            && record.issued().owned_by(identity)
        {
            // Deleting the record revokes the credential; the index follows.
            self.delete_if_present(&self.credential_path::<C>(id))
                .await?;
        }
        self.delete_if_present(&self.credential_index_entry::<C>(
            &identity.issuer,
            &identity.subject,
            id,
        ))
        .await
    }
}

/// The account managing its credentials. Only an interactive browser session
/// qualifies, so a leaked credential cannot mint, list, or revoke others.
pub(super) fn manager<'a>(
    server: &'a Server,
    principal: &Principal,
) -> Result<(&'a Authentication, Identity), AuthError> {
    let auth = server.auth.as_ref().ok_or(AuthError::Invalid)?;
    if !principal.has_browser_session() {
        return Err(AuthError::Invalid);
    }
    Ok((auth, principal.identity().ok_or(AuthError::Invalid)?))
}
