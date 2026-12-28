use super::*;

pub(in crate::auth) struct IssuedCredential {
    pub(in crate::auth) summary: Summary,
    pub(in crate::auth) secret: String,
}

pub(in crate::auth) enum Creation {
    Issued(IssuedCredential),
    Existing(AccountCredentialRequestStatus),
}

impl Authentication {
    pub(super) fn credential_id(
        &self,
        target: &IdentityKey,
        family: Family,
        request: Uuid,
    ) -> Result<Uuid, AuthError> {
        let key = self
            .credential_key
            .as_ref()
            .ok_or(AuthError::CredentialPreparation)?;
        let mut hash = blake3::Hasher::new_keyed(key);
        for part in [
            target.issuer.as_bytes(),
            target.subject.as_bytes(),
            family.records().as_bytes(),
            request.as_bytes(),
        ] {
            hash.update(&(part.len() as u64).to_le_bytes());
            hash.update(part);
        }
        let mut bytes = [0; 16];
        bytes.copy_from_slice(&hash.finalize().as_bytes()[..16]);
        Ok(uuid::Builder::from_custom_bytes(bytes).into_uuid())
    }

    /// The credential with this identifier, if it is still in force.
    pub(in crate::auth) async fn live_credential(
        &self,
        family: Family,
        id: Uuid,
    ) -> Result<Option<LiveCredential>, AuthError> {
        in_time(|| self.read_live_credential(family, id)).await
    }

    async fn read_live_credential(
        &self,
        family: Family,
        id: Uuid,
    ) -> Result<Option<LiveCredential>, AuthError> {
        let prepared = self.require_credential_preparation();
        let credential = self.state.live_credential(self.issuer(), family, id);
        if !self.state.credentials_prepared.load(Ordering::Acquire) {
            // Preparation may still end this credential. Once done, it stays done.
            prepared.await?;
            return credential.await;
        }
        let (prepared, credential) = tokio::join!(prepared, credential);
        prepared?;
        credential
    }

    pub(in crate::auth) async fn credential_status(
        &self,
        identity: &Identity,
        input: &Input,
    ) -> Result<AccountCredentialRequestStatus, AuthError> {
        self.require_credential_preparation().await?;
        let target = identity_key(identity);
        let id = self.credential_id(&target, input.scope.family(), input.request_id)?;
        let mut observed = false;
        for _ in 0..super::super::STATE_CAS_ATTEMPTS {
            let Some((primary, checkpoint)) = self.state.primary(input.scope.family(), id).await?
            else {
                if observed {
                    return Err(AuthError::CredentialIntegrity);
                }
                return Ok(AccountCredentialRequestStatus {
                    request_id: input.request_id,
                    credential_id: id,
                    state: CredentialRequestState::Absent,
                });
            };
            observed = true;
            primary.matches(&target, input)?;
            if primary.phase == CredentialRequestState::Pending
                && let Some(reason) = self.state.credential_retirement_reason(&primary).await?
            {
                self.state
                    .revoke_credential(
                        &target,
                        primary.family,
                        id,
                        Initiator::CredentialMaintenance,
                        reason,
                    )
                    .await?;
                continue;
            }
            if primary.phase != CredentialRequestState::Active {
                if primary.phase == CredentialRequestState::Revoked {
                    // Another replica may have revoked it a moment ago.
                    revocation_settled().await;
                }
                return Ok(AccountCredentialRequestStatus {
                    request_id: input.request_id,
                    credential_id: id,
                    state: primary.phase,
                });
            }
            // Status must not turn corrupt inventory/material into an apparently
            // resolved outcome. Ordinary verification still denies dead grants
            // without needing their material, and never writes on reads.
            let bindings = async {
                self.state.require_inventory(&primary).await?;
                self.state.bound_material(&primary).await?;
                Ok::<_, AuthError>(())
            }
            .await;
            if let Err(error) = bindings {
                let (_, current) = self
                    .state
                    .primary(primary.family, id)
                    .await?
                    .ok_or(AuthError::CredentialIntegrity)?;
                // A concurrent negative may legitimately collect its children.
                // Retry the changed primary; unchanged corruption stays visible.
                if current != checkpoint {
                    continue;
                }
                return Err(error);
            }
            if let Some(reason) = self.state.credential_retirement_reason(&primary).await? {
                self.state
                    .revoke_credential(
                        &target,
                        primary.family,
                        id,
                        Initiator::CredentialMaintenance,
                        reason,
                    )
                    .await?;
                continue;
            }
            let (_, current) = self
                .state
                .primary(primary.family, id)
                .await?
                .ok_or(AuthError::CredentialIntegrity)?;
            if current == checkpoint {
                return Ok(AccountCredentialRequestStatus {
                    request_id: input.request_id,
                    credential_id: id,
                    state: CredentialRequestState::Active,
                });
            }
        }
        Err(AuthError::Busy)
    }

