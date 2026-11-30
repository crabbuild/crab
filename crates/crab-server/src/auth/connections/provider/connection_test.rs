use super::*;

pub(crate) async fn resolve_connection_test(
    connection: Uuid,
    expected_owner: Owner,
    client: &ClientConfig,
    public_url: &Url,
    key: &[u8; 32],
) -> Result<ResolvedConnectionTest, AuthError> {
    if connection.is_nil() || matches!(expected_owner, Owner::Tenant { tenant } if tenant.is_nil())
    {
        return Err(AuthError::Invalid);
    }
    if matches!(expected_owner, Owner::Tenant { .. })
        && !matches!(client, ClientConfig::Oidc { .. })
    {
        return Err(AuthError::Disabled);
    }
    let provider =
        resolution::candidate(connection, expected_owner, client, public_url, key).await?;
    Ok(ResolvedConnectionTest { provider })
}

pub(crate) async fn resume_connection_test(
    snapshot: &ProviderSnapshot,
    expected_owner: Owner,
    public_url: &Url,
    key: &[u8; 32],
) -> Result<ResolvedConnectionTest, AuthError> {
    snapshot
        .validate_connection_test(expected_owner)
        .map_err(|_| AuthError::Invalid)?;
    let provider = resolution::resume(snapshot, public_url, key).await?;
    Ok(ResolvedConnectionTest { provider })
}

impl ResolvedConnectionTest {
    pub(crate) fn snapshot(&self) -> &ProviderSnapshot {
        self.provider.snapshot()
    }

    pub(crate) fn begin(
        &self,
        state: &CsrfToken,
        nonce: &Nonce,
        challenge: &PkceCodeChallenge,
    ) -> Result<Url, AuthError> {
        self.provider.begin_identity_proof(state, nonce, challenge)
    }

    pub(crate) async fn finish(
        &self,
        code: &str,
        nonce: &Nonce,
        verifier: PkceCodeVerifier,
    ) -> Result<TestEvidence, AuthError> {
        let verified = self
            .provider
            .finish_verified(code, nonce, verifier, false)
            .await?;
        self.provider.test_evidence(&verified)
    }
}
