use super::*;
use serde_json::json;

async fn reset_preparation(auth: &Authentication) {
    auth.state
        .store
        .delete(&auth.credential_preparation_path())
        .await
        .unwrap();
}

async fn legacy(
    auth: &Authentication,
    family: Family,
    indexed: bool,
    expired: bool,
) -> (Uuid, String) {
    let id = Uuid::now_v7();
    let created = now_epoch().unwrap() - 1000;
    let expires = if expired {
        now_epoch().unwrap() - 1
    } else {
        now_epoch().unwrap() + 600
    };
    let token = format!(
        "crab_pat_{}.{}",
        id.simple(),
        blake3::Hash::from_bytes(rand::random())
    );
    let mut body = json!({"format":1,"id":id,"issuer":auth.issuer(),"subject":"alice-id","account_name":"Alice","name":"legacy","created_at":created,"expires_at":expires,"account_revision":0});
    match family {
        Family::PersonalToken => {
            body["digest"] = json!(
                blake3::Hash::from_bytes(crate::auth::key(&token))
                    .to_hex()
                    .to_string()
            );
            body["scopes"] = json!(["repo"]);
        }
        Family::S3Key => {
            body["salt"] = json!("cd".repeat(32));
            body["scope"] = json!("read");
        }
    }
    auth.state
        .store
        .create_strict(
            &auth.state.material_path(family, id),
            serde_json::to_vec(&body).unwrap().into(),
        )
        .await
        .unwrap();
    if indexed {
        let target = IdentityKey {
            issuer: auth.issuer().into(),
            subject: "alice-id".into(),
        };
        let path = ObjectPath::from(format!(
            "{}/{}",
            auth.state.index_prefix(&target, family),
            id.simple()
        ));
        auth.state
            .store
            .create_strict(&path, Bytes::new())
            .await
            .unwrap();
    }
    (id, token)
}