    pub(in crate::auth) async fn issue_credential(
        &self,
        identity: &Identity,
        session: &Session,
        input: Input,
        material: impl FnOnce(Uuid) -> (SecretMaterial, String),
    ) -> Result<Creation, AuthError> {
        self.require_credential_preparation().await?;
        let target = identity_key(identity);
        if identity_key(&session.identity) != target {
            return Err(AuthError::Invalid);
        }
        let family = input.scope.family();
        let id = self.credential_id(&target, family, input.request_id)?;
        if let Some((existing, _)) = self.state.primary(family, id).await? {
            existing.matches(&target, &input)?;
            return Ok(Creation::Existing(
                self.credential_status(identity, &input).await?,
            ));
        }
        let account_revision = self
            .verified_account_revision(session)
            .await
            .ok_or(AuthError::Invalid)?;
        if session.sign_in_id != input.expected_sign_in_id
            || identity_key(&session.identity) != target
        {
            return Err(AuthError::CredentialConflict);
        }
        let created_at = now_epoch()?;
        let mut primary = Primary {
            format: 2,
            id,
            target: target.clone(),
            family,
            origin: Origin::Request {
                digest: request_digest(&target, &input)?,
                input: input.clone(),
            },
            name: input.name.clone(),
            scope: input.scope.clone(),
            facts: Some(Facts {
                account_revision,
                account_name: identity.name.chars().take(160).collect(),
                created_at,
                expires_at: created_at
                    .checked_add(input.expires_in_days * DAY)
                    .ok_or(AuthError::Invalid)?,
                sign_in_id: Some(session.sign_in_id),
            }),
            phase: CredentialRequestState::Pending,
            material_digest: None,
            index_generation: None,
            cancellation: None,
            revision: 0,
            outbox: Vec::new(),
        };
        // Capacity is checked before even Pending exists. Only the acknowledged
        // create winner obtains the CAS token and generates any secret material.
        let mut reserved = primary.clone();
        reserved.phase = CredentialRequestState::Active;
        reserved.material_digest = Some([255; 32]);
        reserved.index_generation = Some(Uuid::from_u128(u128::MAX));
        reserved.push(
            Initiator::Browser {
                sign_in_id: session.sign_in_id,
            },
            reserved.issued_change()?,
        )?;
        reserved.reserve_revoke()?;
        let checkpoint = match self
            .state
            .store
            .create_strict_with_etag(&self.state.primary_path(family, id), primary.bytes()?)
            .await
        {
            Ok(etag) => etag,
            Err(StorageError::StateConflict { .. }) => {
                return Ok(Creation::Existing(
                    self.credential_status(identity, &input).await?,
                ));
            }
            Err(error) => return Err(AuthError::CredentialUncertain(Box::new(error.into()))),
        };
        let generation = self.state.reserve_index(&target, family, id).await?;
        let (secret_material, secret) = material(id);
        let body = Material {
            format: 2,
            id,
            family,
            secret: secret_material,
        }
        .bytes()?;
        // An uncertain child PUT retains its primary and reservation. Neither
        // an error nor elapsed time proves that the child cannot still arrive.
        self.state
            .store
            .create_strict(&self.state.material_path(family, id), body.clone())
            .await
            .map_err(|error| AuthError::CredentialUncertain(Box::new(error.into())))?;
        primary.phase = CredentialRequestState::Active;
        primary.index_generation = Some(generation);
        primary.material_digest = Some(*blake3::hash(&body).as_bytes());
        primary.push(
            Initiator::Browser {
                sign_in_id: session.sign_in_id,
            },
            primary.issued_change()?,
        )?;
        primary.reserve_revoke()?;
        let activation = self
            .state
            .store
            .update(
                &self.state.primary_path(family, id),
                primary.bytes()?,
                checkpoint,
            )
            .await;
        if let Err(error) = activation {
            let proved = self
                .state
                .primary(family, id)
                .await
                .ok()
                .flatten()
                .is_some_and(|(current, _)| {
                    current.phase == CredentialRequestState::Active
                        && current.origin == primary.origin
                        && current.facts == primary.facts
                        && current.material_digest == primary.material_digest
                        && current.index_generation == primary.index_generation
                        && current.revision == primary.revision
                });
            if !proved {
                return Err(AuthError::CredentialUncertain(Box::new(error.into())));
            }
        }
        Ok(Creation::Issued(IssuedCredential {
            summary: primary.summary()?,
            secret,
        }))
    }

