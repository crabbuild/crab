use super::*;
use crate::AuthProvider;
use crate::cells::{directory::GetDirectoryRevision, tenant::connections::DraftKey};
use fixture::Fixture;
mod fixture;

#[tokio::test]
async fn candidate_uses_only_the_exact_own_tenant_binding_and_rechecks_its_current_incarnation() {
    let f = Fixture::new(0).await;
    let auth = &f.base.auth;
    let before = auth
        .state
        .cells
        .query::<GetDirectoryRevision>(Address::Directory, None, ())
        .await
        .unwrap()
        .output;
    let captured = f.candidate(&f.parent, f.binding.id).await;
    validate_candidate(&auth.state, &captured).await.unwrap();
    assert_eq!(captured.binding, f.binding);
    for binding in [f.base.alice.id, f.bob_binding.id] {
        assert!(matches!(
            candidate(auth, f.tenant, &f.parent, Uuid::now_v7(), binding).await,
            Err(AuthError::Invalid)
        ));
    }
    assert_eq!(
        auth.state
            .cells
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output,
        before
    );
    crate::tests::auth::write::<identities::OperatorSetBinding>(
        &auth.state.cells,
        identities::OperatorChange {
            actor: f.parent.account,
            connection_version: 1,
            account: f.parent.account,
            identity: f.binding.identity.clone(),
            expected_version: 1,
            active: false,
            reason: "Retire the exact captured work identity".into(),
        },
    )
    .await;
    assert!(validate_candidate(&auth.state, &captured).await.is_err());
    crate::tests::auth::write::<identities::OperatorSetBinding>(
        &auth.state.cells,
        identities::OperatorChange {
            actor: f.parent.account,
            connection_version: 1,
            account: f.parent.account,
            identity: f.binding.identity.clone(),
            expected_version: 2,
            active: true,
            reason: "Approve a new work identity incarnation".into(),
        },
    )
    .await;
    assert!(matches!(
        validate_candidate(&auth.state, &captured).await,
        Err(AuthError::AccountChanged)
    ));
    let new = f.candidate(&f.parent, f.binding.id).await;
    assert_eq!(new.binding.incarnation, captured.binding.incarnation + 1);
    f.base.close().await;
}

#[tokio::test]
async fn initial_and_late_checks_keep_exact_authority_and_public_admin_removal_stays_own_account() {
    let f = Fixture::new(0).await;
    let auth = &f.base.auth;
    let a = f.candidate(&f.parent, f.binding.id).await;
    f.issue(a).await;
    let admitted = current_authorization(auth, f.tenant, &f.parent)
        .await
        .unwrap()
        .unwrap()
        .authorization;
    assert!(
        check_authorization(auth, f.tenant, &f.parent, &admitted)
            .await
            .unwrap()
    );
    let b = f.candidate(&f.parent, f.binding.id).await;
    let current = f.issue(b).await;
    let selected = current_authorization(auth, f.tenant, &f.parent)
        .await
        .unwrap()
        .unwrap()
        .authorization;
    assert_eq!(selected.authorization, current.id);
    assert!(
        !check_authorization(auth, f.tenant, &f.parent, &admitted)
            .await
            .unwrap()
    );
    let bob = f.candidate(&f.bob_parent, f.bob_binding.id).await;
    let bob = f.issue(bob).await;
    assert!(matches!(
        revoke(
            auth,
            f.tenant,
            &f.parent,
            bob.request,
            bob.id,
            1,
            "An administrator cannot borrow public removal authority".into()
        )
        .await,
        Err(AuthError::Invalid)
    ));
    assert!(
        current_authorization(auth, f.tenant, &f.bob_parent)
            .await
            .unwrap()
            .is_some()
    );
    revoke(
        auth,
        f.tenant,
        &f.parent,
        current.request,
        current.id,
        current.revocation_revision,
        "Remove the current own session proof".into(),
    )
    .await
    .unwrap();
    assert!(
        current_authorization(auth, f.tenant, &f.parent)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        !check_authorization(auth, f.tenant, &f.parent, &selected)
            .await
            .unwrap()
    );
    // Warm the normal session cache, then remove the actual durable parent.
    // Core admission must use the fresh parent verifier rather than that cache.
    auth.load_session(f.bob_parent.key).await.unwrap().unwrap();
    auth.state
        .store
        .delete(&auth.state.path("connection-sessions", &f.bob_parent.key))
        .await
        .unwrap();
    assert!(
        current_authorization(auth, f.tenant, &f.bob_parent)
            .await
            .is_err()
    );
    f.base.close().await;
}

#[tokio::test]
async fn filtered_choice_pages_keep_the_native_cursor_and_reach_later_own_tenant_bindings() {
    let f = Fixture::new(51).await;
    let first = choices(&f.base.auth, f.tenant, &f.parent, None)
        .await
        .unwrap();
    assert!(first.items.is_empty());
    let next = first
        .next
        .expect("Scanned Platform bindings must retain the next cursor");
    let second = choices(&f.base.auth, f.tenant, &f.parent, Some(next))
        .await
        .unwrap();
    assert_eq!(second.items.len(), 1);
    assert_eq!(second.items[0].id, f.binding.id);
    assert_eq!(second.items[0].connection, f.connection);
    assert_eq!(second.items[0].protocol, AuthProvider::Oidc);
    assert!(
        !second
            .items
            .iter()
            .any(|choice| choice.id == f.bob_binding.id)
    );
    f.base.close().await;
}

#[tokio::test]
async fn approval_rejects_stale_operator_pins_and_nonadmins_before_provider_io() {
    let f = Fixture::new(0).await;
    let auth = &f.base.auth;
    let lifecycle = auth
        .state
        .cells
        .query::<runtime::GetConnectionLifecycle>(
            Address::Tenant(f.tenant),
            None,
            DraftKey {
                actor: f.parent.account,
                connection: f.connection,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let mut input = runtime::ApproveInput {
        actor: f.parent.account,
        connection: f.connection,
        expected_version: lifecycle.version,
        expected_draft_version: 1,
        expected_operator_version: 2,
        expected_operator_incarnation: 1,
        test: f.test,
        reason: "Old administration cannot trigger registration IO".into(),
    };
    assert!(matches!(
        auth.approve_tenant_sso_connection(f.tenant, input.clone())
            .await,
        Err(AuthError::Forbidden)
    ));
    input.actor = f.bob_parent.account;
    input.expected_operator_version = 1;
    assert!(matches!(
        auth.approve_tenant_sso_connection(f.tenant, input).await,
        Err(AuthError::NativeAuthority(
            crate::cells::Error::AccessDenied
        ))
    ));
    assert_eq!(
        auth.state
            .cells
            .query::<runtime::GetConnectionLifecycle>(
                Address::Tenant(f.tenant),
                None,
                DraftKey {
                    actor: f.parent.account,
                    connection: f.connection
                }
            )
            .await
            .unwrap()
            .output
            .unwrap(),
        lifecycle
    );
    f.base.close().await;
}