#[tokio::test(flavor = "multi_thread")]
async fn explicit_preparation_preserves_legacy_material_without_historical_events() {
    let h = Harness::with_ci_key("credential-migration").await;
    let auth = h.server.auth.as_ref().unwrap();
    reset_preparation(auth).await;
    let (pat, token) = legacy(auth, Family::PersonalToken, true, false).await;
    let (s3, _) = legacy(auth, Family::S3Key, true, false).await;
    let (expired, expired_token) = legacy(auth, Family::PersonalToken, true, true).await;
    assert!(auth.verify_personal_token(&token).await.is_none());
    prepare(&h).await;
    assert!(auth.verify_personal_token(&token).await.is_some());
    assert!(auth.verify_personal_token(&expired_token).await.is_none());
    let access_key = format!("CRAB{}", s3.simple()).to_ascii_uppercase();
    let (secret, _) = auth.s3_credential(&access_key).await.unwrap().unwrap();
    let mut old_derivation = blake3::Hasher::new_keyed(auth.s3_key.as_ref().unwrap());
    old_derivation.update(s3.as_bytes());
    old_derivation.update("cd".repeat(32).as_bytes());
    let mut bytes = [0; 20];
    old_derivation.finalize_xof().fill(&mut bytes);
    assert_eq!(
        secret,
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    );
    for (family, id) in [
        (Family::PersonalToken, pat),
        (Family::PersonalToken, expired),
        (Family::S3Key, s3),
    ] {
        let primary = auth.state.primary(family, id).await.unwrap().unwrap().0;
        assert!(primary.outbox.is_empty());
        assert_eq!(primary.revision, 0);
        assert!(primary.facts.as_ref().unwrap().sign_in_id.is_none());
        assert!(matches!(primary.origin, Origin::Prepared { .. }));
    }
    let denied = auth
        .state
        .primary(Family::PersonalToken, expired)
        .await
        .unwrap()
        .unwrap()
        .0;
    assert!(matches!(
        denied.origin,
        Origin::Prepared {
            denial: Some(audit::CredentialRevocation::Expired),
            ..
        }
    ));
    assert_eq!(denied.phase, CredentialRequestState::Revoked);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unindexed_and_overflow_legacy_material_block_readiness_without_dropping_bytes() {
    for overflow in [false, true] {
        let h = Harness::with_ci_key("credential-migration-stop").await;
        let auth = h.server.auth.as_ref().unwrap();
        reset_preparation(auth).await;
        let mut ids = Vec::new();
        for _ in 0..if overflow { 51 } else { 1 } {
            ids.push(legacy(auth, Family::PersonalToken, overflow, false).await.0);
        }
        let mut stopped = false;
        for _ in 0..256 {
            match auth.prepare_credentials().await {
                Err(AuthError::CredentialPreparationIssue(problem)) => {
                    assert_eq!(problem.family, Family::PersonalToken);
                    assert!(problem.id.is_some_and(|id| ids.contains(&id)));
                    assert_eq!(
                        problem.reason,
                        if overflow {
                            "more than fifty valid legacy credentials"
                        } else {
                            "unindexed legacy material requires explicit review or revocation"
                        }
                    );
                    stopped = true;
                    break;
                }
                Ok(state) => assert_ne!(state, crate::auth::accounts::audit::Preparation::Ready),
                Err(error) => panic!("unexpected preparation failure: {error}"),
            }
        }
        assert!(stopped);
        for id in ids {
            assert!(
                auth.state
                    .store
                    .get_with_etag_bounded(
                        &auth.state.material_path(Family::PersonalToken, id),
                        MAX_MATERIAL as u64
                    )
                    .await
                    .is_ok()
            );
        }
        assert_eq!(
            auth.credential_preparation().await.unwrap(),
            crate::auth::accounts::audit::Preparation::Preparing
        );
        h.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn interrupted_migration_retains_selected_work_and_background_does_not_collect_it() {
    use crate::tests::auth_state::{DelayedAuth, PausedPut};
    use tokio::sync::oneshot;
    let store = Arc::new(DelayedAuth::default());
    let h = Harness::with_ci_key_store(
        "credential-preparation-race",
        crab_storage::Store::new(store.clone()),
    )
    .await;
    let auth = h.server.auth.as_ref().unwrap();
    reset_preparation(auth).await;
    let (id, token) = legacy(auth, Family::PersonalToken, true, false).await;
    let path = auth.state.material_path(Family::PersonalToken, id);
    let original = auth
        .state
        .store
        .get_with_etag_bounded(&path, MAX_MATERIAL as u64)
        .await
        .unwrap()
        .0;
    let (entered, observed) = oneshot::channel();
    let (release, wait) = oneshot::channel();
    *store.next.lock().unwrap() = Some(PausedPut {
        path: path.clone(),
        entered,
        release: wait,
    });
    let server = h.server.clone();
    let migration = tokio::spawn(async move {
        loop {
            server
                .auth
                .as_ref()
                .unwrap()
                .prepare_credentials()
                .await
                .unwrap();
        }
    });
    tokio::time::timeout(std::time::Duration::from_secs(10), observed)
        .await
        .unwrap()
        .unwrap();
    let primary = auth
        .state
        .primary(Family::PersonalToken, id)
        .await
        .unwrap()
        .unwrap()
        .0;
    assert!(primary.outbox.is_empty());
    for _ in 0..8 {
        let progress = auth
            .reconcile_account_audit(h.server.cells().unwrap().as_ref(), true)
            .await
            .unwrap();
        assert_eq!(progress.acknowledged, 0);
    }
    assert_eq!(
        auth.state
            .store
            .get_with_etag_bounded(&path, MAX_MATERIAL as u64)
            .await
            .unwrap()
            .0,
        original
    );
    migration.abort();
    assert!(migration.await.unwrap_err().is_cancelled());
    drop(release);
    prepare(&h).await;
    assert!(auth.verify_personal_token(&token).await.is_some());
    assert!(
        auth.state
            .primary(Family::PersonalToken, id)
            .await
            .unwrap()
            .unwrap()
            .0
            .outbox
            .is_empty()
    );
    h.close().await;
}

impl Harness {
    /// Seed an expired PAT through credential preparation without advancing the host clock.
    pub(crate) async fn expired_personal_token(&self) -> String {
        let auth = self.server.auth.as_ref().unwrap();
        reset_preparation(auth).await;
        let (_, token) = legacy(auth, Family::PersonalToken, true, true).await;
        prepare(self).await;
        token
    }
}