    pub(in crate::auth) async fn cancel_credential(
        &self,
        identity: &Identity,
        session: &Session,
        input: &Input,
    ) -> Result<AccountCredentialRequestStatus, AuthError> {
        self.require_credential_preparation().await?;
        self.verified_account_revision(session)
            .await
            .ok_or(AuthError::Invalid)?;
        let target = identity_key(identity);
        if identity_key(&session.identity) != target {
            return Err(AuthError::Invalid);
        }
        let family = input.scope.family();
        let id = self.credential_id(&target, family, input.request_id)?;
        for _ in 0..super::super::STATE_CAS_ATTEMPTS {
            let Some((primary, _)) = self.state.primary(family, id).await? else {
                let primary = Primary {
                    format: 2,
                    id,
                    target: target.clone(),
                    family,
                    origin: Origin::Request {
                        input: input.clone(),
                        digest: request_digest(&target, input)?,
                    },
                    name: input.name.clone(),
                    scope: input.scope.clone(),
                    facts: None,
                    phase: CredentialRequestState::Cancelled,
                    material_digest: None,
                    index_generation: None,
                    cancellation: Some(Cancellation::browser(session.sign_in_id)?),
                    revision: 1,
                    outbox: Vec::new(),
                };
                match self
                    .state
                    .store
                    .create_strict(&self.state.primary_path(family, id), primary.bytes()?)
                    .await
                {
                    Ok(()) => {
                        return Ok(AccountCredentialRequestStatus {
                            request_id: input.request_id,
                            credential_id: id,
                            state: CredentialRequestState::Cancelled,
                        });
                    }
                    Err(StorageError::StateConflict { .. }) => continue,
                    Err(error) => {
                        return Err(AuthError::CredentialUncertain(Box::new(error.into())));
                    }
                }
            };
            primary.matches(&target, input)?;
            self.state
                .revoke_credential(
                    &target,
                    family,
                    id,
                    Initiator::Browser {
                        sign_in_id: session.sign_in_id,
                    },
                    audit::CredentialRevocation::Explicit,
                )
                .await?;
            let phase = self
                .state
                .primary(family, id)
                .await?
                .ok_or(AuthError::CredentialIntegrity)?
                .0
                .phase;
            if phase == CredentialRequestState::Revoked {
                revocation_settled().await;
            }
            return Ok(AccountCredentialRequestStatus {
                request_id: input.request_id,
                credential_id: id,
                state: phase,
            });
        }
        Err(AuthError::CredentialConflict)
    }

    pub(in crate::auth) async fn delete_credential(
        &self,
        identity: &Identity,
        session: &Session,
        family: Family,
        id: Uuid,
    ) -> Result<(), AuthError> {
        if identity_key(&session.identity) != identity_key(identity) {
            return Err(AuthError::Invalid);
        }
        self.verified_account_revision(session)
            .await
            .ok_or(AuthError::Invalid)?;
        self.state
            .revoke_credential(
                &identity_key(identity),
                family,
                id,
                Initiator::Browser {
                    sign_in_id: session.sign_in_id,
                },
                audit::CredentialRevocation::Explicit,
            )
            .await?;
        revocation_settled().await;
        Ok(())
    }

