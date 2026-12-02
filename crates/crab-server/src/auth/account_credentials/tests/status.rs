use super::*;
use crate::tests::auth_state::{DelayedAuth, PausedPut};
use reqwest::Method;
use serde_json::{Value, json};
use tokio::sync::oneshot;

#[tokio::test(flavor = "multi_thread")]
async fn old_revision_status_retires_the_credential_without_invalidating_a_new_sign_in() {
    for family in [Family::PersonalToken, Family::S3Key] {
        let store = Arc::new(DelayedAuth::default());
        let h = Harness::with_ci_key_store(
            "credential-status-revision",
            None,
            crab_storage::Store::new(store.clone()),
        )
        .await;
        let old_cookie = h.login().await;
        let old = actor(&h, &old_cookie).await;
        let auth = h.server.auth.as_ref().unwrap();
        let family_path = match family {
            Family::PersonalToken => "personal-access-tokens",
            Family::S3Key => "s3-access-keys",
        };
        let request_id = Uuid::now_v7();
        let mut body = json!({"name":"old revision","request_id":request_id,"expected_sign_in_id":old.sign_in_id,"expires_in_days":1});
        match family {
            Family::PersonalToken => body["scopes"] = json!(["repo"]),
            Family::S3Key => body["scope"] = json!("read"),
        }
        let cid = auth
            .credential_id(&authority::identity_key(&old.identity), family, request_id)
            .unwrap();
        let (entered, observed) = oneshot::channel();
        let (release, wait) = oneshot::channel();
        *store.next.lock().unwrap() = Some(PausedPut {
            path: auth.state.primary_path(family, cid),
            entered,
            release: wait,
        });
        let csrf = h.json("/api/session", &old_cookie).await["csrf"]
            .as_str()
            .unwrap()
            .to_owned();
        let issuance = h
            .http
            .post(format!("{}/api/{family_path}", h.origin))
            .header("cookie", &old_cookie)
            .header("origin", &h.origin)
            .header("x-csrf-token", csrf)
            .json(&body);
        let issuance = tokio::spawn(async move { issuance.send().await });
        tokio::time::timeout(std::time::Duration::from_secs(10), observed)
            .await
            .unwrap()
            .unwrap();
        let captured = auth.state.primary(family, cid).await.unwrap().unwrap().0;
        let revision = auth
            .account_state(&old.identity.subject)
            .await
            .unwrap()
            .revision;
        auth.set_account_suspended([1; 32], &old.identity.subject, revision, true)
            .await
            .unwrap();
        h.drain_account_audit().await;
        let suspended = auth.account_state(&old.identity.subject).await.unwrap();
        auth.set_account_suspended([1; 32], &old.identity.subject, suspended.revision, false)
            .await
            .unwrap();
        h.drain_account_audit().await;
        let current_cookie = h.login().await;
        let current = h.json("/api/session", &current_cookie).await;
        assert!(current["user"].is_object());
        assert_ne!(current["sign_in_id"], json!(old.sign_in_id));
        // The already-admitted writer can finish pinned to its old revision.
        // Its response boundary need not acknowledge that now-dead credential.
        release.send(()).unwrap();
        let _response = issuance.await.unwrap().unwrap();
        let admitted = auth.state.primary(family, cid).await.unwrap().unwrap().0;
        assert_eq!(admitted.phase, CredentialRequestState::Active);
        assert_eq!(
            admitted.facts.as_ref().unwrap().account_revision,
            captured.facts.as_ref().unwrap().account_revision
        );
        assert!(
            auth.state
                .live_credential(auth.issuer(), family, cid)
                .await
                .unwrap()
                .is_none()
        );
        let status_path = format!("/api/{family_path}/requests/status");
        let response = h
            .write(Method::POST, &status_path, &current_cookie, body.clone())
            .await;
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let resolved: Value = response.json().await.unwrap();
        assert_eq!(resolved["state"], "revoked");
        let terminal = auth.state.primary(family, cid).await.unwrap().unwrap().0;
        assert_eq!(terminal.outbox.len(), 2);
        assert!(matches!(
            terminal.outbox[1].delta.initiator,
            Initiator::CredentialMaintenance
        ));
        assert!(matches!(
            terminal.outbox[1].delta.change,
            audit::Change::CredentialRevoked {
                reason: audit::CredentialRevocation::AccountChanged,
                ..
            }
        ));
        for path in [status_path, format!("/api/{family_path}/requests/cancel")] {
            let response = h
                .write(Method::POST, &path, &current_cookie, body.clone())
                .await;
            assert_eq!(response.status(), reqwest::StatusCode::OK);
            assert_eq!(response.json::<Value>().await.unwrap(), resolved);
        }
        assert!(auth.state.primary(family, cid).await.unwrap().unwrap().0 == terminal);
        assert_eq!(
            h.json("/api/session", &current_cookie).await["sign_in_id"],
            current["sign_in_id"]
        );
        h.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn expired_status_preserves_binding_failures_and_uses_one_reserved_maintenance_event() {
    for family in [Family::PersonalToken, Family::S3Key] {
        for corrupt in [None, Some("index"), Some("material")] {
            let h = Harness::with_ci_key("credential-status-expiry").await;
            let cookie = h.login().await;
            let current = actor(&h, &cookie).await;
            let auth = h.server.auth.as_ref().unwrap();
            let target = authority::identity_key(&current.identity);
            let historical_sign_in = Uuid::new_v4();
            let scope = match family {
                Family::PersonalToken => {
                    Scope::PersonalToken([crate::auth::personal_tokens::Scope::Repo].into())
                }
                Family::S3Key => Scope::S3Key(crate::auth::s3_keys::Scope::Read),
            };
            let captured = Input::new(
                Uuid::now_v7(),
                historical_sign_in,
                "expired",
                Some(1),
                scope.clone(),
            )
            .unwrap();
            let cid = auth
                .credential_id(&target, family, captured.request_id)
                .unwrap();
            let generation = auth
                .state
                .reserve_index(&target, family, cid)
                .await
                .unwrap();
            let secret = match family {
                Family::PersonalToken => material(cid).0,
                Family::S3Key => SecretMaterial::S3Key {
                    salt: "cd".repeat(32),
                },
            };
            let material_body = Material {
                format: 2,
                id: cid,
                family,
                secret,
            }
            .bytes()
            .unwrap();
            auth.state
                .store
                .create_strict(
                    &auth.state.material_path(family, cid),
                    material_body.clone(),
                )
                .await
                .unwrap();
            // A complete historical authority fixture, including its original
            // issued event, leaves immutable material byte-identical throughout.
            let created_at = now_epoch().unwrap() - 2 * DAY;
            let revision = auth
                .account_state(&current.identity.subject)
                .await
                .unwrap()
                .revision;
            let mut primary = Primary {
                format: 2,
                id: cid,
                target: target.clone(),
                family,
                origin: Origin::Request {
                    input: captured.clone(),
                    digest: request_digest(&target, &captured).unwrap(),
                },
                name: captured.name.clone(),
                scope,
                facts: Some(Facts {
                    account_revision: revision,
                    account_name: current.identity.name.clone(),
                    created_at,
                    expires_at: created_at + DAY,
                    sign_in_id: Some(historical_sign_in),
                }),
                phase: CredentialRequestState::Active,
                material_digest: Some(*blake3::hash(&material_body).as_bytes()),
                index_generation: Some(generation),
                cancellation: None,
                revision: 1,
                outbox: Vec::new(),
            };
            let delta = Delta {
                id: Uuid::new_v4(),
                occurred_at_ms: created_at * 1000,
                previous_revision: 0,
                revision: 1,
                initiator: Initiator::Browser {
                    sign_in_id: historical_sign_in,
                },
                change: primary.issued_change().unwrap(),
            };
            let digest = primary.event(delta.clone()).digest().unwrap();
            primary.outbox.push(PendingEvent { delta, digest });
            primary.reserve_revoke().unwrap();
            auth.state
                .store
                .create_strict(
                    &auth.state.primary_path(family, cid),
                    primary.bytes().unwrap(),
                )
                .await
                .unwrap();
            match corrupt {
                Some("index") => {
                    let (mut index, checkpoint) =
                        auth.state.index(&target, family).await.unwrap().unwrap();
                    index.ids.remove(&cid);
                    index.revision += 1;
                    auth.state
                        .store
                        .update(
                            &auth.state.index_path(&target, family),
                            index.bytes().unwrap(),
                            checkpoint,
                        )
                        .await
                        .unwrap();
                }
                Some("material") => {
                    auth.state
                        .store
                        .put_overwrite(
                            &auth.state.material_path(family, cid),
                            Bytes::from_static(b"corrupt"),
                        )
                        .await
                        .unwrap();
                }
                None => (),
                _ => unreachable!(),
            }
            let family_path = match family {
                Family::PersonalToken => "personal-access-tokens",
                Family::S3Key => "s3-access-keys",
            };
            let mut body = json!({"name":captured.name,"request_id":captured.request_id,"expected_sign_in_id":captured.expected_sign_in_id,"expires_in_days":1});
            match family {
                Family::PersonalToken => body["scopes"] = json!(["repo"]),
                Family::S3Key => body["scope"] = json!("read"),
            }
            let response = h
                .write(
                    Method::POST,
                    &format!("/api/{family_path}/requests/status"),
                    &cookie,
                    body,
                )
                .await;
            let stored = auth.state.primary(family, cid).await.unwrap().unwrap().0;
            if corrupt.is_some() {
                assert_eq!(response.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
                assert!(stored == primary);
            } else {
                assert_eq!(response.status(), reqwest::StatusCode::OK);
                assert_eq!(response.json::<Value>().await.unwrap()["state"], "revoked");
                assert_eq!(stored.outbox.len(), 2);
                assert!(matches!(
                    stored.outbox[1].delta.change,
                    audit::Change::CredentialRevoked {
                        reason: audit::CredentialRevocation::Expired,
                        ..
                    }
                ));
                assert_eq!(
                    auth.state
                        .store
                        .get_with_etag_bounded(
                            &auth.state.material_path(family, cid),
                            MAX_MATERIAL as u64
                        )
                        .await
                        .unwrap()
                        .0,
                    material_body
                );
            }
            assert_eq!(
                h.json("/api/session", &cookie).await["sign_in_id"],
                json!(current.sign_in_id)
            );
            h.close().await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn status_rechecks_a_captured_active_primary_after_concurrent_revocation_cleanup() {
    let store = Arc::new(DelayedAuth::default());
    let h = Harness::with_ci_key_store(
        "credential-status-cleanup",
        None,
        crab_storage::Store::new(store.clone()),
    )
    .await;
    let cookie = h.login().await;
    let session = actor(&h, &cookie).await;
    let auth = h.server.auth.as_ref().unwrap();
    let captured = input(&session);
    let authority::Creation::Issued(created) = auth
        .issue_credential(&session.identity, &session, captured.clone(), material)
        .await
        .unwrap()
    else {
        panic!("not issued");
    };
    let id = created.summary.id;
    let (entered, observed) = oneshot::channel();
    let (release, wait) = oneshot::channel();
    *store.next_get.lock().unwrap() = Some(crate::tests::auth_state::PausedGet {
        path: auth.state.primary_path(Family::PersonalToken, id),
        entered,
        release: wait,
    });
    let csrf = h.json("/api/session", &cookie).await["csrf"]
        .as_str()
        .unwrap()
        .to_owned();
    let body = json!({"name":captured.name,"request_id":captured.request_id,"expected_sign_in_id":captured.expected_sign_in_id,"expires_in_days":captured.expires_in_days,"scopes":["repo"]});
    let request = h
        .http
        .post(format!(
            "{}/api/personal-access-tokens/requests/status",
            h.origin
        ))
        .header("cookie", &cookie)
        .header("origin", &h.origin)
        .header("x-csrf-token", csrf)
        .json(&body);
    let inspection = tokio::spawn(async move { request.send().await });
    tokio::time::timeout(std::time::Duration::from_secs(10), observed)
        .await
        .unwrap()
        .unwrap();
    auth.delete_credential(&session.identity, &session, Family::PersonalToken, id)
        .await
        .unwrap();
    h.drain_account_audit().await;
    let terminal = auth
        .state
        .primary(Family::PersonalToken, id)
        .await
        .unwrap()
        .unwrap()
        .0;
    assert_eq!(terminal.phase, CredentialRequestState::Revoked);
    assert!(terminal.outbox.is_empty());
    assert!(matches!(
        auth.state
            .store
            .get_with_etag_bounded(
                &auth.state.material_path(Family::PersonalToken, id),
                MAX_MATERIAL as u64
            )
            .await,
        Err(StorageError::NotFound { .. })
    ));
    release.send(()).unwrap();
    let response = inspection.await.unwrap().unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(response.json::<Value>().await.unwrap()["state"], "revoked");
    assert!(
        auth.state
            .primary(Family::PersonalToken, id)
            .await
            .unwrap()
            .unwrap()
            .0
            == terminal
    );
    assert_eq!(
        h.json("/api/session", &cookie).await["sign_in_id"],
        json!(session.sign_in_id)
    );
    h.close().await;
}
