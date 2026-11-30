use super::*;
use crate::auth::identity_links::context::Progress;

#[tokio::test(flavor = "multi_thread")]
async fn uncertain_native_commit_replays_exact_saved_intent_without_reexchanging_provider_code() {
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
    let flow = source(&h, &parent, flow).await;
    let auth = h.server.auth.as_ref().unwrap();
    auth.link_commit_fault.store(2, Ordering::SeqCst);
    assert_eq!(
        finish(&h, &parent, &flow).await.status(),
        StatusCode::SEE_OTHER
    );
    let (record, _) = storage::read(auth, state(&flow).key())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.phase, FlowPhase::LinkCommitting);
    let Progress::Committing {
        mutation, input, ..
    } = &storage::link(&record).unwrap().progress
    else {
        panic!("saved exact intent expected")
    };
    let saved_mutation = *mutation;
    let saved_input = input.as_ref().clone();
    assert_eq!(audit(&h, account).await.len(), 1);
    assert_eq!(
        status(&h, &parent, flow.request.request_id).await["state"],
        "linked"
    );
    let replica = Authentication::new(
        auth.config.clone(),
        h.server.catalog.as_ref().unwrap().root(),
        h.server.cells().unwrap(),
    )
    .await
    .unwrap();
    let (retained, _) = storage::read(&replica, state(&flow).key())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        storage::link(&retained).unwrap(),
        storage::link(&record).unwrap()
    );
    let fresh_parent = h.login().await;
    assert_eq!(
        status(&h, &fresh_parent, flow.request.request_id).await["state"],
        "linked"
    );
    let unrelated_parent = h.login_identity("bob-id", "Bob").await;
    assert_eq!(
        h.http
            .get(format!(
                "{}/api/account/identities/requests/{}",
                h.origin, flow.request.request_id
            ))
            .header(header::COOKIE, &unrelated_parent)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let before = h.provider.exchanges.load(Ordering::SeqCst);
    assert_eq!(
        post(
            &h,
            &fresh_parent,
            &format!(
                "/api/account/identities/requests/{}",
                flow.request.request_id
            ),
            json!(null)
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );

    auth.link_commit_fault.store(2, Ordering::SeqCst);
    let replay = post(
        &h,
        &parent,
        &format!(
            "/api/account/identities/requests/{}",
            flow.request.request_id
        ),
        json!(null),
    )
    .await;
    assert_eq!(replay.status(), StatusCode::SERVICE_UNAVAILABLE);
    let (still_pending, _) = storage::read(auth, state(&flow).key())
        .await
        .unwrap()
        .unwrap();
    let Progress::Committing {
        mutation: replayed_mutation,
        input: replayed_input,
        ..
    } = &storage::link(&still_pending).unwrap().progress
    else {
        panic!("same pending intent expected")
    };
    assert_eq!(*replayed_mutation, saved_mutation);
    assert_eq!(**replayed_input, saved_input);
    let response = post(
        &h,
        &parent,
        &format!(
            "/api/account/identities/requests/{}",
            flow.request.request_id
        ),
        json!(null),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.json::<Value>().await.unwrap()["state"], "linked");
    assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), before);
    let event = &audit(&h, account).await[0];
    assert_eq!(event.input, saved_input);
    assert_eq!(binding_count(&h, account).await, 2);
    let (completed, _) = storage::read(auth, state(&flow).key())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(completed.phase, FlowPhase::LinkCompleted);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn source_logout_retires_oidc_step_up_while_github_parent_remains_valid() {
    let h = Harness::new(false).await;
    let account = h.account_id("alice-id").await;
    let (parent, _secret) = github_parent(&h, account).await;
    let original = h.json("/api/session", &parent).await;
    let source_binding = h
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
        .unwrap();
    let target = target(&h).await;
    let flow = request(&h, &parent, source_binding.id, target.connection).await;
    let flow = source(&h, &parent, flow).await;
    let callback_url = authorize(&h, &flow.authorization).await;
    assert_eq!(logout_source(&h).await.status(), StatusCode::OK);
    let before = h.provider.exchanges.load(Ordering::SeqCst);
    let response = callback(&h, &parent, &flow.cookie, &callback_url).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert!(
        response.headers()[header::LOCATION]
            .to_str()
            .unwrap()
            .contains("auth_error=")
    );
    assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), before);
    assert_eq!(h.json("/api/session", &parent).await, original);
    assert_eq!(
        status(&h, &parent, flow.request.request_id).await["state"],
        "failed"
    );
    assert_eq!(binding_count(&h, account).await, 2);
    assert!(audit(&h, account).await.is_empty());
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn deferred_commit_cannot_resume_after_source_logout() {
    let h = Harness::new(false).await;
    let account = h.account_id("alice-id").await;
    let (parent, _secret) = github_parent(&h, account).await;
    let source_binding = h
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
        .unwrap();
    let target = target(&h).await;
    let flow = request(&h, &parent, source_binding.id, target.connection).await;
    let flow = source(&h, &parent, flow).await;
    let auth = h.server.auth.as_ref().unwrap();
    auth.link_commit_fault.store(1, Ordering::SeqCst);
    assert_eq!(
        finish(&h, &parent, &flow).await.status(),
        StatusCode::SEE_OTHER
    );
    let (saved, _) = storage::read(auth, state(&flow).key())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.phase, FlowPhase::LinkCommitting);
    let source_proof = storage::link(&saved).unwrap().source_fence.clone();
    assert_eq!(logout_source(&h).await.status(), StatusCode::OK);
    let before = h.provider.exchanges.load(Ordering::SeqCst);
    assert!(
        post(
            &h,
            &parent,
            &format!(
                "/api/account/identities/requests/{}",
                flow.request.request_id
            ),
            json!(null)
        )
        .await
        .status()
        .is_client_error()
    );
    assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), before);
    let (current, _) = storage::read(auth, state(&flow).key())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        storage::link(&current).unwrap(),
        storage::link(&saved).unwrap()
    );
    assert!(auth.state.validate_link_proof(&source_proof).await.is_err());
    assert_eq!(h.json("/api/session", &parent).await["authenticated"], true);
    assert!(audit(&h, account).await.is_empty());
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn source_binding_and_global_hold_reactivation_cannot_refresh_a_saved_commit() {
    for global_hold in [false, true] {
        let h = Harness::new(false).await;
        let account = h.account_id("alice-id").await;
        let source_binding = h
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
            .unwrap();
        let (parent, _secret) = github_parent(&h, account).await;
        let target = target(&h).await;
        let flow = request(&h, &parent, source_binding.id, target.connection).await;
        let flow = source(&h, &parent, flow).await;
        let csrf = h.json("/api/session", &parent).await["csrf"]
            .as_str()
            .unwrap()
            .to_owned();
        let auth = h.server.auth.as_ref().unwrap();
        auth.link_commit_fault.store(1, Ordering::SeqCst);
        assert_eq!(
            finish(&h, &parent, &flow).await.status(),
            StatusCode::SEE_OTHER
        );
        let (saved, _) = storage::read(auth, state(&flow).key())
            .await
            .unwrap()
            .unwrap();
        if global_hold {
            let current = auth.account_state(account).await.unwrap();
            let held = auth
                .set_account_suspended(account, current.revision, true)
                .await
                .unwrap();
            auth.set_account_suspended(account, held.revision, false)
                .await
                .unwrap();
        } else {
            let mut binding = source_binding;
            for active in [false, true] {
                let outcome=h.server.cells().unwrap().command::<identities::OperatorSetBinding>(Address::Directory,crate::app::mutation_identity().unwrap(),identities::OperatorChange{actor:account,connection_version:h.initial_connection().await.draft_version,account,identity:binding.identity.clone(),expected_version:binding.version,active,reason:"Exercise explicit binding retirement and reactivation around a saved action".into()}).await.unwrap().output;
                let identities::Outcome::Applied(current) = outcome else {
                    panic!("binding lifecycle fixture failed")
                };
                binding = current;
            }
        }
        let before = h.provider.exchanges.load(Ordering::SeqCst);
        let response = h
            .http
            .post(format!(
                "{}/api/account/identities/requests/{}",
                h.origin, flow.request.request_id
            ))
            .header(header::COOKIE, &parent)
            .header(header::ORIGIN, &h.origin)
            .header("x-csrf-token", csrf)
            .send()
            .await
            .unwrap();
        assert!(response.status().is_client_error());
        assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), before);
        let (retained, _) = storage::read(auth, state(&flow).key())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            storage::link(&retained).unwrap(),
            storage::link(&saved).unwrap()
        );
        assert!(audit(&h, account).await.is_empty());
        h.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn actual_retry_lease_expiry_preserves_unknown_intent_and_read_only_committed_facts() {
    let h = Harness::new(false).await;
    let parent = h.login().await;
    let source_binding = own_source(&h, &parent).await;
    let account = h.account_id("alice-id").await;
    let auth = h.server.auth.as_ref().unwrap();
    let mut flows = Vec::new();
    for fault in [2, 1] {
        let target = target(&h).await;
        let flow = request(&h, &parent, source_binding, target.connection).await;
        let flow = source(&h, &parent, flow).await;
        auth.link_commit_fault.store(fault, Ordering::SeqCst);
        assert_eq!(
            finish(&h, &parent, &flow).await.status(),
            StatusCode::SEE_OTHER
        );
        let (record, _) = storage::read(auth, state(&flow).key())
            .await
            .unwrap()
            .unwrap();
        let Progress::Committing { mutation, .. } = &storage::link(&record).unwrap().progress
        else {
            panic!("saved intent expected")
        };
        assert!(record.expires_at <= u64::try_from(mutation.expires_at_ms).unwrap() / 1000);
        flows.push((flow, record));
    }
    // SystemTime is the production clock. A real wait expires consistently
    // issued native leases; no mismatched marker/session/proof fields are forged.
    tokio::time::sleep(std::time::Duration::from_secs(61)).await;
    let fresh_parent = h.login().await;
    assert_eq!(
        status(&h, &fresh_parent, flows[0].0.request.request_id).await["state"],
        "linked"
    );
    assert_eq!(
        status(&h, &parent, flows[1].0.request.request_id).await["state"],
        "expired"
    );
    let before = h.provider.exchanges.load(Ordering::SeqCst);
    for (flow, saved) in &flows {
        let response = post(
            &h,
            &parent,
            &format!(
                "/api/account/identities/requests/{}",
                flow.request.request_id
            ),
            json!(null),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.json::<Value>().await.unwrap()["state"], "expired");
        let (retained, _) = storage::read(auth, state(flow).key())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            storage::link(&retained).unwrap(),
            storage::link(saved).unwrap()
        );
    }
    assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), before);
    assert_eq!(audit(&h, account).await.len(), 1);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shipped_completed_logout_cannot_retire_fresh_oidc_action_proof_or_original_session() {
    let h = Harness::new(false).await;
    let account = h.account_id("alice-id").await;
    let (token, claims) = logout_token_and_claims(&h);
    let mut hash = blake3::Hasher::new();
    hash.update(b"crab logout replay v1\0");
    hash.update(claims["iss"].as_str().unwrap().as_bytes());
    hash.update(b"\0");
    hash.update(claims["jti"].as_str().unwrap().as_bytes());
    let root = h.server.catalog.as_ref().unwrap().root();
    let path = root.path(&format!(
        ".crab/http-server/v1/logout-replays/{}",
        hash.finalize().to_hex()
    ));
    root.store.create_strict(&path,bytes::Bytes::from(json!({"token_digest":blake3::hash(token.as_bytes()).to_hex().to_string(),"expires_at":claims["exp"],"completed":true}).to_string())).await.unwrap();
    let before = root.store.get_with_etag_bounded(&path, 1024).await.unwrap();
    let original = h.login().await;
    let source_binding = own_source(&h, &original).await;
    let (parent, _secret) = github_parent(&h, account).await;
    let parent_before = parent_facts(&h, &parent).await;
    let target = target(&h).await;
    let flow = request(&h, &parent, source_binding, target.connection).await;
    let flow = source(&h, &parent, flow).await;
    let auth = h.server.auth.as_ref().unwrap();
    let (saved, _) = storage::read(auth, state(&flow).key())
        .await
        .unwrap()
        .unwrap();
    let proof = storage::link(&saved).unwrap().source_fence.clone();
    let response = h
        .http
        .post(format!(
            "{}/auth/connections/{}/backchannel-logout",
            h.origin,
            h.initial_connection().await.connection
        ))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair("logout_token", &token)
                .finish(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    auth.state.validate_link_proof(&proof).await.unwrap();
    assert_eq!(
        h.json("/api/session", &original).await["authenticated"],
        true
    );
    assert_eq!(parent_facts(&h, &parent).await, parent_before);
    assert_eq!(
        status(&h, &parent, flow.request.request_id).await["state"],
        "awaiting_target"
    );
    assert_eq!(
        finish(&h, &parent, &flow).await.status(),
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        status(&h, &parent, flow.request.request_id).await["state"],
        "linked"
    );
    let after = root.store.get_with_etag_bounded(&path, 1024).await.unwrap();
    assert_eq!(after.0, before.0);
    assert_eq!(after.1.e_tag, before.1.e_tag);
    assert_eq!(after.1.version, before.1.version);
    assert_eq!(audit(&h, account).await.len(), 1);
    h.close().await;
}
