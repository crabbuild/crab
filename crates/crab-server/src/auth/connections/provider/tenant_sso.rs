use super::*;
use crate::cells::tenant::sso::{SsoCandidate, SsoEvidence};

// This capability never exposes a general provider or identity. The driver
// supplies current native/Directory/Store authority; the provider binds it.
pub(crate) struct ResolvedTenantSso {
    provider: ResolvedProvider,
    candidate: SsoCandidate,
}

pub(crate) struct AcceptedTenantProof {
    evidence: SsoEvidence,
    commitment: [u8; 32],
}
impl AcceptedTenantProof {
    pub(crate) fn evidence(&self) -> &SsoEvidence {
        &self.evidence
    }
    pub(crate) fn commitment(&self) -> [u8; 32] {
        self.commitment
    }
}

fn snapshot(candidate: &SsoCandidate) -> Result<ProviderSnapshot, AuthError> {
    candidate.validate_shape().map_err(|_| AuthError::Invalid)?;
    let runtime = &candidate.runtime;
    Ok(ProviderSnapshot {
        connection: runtime.connection,
        owner: runtime.owner,
        client: runtime.evidence.client.clone(),
        callback: runtime.evidence.callback.clone(),
        secret_version: runtime.evidence.secret_version,
        endpoints: runtime.evidence.endpoints.clone(),
        capabilities: runtime.evidence.capabilities,
        metadata_witness: runtime.evidence.network_evidence,
    })
}

pub(crate) fn validate_tenant_sso_snapshot(
    candidate: &SsoCandidate,
    selected: &ProviderSnapshot,
) -> Result<(), AuthError> {
    // Sharing structural test validation does not confer its test capability:
    // exact approved runtime equality is required before resolving SSO.
    selected
        .validate_connection_test(Owner::Tenant {
            tenant: candidate.tenant,
        })
        .map_err(|_| AuthError::Invalid)?;
    if *selected != snapshot(candidate)? {
        return Err(AuthError::Invalid);
    }
    Ok(())
}

pub(crate) async fn resolve_tenant_sso(
    candidate: &SsoCandidate,
    public_url: &Url,
    key: &[u8; 32],
) -> Result<ResolvedTenantSso, AuthError> {
    resume_tenant_sso(&snapshot(candidate)?, candidate, public_url, key).await
}

pub(crate) async fn resume_tenant_sso(
    selected: &ProviderSnapshot,
    candidate: &SsoCandidate,
    public_url: &Url,
    key: &[u8; 32],
) -> Result<ResolvedTenantSso, AuthError> {
    validate_tenant_sso_snapshot(candidate, selected)?;
    let provider = resolution::resume(selected, public_url, key).await?;
    Ok(ResolvedTenantSso {
        provider,
        candidate: candidate.clone(),
    })
}

fn commitment(
    candidate: &SsoCandidate,
    selected: &ProviderSnapshot,
    evidence: &SsoEvidence,
    key: &[u8; 32],
) -> Result<[u8; 32], AuthError> {
    let mut hasher = blake3::Hasher::new_keyed(key);
    hasher.update(b"crab accepted tenant sso provider proof v1\0");
    hasher.update(&candidate.digest()?);
    hasher.update(&selected.digest()?);
    hasher.update(&serde_json::to_vec(evidence)?);
    Ok(*hasher.finalize().as_bytes())
}

pub(crate) fn validate_accepted_proof(
    candidate: &SsoCandidate,
    selected: &ProviderSnapshot,
    evidence: &SsoEvidence,
    accepted: &[u8; 32],
    key: &[u8; 32],
) -> Result<(), AuthError> {
    validate_tenant_sso_snapshot(candidate, selected)?;
    candidate
        .policy
        .validate_evidence(evidence, candidate.requested_at, crate::auth::now_epoch()?)
        .map_err(AuthError::verification)?;
    let expected = commitment(candidate, selected, evidence, key)?;
    if blake3::Hash::from_bytes(expected) != blake3::Hash::from_bytes(*accepted) {
        return Err(AuthError::Invalid);
    }
    Ok(())
}

pub(crate) fn tenant_sid(
    tenant: Uuid,
    connection: Uuid,
    client: &ClientConfig,
    sid: &str,
    key: &[u8; 32],
) -> Result<[u8; 32], AuthError> {
    if tenant.is_nil()
        || connection.is_nil()
        || sid.is_empty()
        || sid.chars().count() > 1024
        || sid.chars().any(char::is_control)
    {
        return Err(AuthError::Invalid);
    }
    client.validate().map_err(|_| AuthError::Invalid)?;
    let ClientConfig::Oidc {
        issuer, client_id, ..
    } = client
    else {
        return Err(AuthError::Invalid);
    };
    // Provider session IDs are scoped to the tested OIDC application. An
    // issuer/client replacement cannot inherit another application's tombstone.
    let mut hasher = blake3::Hasher::new_keyed(key);
    hasher.update(b"crab tenant oidc app source session v1\0");
    hasher.update(&serde_json::to_vec(&(
        tenant, connection, issuer, client_id, sid,
    ))?);
    Ok(*hasher.finalize().as_bytes())
}

impl ResolvedTenantSso {
    pub(crate) fn snapshot(&self) -> &ProviderSnapshot {
        self.provider.snapshot()
    }

    pub(crate) fn begin(
        &self,
        state: &CsrfToken,
        nonce: &Nonce,
        challenge: &PkceCodeChallenge,
    ) -> Result<Url, AuthError> {
        if challenge.method().as_str() != "S256" {
            return Err(AuthError::Invalid);
        }
        self.provider
            .oidc
            .as_ref()
            .ok_or(AuthError::Invalid)?
            .begin_tenant_sso(state, nonce, challenge, &self.candidate.policy)
    }

    pub(crate) async fn finish(
        &self,
        code: &str,
        nonce: &Nonce,
        verifier: PkceCodeVerifier,
    ) -> Result<AcceptedTenantProof, AuthError> {
        let verified = self
            .provider
            .finish_verified(code, nonce, verifier, false)
            .await?;
        let expected = &self.candidate.binding.identity.identity;
        if verified.identity.issuer != expected.issuer
            || verified.identity.subject != expected.subject
        {
            return Err(AuthError::Invalid);
        }
        let sid = verified
            .sid
            .as_ref()
            .map(|value| {
                tenant_sid(
                    self.candidate.tenant,
                    self.provider.snapshot.connection,
                    &self.provider.snapshot.client,
                    value.as_str().ok_or(AuthError::Invalid)?,
                    &self.provider.key,
                )
            })
            .transpose()?;
        let evidence = SsoEvidence {
            auth_time: verified.auth_time.ok_or(AuthError::Invalid)?,
            acr: verified.acr,
            verified_at: verified.verified_at,
            expires_at: verified.expires_at,
            sid,
        };
        self.candidate
            .policy
            .validate_evidence(
                &evidence,
                self.candidate.requested_at,
                crate::auth::now_epoch()?,
            )
            .map_err(AuthError::verification)?;
        Ok(AcceptedTenantProof {
            commitment: commitment(
                &self.candidate,
                self.provider.snapshot(),
                &evidence,
                &self.provider.key,
            )?,
            evidence,
        })
    }
}
