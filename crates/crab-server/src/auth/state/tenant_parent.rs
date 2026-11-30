use crate::{
    auth::{AuthError, AuthState, Identity, Session, SessionContext, now_epoch},
    cells::{directory::connections::Owner, tenant::sso::ParentSession},
};
use uuid::Uuid;

fn digest(
    tenant: Uuid,
    account: Uuid,
    context: &SessionContext,
    identity: &Identity,
    groups: &[String],
    csrf: &str,
    expires_at: u64,
) -> Result<[u8; 32], AuthError> {
    Ok(blake3::derive_key(
        "crab tenant SSO initiating platform session v1",
        &serde_json::to_vec(&(tenant, account, context, identity, groups, csrf, expires_at))?,
    ))
}

// Revisions come from the credential manager's fresh issuance check. Never
// adopt current revisions for an older request after a hold was removed.
pub(in crate::auth) fn capture_parent(
    tenant: Uuid,
    session: &Session,
    revisions: (u64, u64),
) -> Result<ParentSession, AuthError> {
    if tenant.is_nil()
        || !session.active()
        || session.session_key == [0; 32]
        || session.context.identity.connection.owner != Owner::Platform
    {
        return Err(AuthError::Invalid);
    }
    Ok(ParentSession {
        account: session.account,
        key: session.session_key,
        digest: digest(
            tenant,
            session.account,
            &session.context,
            &session.identity,
            &session.groups,
            &session.csrf,
            session.expires_at,
        )?,
        identity: session.context.identity.clone(),
        expires_at: session.expires_at,
        account_revision: revisions.0,
        provisioning_revision: revisions.1,
    })
}

impl AuthState {
    pub(in crate::auth) async fn verify_tenant_parent(
        &self,
        tenant: Uuid,
        parent: &ParentSession,
    ) -> Result<(), AuthError> {
        if tenant.is_nil()
            || parent.account.is_nil()
            || parent.identity.connection.owner != Owner::Platform
        {
            return Err(AuthError::Invalid);
        }
        // Use the canonical fresh durable check, including source, binding,
        // marker and both lifecycle revisions; account UUID alone is no proof.
        let Some(current) = self
            .session_check(parent.key, None)
            .await
            .await
            .map_err(|source| AuthError::SessionVerification { source })?
        else {
            return Err(AuthError::Invalid);
        };
        if current.account != parent.account
            || current.context.identity != parent.identity
            || current.expires_at != parent.expires_at
            || current.expires_at <= now_epoch()?
            || current.account_revision != parent.account_revision
            || current.provisioning_revision != parent.provisioning_revision
            || current.context.identity.connection.owner != Owner::Platform
            || blake3::Hash::from_bytes(digest(
                tenant,
                current.account,
                &current.context,
                &current.identity,
                &current.groups,
                &current.csrf,
                current.expires_at,
            )?) != blake3::Hash::from_bytes(parent.digest)
        {
            return Err(AuthError::Invalid);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::auth::Fixture;
    use crab_storage::Store;
    use std::sync::Arc;

    #[tokio::test]
    async fn tenant_parent_is_exact_session_and_tenant_bound_across_replica_reload() {
        let f = Fixture::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
        let session = f.session("alice", [41; 32]);
        f.auth.store_session(session.clone()).await.unwrap();
        let pins = f
            .auth
            .state
            .session_issuance(&session)
            .await
            .unwrap()
            .unwrap();
        let tenant = Uuid::now_v7();
        let parent = capture_parent(tenant, &session, pins).unwrap();
        let replica = f.replica().await;
        replica
            .state
            .verify_tenant_parent(tenant, &parent)
            .await
            .unwrap();
        let serialized = serde_json::to_string(&parent).unwrap();
        assert!(!serialized.contains(&session.csrf));
        assert!(
            replica
                .state
                .verify_tenant_parent(Uuid::now_v7(), &parent)
                .await
                .is_err()
        );
        let mutations: [fn(&mut ParentSession); 4] = [
            |parent| parent.account_revision += 1,
            |parent| parent.provisioning_revision += 1,
            |parent| parent.identity.binding.version += 1,
            |parent| parent.expires_at -= 1,
        ];
        for mutate in mutations {
            let mut altered = parent.clone();
            mutate(&mut altered);
            assert!(matches!(
                replica.state.verify_tenant_parent(tenant, &altered).await,
                Err(AuthError::Invalid)
            ));
        }
        assert!(capture_parent(Uuid::nil(), &session, pins).is_err());
        f.close().await;
    }

    #[tokio::test]
    async fn tenant_parent_verification_reads_durable_session_facts_without_reusing_the_browser_cache()
     {
        let f = Fixture::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
        let session = f.session("alice", [42; 32]);
        f.auth.store_session(session.clone()).await.unwrap();
        let pins = f
            .auth
            .state
            .session_issuance(&session)
            .await
            .unwrap()
            .unwrap();
        let tenant = Uuid::now_v7();
        let parent = capture_parent(tenant, &session, pins).unwrap();
        f.auth
            .load_session(session.session_key)
            .await
            .unwrap()
            .unwrap();
        let path = f
            .auth
            .state
            .path("connection-sessions", &session.session_key);
        let (body, etag) = f
            .auth
            .state
            .store
            .get_with_etag_bounded(&path, 64 * 1024)
            .await
            .unwrap();
        let mut value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        value["csrf"] = serde_json::json!("a-different-durable-platform-session-proof");
        f.auth
            .state
            .store
            .update(
                &path,
                bytes::Bytes::from(serde_json::to_vec(&value).unwrap()),
                etag,
            )
            .await
            .unwrap();
        assert!(
            f.auth
                .state
                .verify_tenant_parent(tenant, &parent)
                .await
                .is_err()
        );
        f.auth.state.store.delete(&path).await.unwrap();
        assert!(
            f.auth
                .state
                .verify_tenant_parent(tenant, &parent)
                .await
                .is_err()
        );
        f.close().await;
    }
}
