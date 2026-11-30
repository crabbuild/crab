use super::*;

#[tokio::test]
async fn credentials_do_not_revive_after_connection_or_identity_binding_reapproval() {
    use crate::tests::http::credential_authority::{Change, retire};
    let h = Harness::with_ci_key("qualified-s3").await;
    let auth = h.server.auth.as_ref().unwrap();
    for change in [Change::Connection, Change::Binding] {
        let cookie = h.login().await;
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, cookie.parse().unwrap());
        let principal = auth.principal(&headers).await.unwrap();
        let account = principal.account_id().unwrap();
        let parent = principal.user_session().unwrap();
        let (_, issuer) = manager(&h.server, &principal).await.unwrap();
        let created = auth
            .create_s3_key(
                &issuer,
                CreateRequest {
                    name: "source-bound".into(),
                    scope: Scope::Write,
                    expires_in_days: Some(90),
                },
            )
            .await
            .unwrap();
        assert!(
            auth.s3_credential(&created.summary.access_key_id)
                .await
                .unwrap()
                .is_some()
        );
        retire(&h.server, account, &parent.context.identity, change).await;
        assert!(
            auth.s3_credential(&created.summary.access_key_id)
                .await
                .unwrap()
                .is_none(),
            "{change:?}"
        );
        assert!(manager(&h.server, &principal).await.is_err());
        assert!(matches!(
            auth.create_s3_key(
                &issuer,
                CreateRequest {
                    name: "source-bound".into(),
                    scope: Scope::Write,
                    expires_in_days: Some(90)
                }
            )
            .await,
            Err(AuthError::AccountChanged)
        ));
        // Retired credentials remain visible and revocable; the native source
        // must not disappear from the owner's credential inventory.
        let cookie = h.login().await;
        headers.insert(header::COOKIE, cookie.parse().unwrap());
        let fresh = auth.principal(&headers).await.unwrap();
        let (_, fresh_issuer) = manager(&h.server, &fresh).await.unwrap();
        assert_eq!(fresh_issuer.account(), account);
        assert_eq!(
            auth.state
                .list_credentials::<StoredKey>(account)
                .await
                .unwrap()
                .len(),
            1
        );
        auth.state
            .revoke_credential::<StoredKey>(
                account,
                parse_access_key_id(&created.summary.access_key_id).unwrap(),
            )
            .await
            .unwrap();
    }
    h.close().await;
}