    pub(in crate::auth) async fn credential_inventory(
        &self,
        identity: &Identity,
        family: Family,
    ) -> Result<Option<Inventory>, AuthError> {
        self.require_credential_preparation().await?;
        let target = identity_key(identity);
        let Some((index, _)) = self.state.index(&target, family).await? else {
            return Ok(None);
        };
        let mut inventory = Inventory {
            issued: Vec::new(),
            pending: Vec::new(),
        };
        for id in &index.ids {
            let (primary, _) = self
                .state
                .primary(family, *id)
                .await?
                .ok_or(AuthError::CredentialIntegrity)?;
            if primary.target != target {
                return Err(AuthError::CredentialIntegrity);
            }
            match primary.phase {
                CredentialRequestState::Active => {
                    if primary.index_generation != Some(index.generation) {
                        return Err(AuthError::CredentialIntegrity);
                    }
                    inventory.issued.push(primary.summary()?);
                }
                CredentialRequestState::Pending => inventory.pending.push(primary.summary()?),
                _ => (),
            }
        }
        inventory
            .issued
            .sort_by_key(|item| std::cmp::Reverse(item.created_at));
        inventory
            .pending
            .sort_by_key(|item| std::cmp::Reverse(item.created_at));
        Ok(Some(inventory))
    }
}

impl Primary {
    fn matches(&self, target: &IdentityKey, input: &Input) -> Result<(), AuthError> {
        if self.target != *target
            || self.family != input.scope.family()
            || !matches!(&self.origin, Origin::Request { input: captured, digest } if captured == input && request_digest(target, input).is_ok_and(|value| value == *digest))
        {
            return Err(AuthError::CredentialConflict);
        }
        Ok(())
    }

    fn require_listed(&self, index: Option<(Index, ETag)>) -> Result<(), AuthError> {
        let (index, _) = index.ok_or(AuthError::CredentialIntegrity)?;
        if !index.ids.contains(&self.id) || self.index_generation != Some(index.generation) {
            return Err(AuthError::CredentialIntegrity);
        }
        Ok(())
    }

    fn retirement_reason(
        &self,
        account: &AccountState,
    ) -> Result<Option<audit::CredentialRevocation>, AuthError> {
        let facts = self.facts.as_ref().ok_or(AuthError::CredentialIntegrity)?;
        if account.suspended || account.revision != facts.account_revision {
            return Ok(Some(audit::CredentialRevocation::AccountChanged));
        }
        Ok((facts.expires_at <= now_epoch()?).then_some(audit::CredentialRevocation::Expired))
    }

    pub(super) fn issued_change(&self) -> Result<audit::Change, AuthError> {
        let facts = self.facts.as_ref().ok_or(AuthError::CredentialIntegrity)?;
        Ok(audit::Change::CredentialIssued {
            credential_id: self.id,
            account_revision: facts.account_revision,
            scope: self.scope.clone(),
            expires_at: facts.expires_at,
        })
    }
}

pub(super) fn identity_key(identity: &Identity) -> IdentityKey {
    IdentityKey {
        issuer: identity.issuer.clone(),
        subject: identity.subject.clone(),
    }
}

impl AuthState {
    pub(super) fn primary_prefix(&self, family: Family) -> ObjectPath {
        ObjectPath::from(format!(
            "{}/credential-authorities/{}",
            self.prefix,
            family.records()
        ))
    }

    pub(super) fn primary_path(&self, family: Family, id: Uuid) -> ObjectPath {
        ObjectPath::from(format!(
            "{}/{}.json",
            self.primary_prefix(family),
            id.simple()
        ))
    }

    pub(super) fn material_path(&self, family: Family, id: Uuid) -> ObjectPath {
        ObjectPath::from(format!(
            "{}/{}/{}.json",
            self.prefix,
            family.records(),
            id.simple()
        ))
    }

