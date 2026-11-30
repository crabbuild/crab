use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn fresh_oidc_proof_links_a_new_identity_to_the_same_account_without_enrollment_or_session_upgrade()
 {
    let h = Harness::new(false).await;
    let parent = h.login().await;
    let account = h.account_id("alice-id").await;
    let original = h.json("/api/session", &parent).await;
    let target = target(&h).await;
    let flow = request(
        &h,
        &parent,
        own_source(&h, &parent).await,
        target.connection,
    )
    .await;
    let started = flow.request.clone();
    let flow = source(&h, &parent, flow).await;
    h.provider
        .claims
        .lock()
        .await
        .insert("sub".into(), json!("new-linked-subject"));
    let response = finish(&h, &parent, &flow).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[header::LOCATION],
        requests::account_url(started.request_id)
    );
    assert!(
        !response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .any(|value| value.to_str().unwrap().starts_with("crab_session="))
    );
    assert_eq!(
        status(&h, &parent, started.request_id).await["state"],
        "linked"
    );
    let identity = identities::Identity {
        connection: target.connection,
        identity: IdentityKey {
            issuer: h.provider.issuer.clone(),
            subject: "new-linked-subject".into(),
        },
    };
    let binding = h
        .server
        .cells()
        .unwrap()
        .query::<identities::LookupIdentity>(Address::Directory, None, identity.clone())
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(binding.account, account);
    assert_eq!(
        h.server
            .cells()
            .unwrap()
            .query::<LookupAccounts>(Address::Directory, None, vec![identity.identity])
            .await
            .unwrap()
            .output,
        vec![None]
    );
    assert_eq!(binding_count(&h, account).await, 2);
    assert_eq!(audit(&h, account).await.len(), 1);
    assert_eq!(h.json("/api/session", &parent).await, original);
    let list = h.json("/api/account/identities", &parent).await;
    assert!(
        list["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == json!(binding.id) && row["current"] == false)
    );
    let login = h.login_connection(target.connection).await;
    assert_eq!(
        h.json("/api/session", &login).await["account"],
        json!(account)
    );
    assert_eq!(
        h.http
            .get(format!("{}/api/repos/team/private/members", h.origin))
            .header(header::COOKIE, login)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn signed_source_auth_time_is_required_even_when_other_assurance_claims_are_present() {
    for time in [
        Value::Null,
        json!(now_epoch().unwrap() - 120),
        json!(now_epoch().unwrap() + 600),
    ] {
        let h = Harness::new(false).await;
        let parent = h.login().await;
        let account = h.account_id("alice-id").await;
        let target = target(&h).await;
        let flow = request(
            &h,
            &parent,
            own_source(&h, &parent).await,
            target.connection,
        )
        .await;
        let before = h.provider.exchanges.load(Ordering::SeqCst);
        h.provider.claims.lock().await.extend(
            serde_json::from_value::<serde_json::Map<String, Value>>(
                json!({"auth_time":time,"acr":"urn:claimed:mfa","amr":["mfa"]}),
            )
            .unwrap(),
        );
        let response = finish(&h, &parent, &flow).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            status(&h, &parent, flow.request.request_id).await["state"],
            "failed"
        );
        assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), before + 1);
        assert_eq!(binding_count(&h, account).await, 1);
        assert!(audit(&h, account).await.is_empty());
        h.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn old_stage_callback_with_current_cookie_and_wrong_connection_never_consumes_target() {
    for same_connection in [false, true] {
        let h = Harness::new(false).await;
        let parent = h.login().await;
        let target = if same_connection {
            h.initial_connection().await
        } else {
            target(&h).await
        };
        let flow = request(
            &h,
            &parent,
            own_source(&h, &parent).await,
            target.connection,
        )
        .await;
        let old_callback = authorize(&h, &flow.authorization).await;
        let response = callback(&h, &parent, &flow.cookie, &old_callback).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let current_cookie = flow_cookie(&response);
        let authorization = response.headers()[header::LOCATION]
            .to_str()
            .unwrap()
            .into();
        let current = BrowserFlow {
            request: flow.request,
            authorization,
            cookie: current_cookie,
        };
        let before = h.provider.exchanges.load(Ordering::SeqCst);
        let wrong_connection = old_callback.replace(
            &h.initial_connection().await.connection.to_string(),
            &Uuid::now_v7().to_string(),
        );
        for rejected in [&old_callback, &wrong_connection] {
            let response = callback(&h, &parent, &current.cookie, rejected).await;
            assert_eq!(response.status(), StatusCode::SEE_OTHER);
            assert!(
                response.headers()[header::LOCATION]
                    .to_str()
                    .unwrap()
                    .contains("auth_error=")
            );
            assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), before);
            assert_eq!(
                status(&h, &parent, current.request.request_id).await["state"],
                "awaiting_target"
            );
        }
        assert_eq!(
            finish(&h, &parent, &current).await.status(),
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            status(&h, &parent, current.request.request_id).await["state"],
            "linked"
        );
        h.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn linking_requires_csrf_and_the_exact_initiating_browser_session() {
    let h = Harness::new(false).await;
    let parent = h.login().await;
    let target = target(&h).await;
    let request = dto::LinkRequest {
        request_id: Uuid::now_v7(),
        source_binding: own_source(&h, &parent).await,
        target_connection: target.connection,
    };
    let before = h.provider.exchanges.load(Ordering::SeqCst);
    let response = h
        .http
        .post(format!("{}/api/account/identities", h.origin))
        .header(header::COOKIE, &parent)
        .header(header::ORIGIN, &h.origin)
        .json(&request)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let first = start(&h, &parent, request.clone()).await;
    let retry = start(&h, &parent, request.clone()).await;
    assert_eq!(retry.authorization, first.authorization);
    assert_eq!(retry.cookie, first.cookie);
    let another_parent = h.login().await;
    let response = post(
        &h,
        &another_parent,
        "/api/account/identities",
        json!(request),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let callback_url = authorize(&h, &first.authorization).await;
    assert_eq!(
        callback(&h, &another_parent, &first.cookie, &callback_url)
            .await
            .status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), before + 1); // only the second normal login
    assert_eq!(
        status(&h, &parent, first.request.request_id).await["state"],
        "awaiting_source"
    );
    assert_eq!(
        callback(&h, &parent, &first.cookie, &callback_url)
            .await
            .status(),
        StatusCode::SEE_OTHER
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_source_identity_and_stopped_connections_are_refused_without_target_enrollment() {
    for condition in ["wrong_identity", "source_disabled", "target_disabled"] {
        let h = Harness::new(false).await;
        let parent = h.login().await;
        let account = h.account_id("alice-id").await;
        let target = target(&h).await;
        let flow = request(
            &h,
            &parent,
            own_source(&h, &parent).await,
            target.connection,
        )
        .await;
        let callback_url = authorize(&h, &flow.authorization).await;
        if condition == "wrong_identity" {
            h.provider
                .claims
                .lock()
                .await
                .insert("sub".into(), json!("bob-id"));
        } else if condition == "source_disabled" {
            h.disable_connection(h.initial_connection().await.connection)
                .await;
        } else {
            h.disable_connection(target.connection).await;
        }
        let before = h.provider.exchanges.load(Ordering::SeqCst);
        assert_eq!(
            callback(&h, &parent, &flow.cookie, &callback_url)
                .await
                .status(),
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            h.provider.exchanges.load(Ordering::SeqCst),
            before + usize::from(condition == "wrong_identity")
        );
        assert_eq!(binding_count(&h, account).await, 1);
        assert!(audit(&h, account).await.is_empty());
        h.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn github_only_accounts_receive_an_explicit_audited_recovery_requirement() {
    let h = Harness::new_github().await;
    let parent = h.login().await;
    let target = target(&h).await;
    let response = post(
        &h,
        &parent,
        "/api/account/identities",
        json!(dto::LinkRequest {
            request_id: Uuid::now_v7(),
            source_binding: own_source(&h, &parent).await,
            target_connection: target.connection
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response: Value = response.json().await.unwrap();
    assert_eq!(response["error"]["code"], "oidc_authentication_required");
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("audited account recovery")
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn target_reservations_cannot_be_retargeted_or_reactivated_by_verified_linking() {
    for other_account in [false, true] {
        let h = Harness::new(false).await;
        let parent = h.login().await;
        let account = h.account_id("alice-id").await;
        let target = target(&h).await;
        let reserved_account = if other_account {
            h.account_id("bob-id").await
        } else {
            account
        };
        let outcome = h
            .server
            .cells()
            .unwrap()
            .command::<identities::OperatorSetBinding>(
                Address::Directory,
                crate::app::mutation_identity().unwrap(),
                identities::OperatorChange {
                    actor: account,
                    connection_version: target.draft_version,
                    account: reserved_account,
                    identity: identities::Identity {
                        connection: target.connection,
                        identity: IdentityKey {
                            issuer: h.provider.issuer.clone(),
                            subject: "alice-id".into(),
                        },
                    },
                    expected_version: 0,
                    active: true,
                    reason: "Preserve an existing immutable fixture identity reservation".into(),
                },
            )
            .await
            .unwrap()
            .output;
        let identities::Outcome::Applied(mut reservation) = outcome else {
            panic!("reservation fixture failed")
        };
        if !other_account {
            let outcome = h
                .server
                .cells()
                .unwrap()
                .command::<identities::OperatorSetBinding>(
                    Address::Directory,
                    crate::app::mutation_identity().unwrap(),
                    identities::OperatorChange {
                        actor: account,
                        connection_version: target.draft_version,
                        account: reserved_account,
                        identity: reservation.identity.clone(),
                        expected_version: reservation.version,
                        active: false,
                        reason:
                            "Retire the fixture method without releasing its immutable reservation"
                                .into(),
                    },
                )
                .await
                .unwrap()
                .output;
            let identities::Outcome::Applied(retired) = outcome else {
                panic!("fixture retirement failed")
            };
            reservation = retired;
        }
        let flow = request(
            &h,
            &parent,
            own_source(&h, &parent).await,
            target.connection,
        )
        .await;
        let flow = source(&h, &parent, flow).await;
        assert_eq!(
            finish(&h, &parent, &flow).await.status(),
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            status(&h, &parent, flow.request.request_id).await["state"],
            "identity_unavailable"
        );
        assert_eq!(
            h.server
                .cells()
                .unwrap()
                .query::<identities::GetBinding>(Address::Directory, None, reservation.id)
                .await
                .unwrap()
                .output,
            Some(reservation)
        );
        assert!(audit(&h, account).await.is_empty());
        h.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn github_parent_can_use_its_existing_oidc_method_without_receiving_action_assurance_or_groups()
 {
    let h = Harness::new(false).await;
    let account = h.account_id("alice-id").await;
    let source_id = h
        .server
        .cells()
        .unwrap()
        .query::<identities::LookupIdentity>(
            Address::Directory,
            None,
            identities::Identity {
                connection: h.initial_connection().await.connection,
                identity: IdentityKey {
                    issuer: h.provider.issuer.clone(),
                    subject: "alice-id".into(),
                },
            },
        )
        .await
        .unwrap()
        .output
        .unwrap()
        .id;
    let (parent, _secret) = github_parent(&h, account).await;
    let original = parent_facts(&h, &parent).await;
    assert!(original.0.authentication.auth_time.is_none());
    assert!(original.1.is_empty());
    let target = target(&h).await;
    let flow = request(&h, &parent, source_id, target.connection).await;
    h.provider.claims.lock().await.extend(
        serde_json::from_value::<serde_json::Map<String, Value>>(
            json!({"groups":["action-proof-only"],"acr":"urn:claimed:assurance","amr":["mfa"]}),
        )
        .unwrap(),
    );
    let flow = source(&h, &parent, flow).await;
    assert_eq!(
        finish(&h, &parent, &flow).await.status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        status(&h, &parent, flow.request.request_id).await["state"],
        "linked"
    );
    assert_eq!(parent_facts(&h, &parent).await, original);
    assert_eq!(audit(&h, account).await.len(), 1);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn github_target_proves_identity_possession_after_oidc_without_email_scope_or_a_new_account()
{
    let h = Harness::new(false).await;
    let parent = h.login().await;
    let account = h.account_id("alice-id").await;
    let (target, _secret) = github_runtime(&h).await;
    let flow = request(
        &h,
        &parent,
        own_source(&h, &parent).await,
        target.connection,
    )
    .await;
    let flow = source(&h, &parent, flow).await;
    let url = url::Url::parse(&flow.authorization).unwrap();
    assert!(
        url.query_pairs()
            .any(|(key, value)| key == "scope" && value == "read:user")
    );
    assert_eq!(
        finish(&h, &parent, &flow).await.status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        status(&h, &parent, flow.request.request_id).await["state"],
        "linked"
    );
    let cookie = h.login_connection(target.connection).await;
    assert_eq!(
        h.json("/api/session", &cookie).await["account"],
        json!(account)
    );
    assert_eq!(binding_count(&h, account).await, 2);
    assert_eq!(audit(&h, account).await.len(), 1);
    assert!(
        parent_facts(&h, &cookie)
            .await
            .0
            .authentication
            .auth_time
            .is_none()
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn identity_only_oidc_proof_does_not_require_profile_names_for_valid_long_subjects() {
    let h = Harness::new(false).await;
    let parent = h.login().await;
    let account = h.account_id("alice-id").await;
    let original = h.initial_connection().await;
    let long_subject = "subject".repeat(100);
    let outcome = h
        .server
        .cells()
        .unwrap()
        .command::<identities::OperatorSetBinding>(
            Address::Directory,
            crate::app::mutation_identity().unwrap(),
            identities::OperatorChange {
                actor: account,
                connection_version: original.draft_version,
                account,
                identity: identities::Identity {
                    connection: original.connection,
                    identity: IdentityKey {
                        issuer: h.provider.issuer.clone(),
                        subject: long_subject.clone(),
                    },
                },
                expected_version: 0,
                active: true,
                reason:
                    "Model an existing approved method whose OIDC subject is not a display name"
                        .into(),
            },
        )
        .await
        .unwrap()
        .output;
    let identities::Outcome::Applied(binding) = outcome else {
        panic!("fixture binding failed")
    };
    let target = target(&h).await;
    let flow = request(&h, &parent, binding.id, target.connection).await;
    h.provider.claims.lock().await.extend(
        serde_json::from_value::<serde_json::Map<String, Value>>(
            json!({"sub":long_subject,"preferred_username":Value::Null}),
        )
        .unwrap(),
    );
    let flow = source(&h, &parent, flow).await;
    assert_eq!(
        status(&h, &parent, flow.request.request_id).await["state"],
        "awaiting_target"
    );
    h.provider.claims.lock().await.clear();
    assert_eq!(
        finish(&h, &parent, &flow).await.status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        status(&h, &parent, flow.request.request_id).await["state"],
        "linked"
    );
    assert_eq!(audit(&h, account).await.len(), 1);
    h.close().await;
}