#[tokio::test]
async fn malformed_or_unqualified_records_refuse_without_reinterpreting_legacy_credentials() {
    use bytes::Bytes;
    use object_store::path::Path as ObjectPath;
    use serde_json::{Value, json};
    let h = Harness::with_ci_key("qualified-s3").await;
    let auth = h.server.auth.as_ref().unwrap();
    let cookie = h.login().await;
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    let principal = auth.principal(&headers).await.unwrap();
    let account = principal.account_id().unwrap();
    let (_, issuer) = manager(&h.server, &principal).await.unwrap();
    let created = auth
        .create_s3_key(
            &issuer,
            CreateRequest {
                name: "source-bound".into(),
                scope: Scope::Write,
                expires_in_days: Some(90),
            },
        )
        .await
        .unwrap();
    let id = parse_access_key_id(&created.summary.access_key_id).unwrap();
    let path = ObjectPath::from(format!(
        "{}/{}/{}.json",
        auth.state.prefix,
        StoredKey::RECORDS,
        id.simple()
    ));
    let original = auth
        .state
        .store
        .get_with_etag_bounded(&path, 8192)
        .await
        .unwrap()
        .0;
    let saved: Value = serde_json::from_slice(&original).unwrap();
    for change in [
        "format",
        "id",
        "missing_id",
        "expired",
        "missing_context",
        "connection",
        "binding",
        "binding_version",
        "incarnation",
        "generation",
        "issuer",
        "json",
    ] {
        let mut invalid = saved.clone();
        match change {
            "format" => invalid["format"] = json!(3),
            "id" => invalid["id"] = json!(Uuid::now_v7()),
            "missing_id" => {
                invalid.as_object_mut().unwrap().remove("id");
            }
            "expired" => invalid["expires_at"] = json!(now_epoch().unwrap() - 1),
            "missing_context" => {
                invalid.as_object_mut().unwrap().remove("context");
            }
            "connection" => invalid["context"]["connection"]["connection"] = json!(Uuid::now_v7()),
            "binding" => invalid["context"]["binding"]["id"] = json!(Uuid::now_v7()),
            "binding_version" => {
                invalid["context"]["binding"]["version"] =
                    json!(saved["context"]["binding"]["version"].as_u64().unwrap() + 1)
            }
            "incarnation" => {
                invalid["context"]["binding"]["incarnation"] =
                    json!(saved["context"]["binding"]["incarnation"].as_u64().unwrap() + 1)
            }
            "generation" => {
                invalid["context"]["connection"]["generation"] = json!(
                    saved["context"]["connection"]["generation"]
                        .as_u64()
                        .unwrap()
                        + 1
                )
            }
            "issuer" => invalid["issuer"] = json!("https://unqualified.example"),
            _ => {}
        }
        let bytes = if change == "json" {
            Bytes::from_static(b"{")
        } else {
            Bytes::from(serde_json::to_vec(&invalid).unwrap())
        };
        auth.state
            .store
            .put_overwrite(&path, bytes.clone())
            .await
            .unwrap();
        assert!(
            auth.s3_credential(&created.summary.access_key_id)
                .await
                .unwrap()
                .is_none(),
            "{change}"
        );
        assert_eq!(
            auth.state
                .store
                .get_with_etag_bounded(&path, 8192)
                .await
                .unwrap()
                .0,
            bytes
        );
    }
    auth.state
        .store
        .put_overwrite(&path, original.clone())
        .await
        .unwrap();
    assert!(
        auth.s3_credential(&created.summary.access_key_id)
            .await
            .unwrap()
            .is_some()
    );
    let legacy_path = ObjectPath::from(format!(
        "{}/account-s3-keys/{}.json",
        auth.state.prefix,
        id.simple()
    ));
    let mut legacy = saved;
    legacy["format"] = json!(3);
    legacy.as_object_mut().unwrap().remove("context");
    let legacy_bytes = Bytes::from(serde_json::to_vec(&legacy).unwrap());
    auth.state
        .store
        .put_overwrite(&legacy_path, legacy_bytes.clone())
        .await
        .unwrap();
    auth.state.store.delete(&path).await.unwrap();
    assert!(
        auth.s3_credential(&created.summary.access_key_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        auth.state
            .list_credentials::<StoredKey>(account)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        auth.state
            .store
            .get_with_etag_bounded(&legacy_path, 8192)
            .await
            .unwrap()
            .0,
        legacy_bytes
    );
    h.close().await;
}

#[tokio::test]
async fn independent_connections_do_not_import_original_scim_but_share_uuid_operator_holds() {
    use crate::cells::directory::{IdentityKey, identities::Identity as QualifiedIdentity};
    use crate::tests::http::credential_authority::independent_connection;
    let h = Harness::with_ci_key("source-isolation-s3").await;
    let auth = h.server.auth.as_ref().unwrap();
    let initial = h.initial_connection().await;
    let cookie = h.login().await;
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    let original = auth.principal(&headers).await.unwrap();
    let account = original.account_id().unwrap();
    let identity = original.identity().unwrap();
    let (_, original_issuer) = manager(&h.server, &original).await.unwrap();
    let first = auth
        .create_s3_key(
            &original_issuer,
            CreateRequest {
                name: "source-bound".into(),
                scope: Scope::Write,
                expires_in_days: Some(90),
            },
        )
        .await
        .unwrap();
    let revocable = auth
        .create_s3_key(
            &original_issuer,
            CreateRequest {
                name: "source-bound".into(),
                scope: Scope::Write,
                expires_in_days: Some(90),
            },
        )
        .await
        .unwrap();
    let second_connection = independent_connection(&h, account, &identity).await;
    let cookie = h.login_connection(second_connection).await;
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    let independent = auth.principal(&headers).await.unwrap();
    assert_eq!(independent.account_id(), Some(account));
    assert_eq!(independent.identity(), original.identity());
    let (_, independent_issuer) = manager(&h.server, &independent).await.unwrap();
    let second = auth
        .create_s3_key(
            &independent_issuer,
            CreateRequest {
                name: "source-bound".into(),
                scope: Scope::Write,
                expires_in_days: Some(90),
            },
        )
        .await
        .unwrap();
    let source = QualifiedIdentity {
        connection: initial.connection,
        identity: IdentityKey {
            issuer: identity.issuer.clone(),
            subject: identity.subject.clone(),
        },
    };
    let mut foreign = source.clone();
    foreign.connection = second_connection;
    let managed = crate::auth::accounts::Managed {
        id: Uuid::now_v7(),
        version: 1,
        active: false,
    };
    assert!(matches!(
        auth.apply_managed(&foreign, managed).await,
        Err(AuthError::Invalid)
    ));
    assert!(
        auth.s3_credential(&first.summary.access_key_id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        auth.s3_credential(&second.summary.access_key_id)
            .await
            .unwrap()
            .is_some()
    );
    auth.apply_managed(&source, managed).await.unwrap();
    assert!(
        auth.s3_credential(&first.summary.access_key_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        auth.s3_credential(&second.summary.access_key_id)
            .await
            .unwrap()
            .is_some()
    );
    // The other current linked browser can inspect and revoke the same UUID's
    // credentials even when their original source is no longer eligible.
    let (_, linked_manager) = manager(&h.server, &independent).await.unwrap();
    assert_eq!(linked_manager.account(), account);
    assert_eq!(
        auth.state
            .list_credentials::<StoredKey>(account)
            .await
            .unwrap()
            .len(),
        3
    );
    auth.state
        .revoke_credential::<StoredKey>(
            account,
            parse_access_key_id(&revocable.summary.access_key_id).unwrap(),
        )
        .await
        .unwrap();
    assert!(
        auth.s3_credential(&second.summary.access_key_id)
            .await
            .unwrap()
            .is_some()
    );
    let current = auth.account_state(account).await.unwrap();
    let held = auth
        .set_account_suspended(account, current.revision, true)
        .await
        .unwrap();
    assert!(
        auth.s3_credential(&second.summary.access_key_id)
            .await
            .unwrap()
            .is_none()
    );
    auth.set_account_suspended(account, held.revision, false)
        .await
        .unwrap();
    auth.apply_managed(
        &source,
        crate::auth::accounts::Managed {
            version: 2,
            active: true,
            ..managed
        },
    )
    .await
    .unwrap();
    assert!(
        auth.s3_credential(&first.summary.access_key_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        auth.s3_credential(&second.summary.access_key_id)
            .await
            .unwrap()
            .is_none()
    );
    let cookie = h.login_connection(second_connection).await;
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    let fresh = auth.principal(&headers).await.unwrap();
    let (_, fresh_issuer) = manager(&h.server, &fresh).await.unwrap();
    let resumed = auth
        .create_s3_key(
            &fresh_issuer,
            CreateRequest {
                name: "source-bound".into(),
                scope: Scope::Write,
                expires_in_days: Some(90),
            },
        )
        .await
        .unwrap();
    assert!(
        auth.s3_credential(&resumed.summary.access_key_id)
            .await
            .unwrap()
            .is_some()
    );
    h.close().await;
}
