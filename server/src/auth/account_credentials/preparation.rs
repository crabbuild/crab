use super::*;
use futures_util::StreamExt;

#[derive(Default)]
pub(in crate::auth) struct Scan {
    family: usize,
    objects: Option<crab_storage::StorageObjectStream>,
    pending: Option<ObjectPath>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PreparationRecord {
    pub(super) format: u32,
    key_check: [u8; 32],
    pub(super) state: super::super::accounts::audit::Preparation,
}

#[derive(Debug, thiserror::Error)]
#[error("credential preparation blocked ({reason}); family={family:?}; credential={id:?}")]
pub(crate) struct Problem {
    pub(crate) reason: &'static str,
    pub(crate) family: Family,
    pub(crate) id: Option<Uuid>,
}

fn blocked(reason: &'static str, family: Family, id: Option<Uuid>) -> AuthError {
    AuthError::CredentialPreparationIssue(Box::new(Problem { reason, family, id }))
}

// Retired bytes are admitted only by stopped-writer preparation. In particular,
// a missing index cannot distinguish a live orphan from a late post-revoke PUT.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Legacy {
    format: u32,
    id: Uuid,
    issuer: String,
    subject: String,
    account_name: String,
    name: String,
    created_at: u64,
    expires_at: u64,
    account_revision: u64,
    digest: Option<String>,
    salt: Option<String>,
    scopes: Option<std::collections::BTreeSet<super::super::personal_tokens::Scope>>,
    scope: Option<super::super::s3_keys::Scope>,
}

impl Authentication {
    pub(super) fn credential_preparation_path(&self) -> ObjectPath {
        ObjectPath::from(format!(
            "{}/security-audit/account-credentials-v2",
            self.state.prefix
        ))
    }

    fn credential_key_check(&self) -> Result<[u8; 32], AuthError> {
        let key = self
            .credential_key
            .as_ref()
            .ok_or(AuthError::CredentialPreparation)?;
        Ok(
            *blake3::keyed_hash(key, b"crab account credential preparation key check v2")
                .as_bytes(),
        )
    }

