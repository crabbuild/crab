use super::*;
use futures_util::StreamExt;

#[derive(Default)]
pub(in crate::auth) struct Scan {
    family: usize,
    objects: Option<crab_storage::StorageObjectStream>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OldParent {
    identity: Identity,
    #[serde(default)]
    account_revision: u64,
    #[serde(default)]
    groups: Vec<String>,
    csrf: String,
    expires_at: u64,
    git_tokens: Vec<Key>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OldMarker {
    schema_version: u32,
    issuer: String,
    subject: String,
    session_key: Key,
    expires_at: u64,
    git_tokens: Vec<Key>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OldChild {
    format: u8,
    repository_id: Uuid,
    session_key: Key,
    owner: String,
    repository: String,
    access: crate::RepositoryAccess,
    #[serde(default)]
    close_related_issues: bool,
    expires_at: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Admission {
    original_parent: [u8; 32],
    parent: StoredSession,
    children: Vec<PreparedChild>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PreparedChild {
    key: Key,
    original: [u8; 32],
    child: StoredGitToken,
}

impl Admission {
    pub(super) fn validate(&self, marker: &IdentitySessionMarker) -> Result<(), AuthError> {
        if self.parent.format != 2
            || self.parent.sign_in_id != marker.sign_in_id
            || self.parent.identity.issuer != marker.issuer
            || self.parent.identity.subject != marker.subject
            || self.parent.account_revision != marker.account_revision
            || self.parent.session_generation != marker.session_generation
            || self.parent.expires_at != marker.expires_at
            || self.children.len() != marker.children.len()
            || *blake3::hash(&encoded(&self.parent, 64 * 1024)?).as_bytes() != marker.parent_digest
        {
            return Err(AuthError::Invalid);
        }
        for (prepared, child) in self.children.iter().zip(&marker.children) {
            if prepared.key != child.key
                || prepared.child.format != 3
                || prepared.child.sign_in_id != marker.sign_in_id
                || prepared.child.session_key != marker.session_key
                || prepared.child.expires_at != marker.expires_at
                || prepared.child.audit_id != child.audit_id
                || prepared.child.repository_id != child.repository_id
                || *blake3::hash(&encoded(&prepared.child, 64 * 1024)?).as_bytes() != child.digest
                || child.active
            {
                return Err(AuthError::Invalid);
            }
        }
        Ok(())
    }
}

impl Authentication {
    pub(in crate::auth) async fn prepare_session_audit(
        &self,
    ) -> Result<accounts::audit::Preparation, AuthError> {
        use accounts::audit::Preparation;
        let path = ObjectPath::from(format!("{}/security-audit/sessions-v2", self.state.prefix));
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
                .create_strict(
                    &path,
                    Bytes::from(serde_json::to_vec(&Preparation::Preparing)?),
                )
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
            .session_preparation_scan
            .try_lock()
            .map_err(|_| AuthError::Busy)?;
        let prefixes = [
            format!("{}/identity-sessions", self.state.prefix),
            format!("{}/sessions", self.state.prefix),
            format!("{}/git-tokens", self.state.prefix),
            self.state
                .prefix
                .strip_suffix("/auth")
                .map(|v| format!("{v}/logout-replays"))
                .ok_or(AuthError::Invalid)?,
        ];
        if scan.family >= prefixes.len() {
            self.state
                .store
                .update(
                    &path,
                    Bytes::from(serde_json::to_vec(&Preparation::Ready)?),
                    checkpoint,
                )
                .await?;
            *scan = Scan::default();
            return Ok(Preparation::Ready);
        }
        let family = scan.family;
        let stream = scan.objects.get_or_insert_with(|| {
            self.state
                .store
                .list_stream(&ObjectPath::from(prefixes[family].clone()))
        });
        let Some(item) = stream.next().await else {
            scan.objects = None;
            scan.family += 1;
            return Ok(Preparation::Preparing);
        };
        let result = async {
            let meta = item?;
            match family {
                0 => self.state.prepare_marker(&meta.location).await,
                1 | 2 => {
                    self.state
                        .prepare_orphan_static(&meta.location, family == 1)
                        .await
                }
                _ => self.state.prepare_logout_replay(&meta.location).await,
            }
        }
        .await;
        if result.is_err() {
            *scan = Scan::default();
        }
        result?;
        Ok(Preparation::Preparing)
    }
}

impl AuthState {
    async fn prepare_marker(&self, path: &ObjectPath) -> Result<(), AuthError> {
        let (body, etag) = self
            .store
            .get_with_etag_bounded(path, MAX_MARKER_BYTES)
            .await?;
        if let Ok(marker) = serde_json::from_slice::<IdentitySessionMarker>(&body) {
            marker.validate()?;
            if self.identity_session_path(&marker.issuer, &marker.subject, &marker.session_key)
                != *path
            {
                return Err(AuthError::Invalid);
            }
            return self.finish_prepared_marker(path, marker, etag).await;
        }
        let old: OldMarker = serde_json::from_slice(&body)?;
        if old.schema_version != 1
            || old.git_tokens.len() > 10
            || self.identity_session_path(&old.issuer, &old.subject, &old.session_key) != *path
        {
            return Err(AuthError::Invalid);
        }
        let parent_path = self.path("sessions", &old.session_key);
        let original = match self
            .store
            .get_with_etag_bounded(&parent_path, 64 * 1024)
            .await
        {
            Ok((body, _)) => Some(body),
            Err(StorageError::NotFound { .. }) => None,
            Err(e) => return Err(e.into()),
        };
        let sign_in_id = Uuid::new_v4();
        let mut marker = IdentitySessionMarker {
            schema_version: 2,
            issuer: old.issuer,
            subject: old.subject,
            sign_in_id,
            session_key: old.session_key,
            parent_digest: [0; 32],
            expires_at: old.expires_at,
            account_revision: 0,
            session_generation: 0,
            authority_revision: 0,
            phase: Phase::Revoked,
            children: Vec::new(),
            outbox: Vec::new(),
            preparation: None,
        };
        if let Some(original) = original {
            let parent: OldParent = serde_json::from_slice(&original)?;
            let account = self
                .session_authority(&marker.issuer, &marker.subject)
                .await?;
            let eligible = parent.identity.issuer == marker.issuer
                && parent.identity.subject == marker.subject
                && parent.expires_at == marker.expires_at
                && parent.expires_at > now_epoch()?
                && !account.account.suspended
                && parent.account_revision == account.account.revision
                && account.generation == 0
                && !account.blocked;
            if eligible {
                if parent.git_tokens.len() > 10
                    || parent
                        .git_tokens
                        .iter()
                        .collect::<std::collections::HashSet<_>>()
                        .len()
                        != parent.git_tokens.len()
                {
                    return Err(AuthError::Invalid);
                }
                let next = StoredSession {
                    format: 2,
                    sign_in_id,
                    identity: parent.identity,
                    github_login: None,
                    account_revision: parent.account_revision,
                    session_generation: 0,
                    groups: oidc::groups(parent.groups)?,
                    csrf: parent.csrf,
                    expires_at: parent.expires_at,
                };
                marker.parent_digest = *blake3::hash(&serde_json::to_vec(&next)?).as_bytes();
                marker.account_revision = next.account_revision;
                let mut children = Vec::new();
                // Only the old PARENT inventory authorized Git; marker inventory
                // and physically present orphan children must never be unioned.
                for key in parent.git_tokens {
                    let (bytes, _) = match self
                        .store
                        .get_with_etag_bounded(&self.path("git-tokens", &key), 64 * 1024)
                        .await
                    {
                        Ok(v) => v,
                        Err(StorageError::NotFound { .. }) => continue,
                        Err(e) => return Err(e.into()),
                    };
                    let child: OldChild = serde_json::from_slice(&bytes)?;
                    if child.format != 2
                        || child.session_key != marker.session_key
                        || child.repository_id.is_nil()
                        || child.expires_at <= now_epoch()?
                    {
                        continue;
                    }
                    if child.expires_at != marker.expires_at
                        || !matches!(
                            child.access,
                            crate::RepositoryAccess::Read | crate::RepositoryAccess::Write
                        )
                        || child.close_related_issues
                            && child.access != crate::RepositoryAccess::Write
                    {
                        return Err(AuthError::Invalid);
                    }
                    let next = StoredGitToken {
                        format: 3,
                        audit_id: Uuid::new_v4(),
                        sign_in_id,
                        repository_id: child.repository_id,
                        session_key: child.session_key,
                        owner: child.owner,
                        repository: child.repository,
                        access: child.access,
                        close_related_issues: child.close_related_issues,
                        expires_at: child.expires_at,
                    };
                    let digest = *blake3::hash(&serde_json::to_vec(&next)?).as_bytes();
                    marker.children.push(Child {
                        key,
                        digest,
                        audit_id: next.audit_id,
                        repository_id: next.repository_id,
                        active: false,
                    });
                    children.push(PreparedChild {
                        key,
                        original: *blake3::hash(&bytes).as_bytes(),
                        child: next,
                    });
                }
                marker.phase = Phase::Pending;
                marker.preparation = Some(Box::new(Admission {
                    original_parent: *blake3::hash(&original).as_bytes(),
                    parent: next,
                    children,
                }));
            }
        }
        let etag = self.store.update(path, marker.bytes()?, etag).await?;
        self.finish_prepared_marker(path, marker, etag).await
    }

    async fn finish_prepared_marker(
        &self,
        path: &ObjectPath,
        mut marker: IdentitySessionMarker,
        etag: ETag,
    ) -> Result<(), AuthError> {
        let Some(admission) = &marker.preparation else {
            return Ok(());
        };
        if marker.phase != Phase::Pending || admission.parent.sign_in_id != marker.sign_in_id {
            return Err(AuthError::Invalid);
        }
        self.replace_prepared_static(
            &self.path("sessions", &marker.session_key),
            admission.original_parent,
            &admission.parent,
        )
        .await?;
        for child in &admission.children {
            self.replace_prepared_static(
                &self.path("git-tokens", &child.key),
                child.original,
                &child.child,
            )
            .await?;
        }
        let authority = self
            .session_authority(&marker.issuer, &marker.subject)
            .await?;
        if authority.account.suspended
            || authority.account.revision != marker.account_revision
            || authority.generation != marker.session_generation
            || authority.blocked
        {
            return Err(AuthError::AccountChanged);
        }
        marker.preparation = None;
        marker.phase = Phase::Active;
        for child in &mut marker.children {
            child.active = true;
        }
        self.store.update(path, marker.bytes()?, etag).await?;
        Ok(())
    }

    async fn replace_prepared_static(
        &self,
        path: &ObjectPath,
        original: [u8; 32],
        next: &impl Serialize,
    ) -> Result<(), AuthError> {
        let (body, etag) = self.store.get_with_etag_bounded(path, 64 * 1024).await?;
        let next = encoded(next, 64 * 1024)?;
        if next.len() > 64 * 1024 {
            return Err(AuthError::Invalid);
        }
        if body == next {
            return Ok(());
        }
        if *blake3::hash(&body).as_bytes() != original {
            return Err(AuthError::Invalid);
        }
        self.store.update(path, next, etag).await?;
        Ok(())
    }

    async fn prepare_orphan_static(
        &self,
        path: &ObjectPath,
        parent: bool,
    ) -> Result<(), AuthError> {
        let (body, etag) = self.store.get_with_etag_bounded(path, 64 * 1024).await?;
        // Marker conversion runs first and freezes every authorizing child.
        // Remaining legacy static objects are denied orphans, never inventory.
        let next = if parent {
            if let Ok(value) = serde_json::from_slice::<StoredSession>(&body) {
                if value.format != 2 || value.sign_in_id.is_nil() {
                    return Err(AuthError::Invalid);
                }
                return Ok(());
            }
            let old: OldParent = serde_json::from_slice(&body)?;
            encoded(
                &StoredSession {
                    format: 2,
                    sign_in_id: Uuid::new_v4(),
                    identity: old.identity,
                    github_login: None,
                    account_revision: old.account_revision,
                    session_generation: 0,
                    groups: oidc::groups(old.groups)?,
                    csrf: old.csrf,
                    expires_at: old.expires_at,
                },
                64 * 1024,
            )?
        } else {
            if let Ok(value) = serde_json::from_slice::<StoredGitToken>(&body) {
                if value.format != 3 || value.audit_id.is_nil() || value.sign_in_id.is_nil() {
                    return Err(AuthError::Invalid);
                }
                return Ok(());
            }
            let old: OldChild = serde_json::from_slice(&body)?;
            if old.format != 2
                || old.repository_id.is_nil()
                || !matches!(
                    old.access,
                    crate::RepositoryAccess::Read | crate::RepositoryAccess::Write
                )
                || old.close_related_issues && old.access != crate::RepositoryAccess::Write
            {
                return Err(AuthError::Invalid);
            }
            let sign_in_id = match self
                .store
                .get_with_etag_bounded(&self.path("sessions", &old.session_key), 64 * 1024)
                .await
            {
                Ok((body, _)) => {
                    let parent: StoredSession = serde_json::from_slice(&body)?;
                    if parent.format != 2 {
                        return Err(AuthError::Invalid);
                    }
                    parent.sign_in_id
                }
                Err(StorageError::NotFound { .. }) => Uuid::new_v4(),
                Err(error) => return Err(error.into()),
            };
            encoded(
                &StoredGitToken {
                    format: 3,
                    audit_id: Uuid::new_v4(),
                    sign_in_id,
                    repository_id: old.repository_id,
                    session_key: old.session_key,
                    owner: old.owner,
                    repository: old.repository,
                    access: old.access,
                    close_related_issues: old.close_related_issues,
                    expires_at: old.expires_at,
                },
                64 * 1024,
            )?
        };
        self.store.update(path, next, etag).await?;
        Ok(())
    }

    async fn prepare_logout_replay(&self, path: &ObjectPath) -> Result<(), AuthError> {
        use super::super::backchannel_logout::{Replay, ReplayPhase};
        let (body, etag) = self.store.get_with_etag_bounded(path, 64 * 1024).await?;
        if let Ok(replay) = serde_json::from_slice::<Replay>(&body) {
            replay.bytes()?;
            return Ok(());
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct OldReplay {
            token_digest: String,
            expires_at: u64,
            completed: bool,
        }
        if body.len() > 1024 {
            return Err(AuthError::Invalid);
        }
        let old: OldReplay = serde_json::from_slice(&body)?;
        let next = Replay {
            format: 2,
            delivery_id: Uuid::new_v4(),
            token_digest: old.token_digest,
            expires_at: old.expires_at,
            target: None,
            phase: if old.completed {
                ReplayPhase::LegacyCompleted
            } else {
                ReplayPhase::LegacyUncertain
            },
        };
        self.store.update(path, next.bytes()?, etag).await?;
        Ok(())
    }
}