    pub(super) fn index_prefix(&self, target: &IdentityKey, family: Family) -> ObjectPath {
        let (prefix, context) = family.index();
        let mut hash = blake3::Hasher::new_derive_key(context);
        hash.update(&(target.issuer.len() as u64).to_le_bytes());
        hash.update(target.issuer.as_bytes());
        hash.update(target.subject.as_bytes());
        ObjectPath::from(format!(
            "{}/{}/{}/",
            self.prefix,
            prefix,
            hash.finalize().to_hex()
        ))
    }

    pub(super) fn index_path(&self, target: &IdentityKey, family: Family) -> ObjectPath {
        ObjectPath::from(format!("{}/index.json", self.index_prefix(target, family)))
    }

    pub(super) async fn primary(
        &self,
        family: Family,
        id: Uuid,
    ) -> Result<Option<(Primary, ETag)>, AuthError> {
        match self
            .store
            .get_with_etag_bounded(&self.primary_path(family, id), MAX_PRIMARY as u64)
            .await
        {
            Ok((body, etag)) => {
                let primary: Primary =
                    serde_json::from_slice(&body).map_err(AuthError::CredentialEncoding)?;
                primary.bytes()?;
                if primary.family != family || primary.id != id {
                    return Err(AuthError::CredentialIntegrity);
                }
                Ok(Some((primary, etag)))
            }
            Err(StorageError::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) async fn index(
        &self,
        target: &IdentityKey,
        family: Family,
    ) -> Result<Option<(Index, ETag)>, AuthError> {
        match self
            .store
            .get_with_etag_bounded(&self.index_path(target, family), MAX_INDEX as u64)
            .await
        {
            Ok((body, etag)) => {
                let index: Index =
                    serde_json::from_slice(&body).map_err(AuthError::CredentialEncoding)?;
                index.bytes()?;
                if index.target != *target || index.family != family {
                    return Err(AuthError::CredentialIntegrity);
                }
                Ok(Some((index, etag)))
            }
            Err(StorageError::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) async fn reserve_index(
        &self,
        target: &IdentityKey,
        family: Family,
        id: Uuid,
    ) -> Result<Uuid, AuthError> {
        for _ in 0..super::super::STATE_CAS_ATTEMPTS {
            let current = self.index(target, family).await?;
            let (mut index, checkpoint) = match current {
                Some((index, etag)) => (index, Some(etag)),
                None => (
                    Index {
                        format: 2,
                        target: target.clone(),
                        family,
                        generation: Uuid::new_v4(),
                        revision: 0,
                        ids: Default::default(),
                    },
                    None,
                ),
            };
            if index.ids.contains(&id) {
                return Ok(index.generation);
            }
            if index.ids.len() == MAX_CREDENTIALS {
                return Err(AuthError::CredentialCapacity);
            }
            index.ids.insert(id);
            index.revision = index
                .revision
                .checked_add(1)
                .ok_or(AuthError::CredentialIntegrity)?;
            let result = match checkpoint {
                Some(etag) => {
                    self.store
                        .update(&self.index_path(target, family), index.bytes()?, etag)
                        .await
                }
                None => {
                    self.store
                        .create_strict_with_etag(&self.index_path(target, family), index.bytes()?)
                        .await
                }
            };
            match result {
                Ok(_) => return Ok(index.generation),
                Err(StorageError::StateConflict { .. }) => continue,
                Err(error) => return Err(AuthError::CredentialUncertain(Box::new(error.into()))),
            }
        }
        Err(AuthError::CredentialConflict)
    }

    pub(super) async fn require_inventory(&self, primary: &Primary) -> Result<(), AuthError> {
        primary.require_listed(self.index(&primary.target, primary.family).await?)
    }

    pub(super) async fn credential_retirement_reason(
        &self,
        primary: &Primary,
    ) -> Result<Option<audit::CredentialRevocation>, AuthError> {
        let account = self
            .account_state(&primary.target.issuer, &primary.target.subject)
            .await?;
        primary.retirement_reason(&account)
    }

    /// Read the two records besides its primary that can end a credential.
    async fn credential_fences(
        &self,
        target: &IdentityKey,
        family: Family,
    ) -> (
        Result<Option<(Index, ETag)>, AuthError>,
        Result<AccountState, AuthError>,
    ) {
        tokio::join!(
            self.index(target, family),
            self.account_state(&target.issuer, &target.subject),
        )
    }

    pub(super) async fn bound_material(&self, primary: &Primary) -> Result<Material, AuthError> {
        let body = match self
            .store
            .get_with_etag_bounded(
                &self.material_path(primary.family, primary.id),
                MAX_MATERIAL as u64,
            )
            .await
        {
            Ok((body, _)) => body,
            Err(StorageError::NotFound { .. }) => return Err(AuthError::CredentialIntegrity),
            Err(error) => return Err(error.into()),
        };
        if primary.material_digest != Some(*blake3::hash(&body).as_bytes()) {
            return Err(AuthError::CredentialIntegrity);
        }
        let material: Material =
            serde_json::from_slice(&body).map_err(AuthError::CredentialEncoding)?;
        material.bytes()?;
        if material.id != primary.id || material.family != primary.family {
            return Err(AuthError::CredentialIntegrity);
        }
        Ok(material)
    }

    /// Read a credential's material and remember it for the next check.
    async fn learn_material(&self, primary: &Primary) -> Result<SecretMaterial, AuthError> {
        let material = self.bound_material(primary).await?.secret;
        if let Some(material_digest) = primary.material_digest {
            let mut known = self.known_credentials.lock().await;
            if known.len() >= MAX_KNOWN {
                known.clear();
            }
            let credential = KnownCredential {
                target: primary.target.clone(),
                material_digest,
                material: material.clone(),
            };
            known.insert((primary.family, primary.id), Arc::new(credential));
        }
        Ok(material)
    }

    /// The secret of a credential that this node has checked, even if it has ended since.
    pub(in crate::auth) async fn known_material(
        &self,
        family: Family,
        id: Uuid,
    ) -> Option<SecretMaterial> {
        let known = self.known_credentials.lock().await;
        known.get(&(family, id)).map(|known| known.material.clone())
    }

    pub(in crate::auth) async fn live_credential(
        &self,
        issuer: &str,
        family: Family,
        id: Uuid,
    ) -> Result<Option<LiveCredential>, AuthError> {
        // A credential keeps its account and its material, so a later check can read
        // everything that may have changed at once. What ends a credential never
        // reverts. If each read passes, the credential was live when the first one ran.
        let known = {
            let known = self.known_credentials.lock().await;
            known.get(&(family, id)).cloned()
        };
        let (primary, fences) = tokio::join!(self.primary(family, id), async {
            Some(
                self.credential_fences(&known.as_ref()?.target, family)
                    .await,
            )
        });
        let primary = primary?.map(|(primary, _)| primary).filter(|primary| {
            primary.phase == CredentialRequestState::Active && primary.target.issuer == issuer
        });
        let Some(primary) = primary else {
            // It never returns, and later attempts then read its primary only.
            self.known_credentials.lock().await.remove(&(family, id));
            return Ok(None);
        };
        let known = known.filter(|known| {
            known.target == primary.target && primary.material_digest == Some(known.material_digest)
        });
        let ((index, account), material) = match (known, fences) {
            (Some(known), Some(fences)) => (fences, Ok(known.material.clone())),
            _ => tokio::join!(
                self.credential_fences(&primary.target, family),
                self.learn_material(&primary),
            ),
        };
        // An ended credential may have lost its material already.
        primary.require_listed(index?)?;
        if primary.retirement_reason(&account?)?.is_some() {
            return Ok(None);
        }
        let material = material?;
        let facts = primary
            .facts
            .as_ref()
            .ok_or(AuthError::CredentialIntegrity)?;
        let expires_at = facts.expires_at;
        let account_name = facts.account_name.clone();
        Ok(Some(LiveCredential {
            identity: Identity {
                issuer: primary.target.issuer.clone(),
                subject: primary.target.subject.clone(),
                name: account_name,
            },
            scope: primary.scope,
            expires_at,
            material,
        }))
    }
}