    async fn credential_preparation_record(
        &self,
    ) -> Result<Option<(PreparationRecord, ETag)>, AuthError> {
        let check = self.credential_key_check()?;
        match self
            .state
            .store
            .get_with_etag_bounded(&self.credential_preparation_path(), 1024)
            .await
        {
            Ok((body, etag)) => {
                let record: PreparationRecord = serde_json::from_slice(&body)?;
                if record.format != 2
                    || !matches!(
                        record.state,
                        super::super::accounts::audit::Preparation::Preparing
                            | super::super::accounts::audit::Preparation::Ready
                    )
                    || blake3::Hash::from_bytes(record.key_check) != blake3::Hash::from_bytes(check)
                {
                    return Err(AuthError::CredentialPreparation);
                }
                Ok(Some((record, etag)))
            }
            Err(StorageError::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) async fn credential_preparation(
        &self,
    ) -> Result<super::super::accounts::audit::Preparation, AuthError> {
        Ok(self.credential_preparation_record().await?.map_or(
            super::super::accounts::audit::Preparation::Missing,
            |(record, _)| record.state,
        ))
    }

    pub(in crate::auth) async fn require_credential_preparation(&self) -> Result<(), AuthError> {
        if self.credential_preparation().await? != super::super::accounts::audit::Preparation::Ready
        {
            return Err(AuthError::CredentialPreparation);
        }
        self.state
            .credentials_prepared
            .store(true, Ordering::Release);
        Ok(())
    }

    pub(crate) async fn prepare_credentials(
        &self,
    ) -> Result<super::super::accounts::audit::Preparation, AuthError> {
        use super::super::accounts::audit::Preparation;
        if self.account_audit_preparation().await? != Preparation::Ready {
            return Err(AuthError::AuditPending);
        }
        if self.credential_preparation_record().await?.is_none() {
            let record = PreparationRecord {
                format: 2,
                key_check: self.credential_key_check()?,
                state: Preparation::Preparing,
            };
            match self
                .state
                .store
                .create_strict(&self.credential_preparation_path(), encoded(&record, 1024)?)
                .await
            {
                Ok(()) | Err(StorageError::StateConflict { .. }) => (),
                Err(error) => return Err(error.into()),
            }
        }
        let (mut record, checkpoint) = self
            .credential_preparation_record()
            .await?
            .ok_or(AuthError::CredentialPreparation)?;
        if record.state == Preparation::Ready {
            return Ok(Preparation::Ready);
        }
        let mut scan = self
            .state
            .credential_preparation_scan
            .try_lock()
            .map_err(|_| AuthError::Busy)?;
        if scan.family == 4 {
            record.state = Preparation::Ready;
            self.state
                .store
                .update(
                    &self.credential_preparation_path(),
                    encoded(&record, 1024)?,
                    checkpoint,
                )
                .await?;
            *scan = Scan::default();
            return Ok(Preparation::Ready);
        }
        let family = if scan.family % 2 == 0 {
            Family::PersonalToken
        } else {
            Family::S3Key
        };
        let materials = scan.family < 2;
        let prefix = if materials {
            format!("{}/{}", self.state.prefix, family.records())
        } else {
            format!("{}/{}", self.state.prefix, family.index().0)
        };
        if scan.pending.is_none() {
            let objects = scan
                .objects
                .get_or_insert_with(|| self.state.store.list_stream(&ObjectPath::from(prefix)));
            match objects.next().await {
                None => {
                    scan.objects = None;
                    scan.family += 1;
                    return Ok(Preparation::Preparing);
                }
                Some(Ok(meta)) => scan.pending = Some(meta.location),
                Some(Err(error)) => {
                    scan.objects = None;
                    return Err(error.into());
                }
            }
        }
        // Retain the selected path before any conversion await. Cancellation
        // must not let an unconverted item disappear behind the stream cursor.
        let path = scan
            .pending
            .as_ref()
            .ok_or(AuthError::CredentialIntegrity)?
            .clone();
        let result = if materials {
            self.prepare_credential_material(family, &path).await
        } else {
            self.prepare_credential_index(family, &path).await
        };
        if result.is_err() {
            scan.objects = None;
        }
        scan.pending = None;
        result?;
        Ok(Preparation::Preparing)
    }

    async fn prepare_credential_material(
        &self,
        family: Family,
        path: &ObjectPath,
    ) -> Result<(), AuthError> {
        let (body, checkpoint) = self
            .state
            .store
            .get_with_etag_bounded(path, MAX_MATERIAL as u64)
            .await?;
        let value: serde_json::Value = serde_json::from_slice(&body)?;
        if value.get("format").and_then(serde_json::Value::as_u64) == Some(2) {
            let material: Material = serde_json::from_slice(&body)?;
            material.bytes()?;
            if material.family != family || self.state.material_path(family, material.id) != *path {
                return Err(blocked(
                    "material identity mismatch",
                    family,
                    Some(material.id),
                ));
            }
            let (primary, _) = self
                .state
                .primary(family, material.id)
                .await?
                .ok_or_else(|| blocked("material has no authority", family, Some(material.id)))?;
            if primary.material_digest != Some(*blake3::hash(&body).as_bytes()) {
                return Err(blocked(
                    "material binding mismatch",
                    family,
                    Some(material.id),
                ));
            }
            if primary.phase == CredentialRequestState::Active {
                self.state.require_inventory(&primary).await?;
                primary.reserve_revoke()?;
            }
            return Ok(());
        }
        let old: Legacy = serde_json::from_slice(&body)?;
        if old.format != 1 || old.id.is_nil() || self.state.material_path(family, old.id) != *path {
            return Err(blocked(
                "unknown legacy format or identity",
                family,
                Some(old.id),
            ));
        }
        let target = IdentityKey {
            issuer: old.issuer,
            subject: old.subject,
        };
        target
            .validate()
            .map_err(|_| blocked("invalid legacy account", family, Some(old.id)))?;
        let leaf = ObjectPath::from(format!(
            "{}/{}",
            self.state.index_prefix(&target, family),
            old.id.simple()
        ));
        match self.state.store.get_with_etag_bounded(&leaf, 0).await {
            Ok(_) => (),
            Err(StorageError::NotFound { .. }) => {
                return Err(blocked(
                    "unindexed legacy material requires explicit review or revocation",
                    family,
                    Some(old.id),
                ));
            }
            Err(error) => return Err(error.into()),
        }
        let (scope, secret) = match family {
            Family::PersonalToken if old.salt.is_none() && old.scope.is_none() => {
                let scopes = old
                    .scopes
                    .ok_or_else(|| blocked("missing legacy scope", family, Some(old.id)))?;
                let digest =
                    blake3::Hash::from_hex(old.digest.as_deref().ok_or(AuthError::Invalid)?)
                        .map_err(|_| blocked("invalid legacy digest", family, Some(old.id)))?;
                (
                    Scope::PersonalToken(scopes),
                    SecretMaterial::PersonalToken {
                        digest: *digest.as_bytes(),
                    },
                )
            }
            Family::S3Key if old.digest.is_none() && old.scopes.is_none() => {
                let salt = old.salt.ok_or(AuthError::Invalid)?;
                blake3::Hash::from_hex(&salt)
                    .map_err(|_| blocked("invalid legacy salt", family, Some(old.id)))?;
                (
                    Scope::S3Key(old.scope.ok_or(AuthError::Invalid)?),
                    SecretMaterial::S3Key { salt },
                )
            }
            _ => return Err(blocked("mixed legacy family fields", family, Some(old.id))),
        };
        if target.issuer != self.issuer() {
            return Err(blocked(
                "legacy issuer differs from configured issuer",
                family,
                Some(old.id),
            ));
        }
        let material = Material {
            format: 2,
            id: old.id,
            family,
            secret,
        }
        .bytes()?;
        if let Some((existing, _)) = self.state.primary(family, old.id).await? {
            let same_admission = matches!(existing.origin, Origin::Prepared { original_digest, .. } if original_digest == *blake3::hash(&body).as_bytes())
                && existing.target == target
                && existing.scope == scope
                && existing.name == old.name
                && existing.material_digest == Some(*blake3::hash(&material).as_bytes())
                && existing.revision == 0
                && existing.outbox.is_empty()
                && existing.facts.as_ref().is_some_and(|facts| {
                    facts.account_revision == old.account_revision
                        && facts.account_name == old.account_name
                        && facts.created_at == old.created_at
                        && facts.expires_at == old.expires_at
                        && facts.sign_in_id.is_none()
                });
            if !same_admission {
                return Err(blocked("prepared authority differs", family, Some(old.id)));
            }
            if existing.phase == CredentialRequestState::Active {
                self.state.require_inventory(&existing).await?;
            }
            self.state.store.update(path, material, checkpoint).await?;
            return Ok(());
        }
        let account = self
            .state
            .account_state(&target.issuer, &target.subject)
            .await?;
        let denial = if account.suspended || account.revision != old.account_revision {
            Some(audit::CredentialRevocation::AccountChanged)
        } else if old.expires_at <= now_epoch()? {
            Some(audit::CredentialRevocation::Expired)
        } else {
            None
        };
        let live = denial.is_none();
        let generation = if live {
            self.state
                .reserve_index(&target, family, old.id)
                .await
                .map_err(|error| match error {
                    AuthError::CredentialCapacity => blocked(
                        "more than fifty valid legacy credentials",
                        family,
                        Some(old.id),
                    ),
                    other => other,
                })?
        } else {
            self.state.ensure_index(&target, family).await?
        };
        let primary = Primary {
            format: 2,
            id: old.id,
            target,
            family,
            origin: Origin::Prepared {
                original_digest: *blake3::hash(&body).as_bytes(),
                denial,
            },
            name: old.name,
            scope,
            facts: Some(Facts {
                account_revision: old.account_revision,
                account_name: old.account_name,
                created_at: old.created_at,
                expires_at: old.expires_at,
                sign_in_id: None,
            }),
            phase: if live {
                CredentialRequestState::Active
            } else {
                CredentialRequestState::Revoked
            },
            material_digest: Some(*blake3::hash(&material).as_bytes()),
            index_generation: Some(generation),
            cancellation: None,
            revision: 0,
            outbox: Vec::new(),
        };
        if live {
            primary.reserve_revoke()?;
        }
        // Persist the exact migration admission before replacing legacy bytes.
        // A crash can retry only the same original body and desired authority.
        match self
            .state
            .store
            .create_strict(&self.state.primary_path(family, old.id), primary.bytes()?)
            .await
        {
            Ok(()) => (),
            Err(StorageError::StateConflict { .. }) => {
                let (existing, _) = self
                    .state
                    .primary(family, old.id)
                    .await?
                    .ok_or(AuthError::CredentialIntegrity)?;
                if existing != primary {
                    return Err(blocked("prepared authority differs", family, Some(old.id)));
                }
            }
            Err(error) => return Err(error.into()),
        }
        self.state.store.update(path, material, checkpoint).await?;
        Ok(())
    }

    async fn prepare_credential_index(
        &self,
        family: Family,
        path: &ObjectPath,
    ) -> Result<(), AuthError> {
        if path.filename() == Some("index.json") {
            let (body, _) = self
                .state
                .store
                .get_with_etag_bounded(path, MAX_INDEX as u64)
                .await?;
            let index: Index = serde_json::from_slice(&body)?;
            index.bytes()?;
            if index.family != family || self.state.index_path(&index.target, family) != *path {
                return Err(blocked("index identity mismatch", family, None));
            }
            for id in &index.ids {
                let (primary, _) = self.state.primary(family, *id).await?.ok_or_else(|| {
                    blocked("index reservation has no authority", family, Some(*id))
                })?;
                if primary.target != index.target
                    || primary.phase == CredentialRequestState::Active
                        && primary.index_generation != Some(index.generation)
                {
                    return Err(blocked(
                        "index reservation differs from authority",
                        family,
                        Some(*id),
                    ));
                }
            }
            return Ok(());
        }
        let id = path
            .filename()
            .and_then(|name| Uuid::parse_str(name).ok())
            .ok_or_else(|| blocked("unknown index entry", family, None))?;
        self.state.store.get_with_etag_bounded(path, 0).await?;
        // All material families completed before leaf retirement. A missing
        // material is denied, not a grant inferred from an old empty index.
        if let Some((primary, _)) = self.state.primary(family, id).await? {
            let expected = ObjectPath::from(format!(
                "{}/{}",
                self.state.index_prefix(&primary.target, family),
                id.simple()
            ));
            if expected != *path {
                return Err(AuthError::CredentialIntegrity);
            }
        }
        self.state.delete_if_present(path).await
    }
}

impl AuthState {
    pub(super) async fn ensure_index(
        &self,
        target: &IdentityKey,
        family: Family,
    ) -> Result<Uuid, AuthError> {
        for _ in 0..super::super::STATE_CAS_ATTEMPTS {
            if let Some((index, _)) = self.index(target, family).await? {
                return Ok(index.generation);
            }
            let index = Index {
                format: 2,
                target: target.clone(),
                family,
                generation: Uuid::new_v4(),
                revision: 0,
                ids: Default::default(),
            };
            match self
                .store
                .create_strict(&self.index_path(target, family), index.bytes()?)
                .await
            {
                Ok(()) => return Ok(index.generation),
                Err(StorageError::StateConflict { .. }) => (),
                Err(error) => return Err(error.into()),
            }
        }
        Err(AuthError::CredentialConflict)
    }
}
