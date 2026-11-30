use super::*;
use crate::auth::now_epoch;
use std::sync::atomic::{AtomicBool, Ordering};

fn member_repository(access: RepositoryAccess) -> RepositoryConfig {
    RepositoryConfig {
        groups: Vec::new(),
        owner: "team".into(),
        name: "private".into(),
        bucket: "bucket".into(),
        prefix: "private".into(),
        default_branch: "main".into(),
        description: String::new(),
        members: vec![crate::RepositoryMember {
            account: Uuid::from_u128(1),
            name: "Alice".into(),
            access,
        }],
        protected_branches: vec![],
    }
}

fn active_session() -> Arc<Session> {
    // Pure grant composition uses explicit source evidence. Persistence and
    // transport tests obtain it through the real native authentication fixture.
    let connection = Uuid::from_u128(12);
    let context = crate::auth::SessionContext {
        identity: crate::auth::IdentityContext {
            connection: crate::auth::ConnectionContext {
                connection,
                owner: crate::cells::directory::connections::Owner::Platform,
                generation: 1,
                draft_version: 1,
                provider: crate::AuthProvider::Oidc,
                callback: format!("https://git.example/auth/connections/{connection}/callback"),
                snapshot_digest: [3; 32],
            },
            source: crate::auth::IdentitySource::PreparedOriginal {
                connection,
                preparation_digest: [4; 32],
            },
            binding: crate::auth::BindingContext {
                id: Uuid::from_u128(13),
                version: 1,
                incarnation: 1,
            },
        },
        authentication: crate::auth::AuthenticationEvidence {
            verified_at: now_epoch().unwrap(),
            auth_time: None,
            acr: None,
            amr: Vec::new(),
        },
    };
    Arc::new(Session {
        context,
        account: uuid::Uuid::from_u128(1),
        groups: Vec::new(),
        identity: Identity {
            issuer: "https://identity.example".into(),
            subject: "alice".into(),
            name: "Alice".into(),
        },
        csrf: "csrf".into(),
        expires_at: now_epoch().unwrap() + 60,
        session_key: [0; 32],
        revoked: AtomicBool::new(false),
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn current_account_resolution_uses_the_credential_uuid_and_requires_directory_existence() {
    use crate::cells::{
        Address,
        directory::{IdentityKey, RegisterAccounts},
        organization::{Bootstrap, BootstrapInput},
    };
    let server = crate::tests::server::fixture().await;
    let cells = server.cells().unwrap();
    cells.initialize(Address::Directory).await.unwrap();
    let accounts = cells
        .command::<RegisterAccounts>(
            Address::Directory,
            crate::app::mutation_identity().unwrap(),
            vec![
                IdentityKey {
                    issuer: "https://identity.example".into(),
                    subject: "alice".into(),
                },
                IdentityKey {
                    issuer: "https://identity.example".into(),
                    subject: "bob".into(),
                },
            ],
        )
        .await
        .unwrap()
        .output;
    let account = accounts[0];
    let organization = Uuid::now_v7();
    cells
        .initialize(Address::Organization(organization))
        .await
        .unwrap();
    cells
        .command::<Bootstrap>(
            Address::Organization(organization),
            crate::app::mutation_identity().unwrap(),
            BootstrapInput {
                actor: account,
                handle: "team".into(),
                name: "Team".into(),
                description: String::new(),
                website: String::new(),
                email: String::new(),
                location: String::new(),
                avatar: None,
            },
        )
        .await
        .unwrap();
    let mut linked = active_session();
    let session = Arc::get_mut(&mut linked).unwrap();
    session.account = account;
    session.identity.subject = "another-provider-identity".into();
    let linked = Principal::user(linked);
    assert_eq!(
        crate::repository::access::credential_account(&server, &linked)
            .await
            .unwrap(),
        Some(account)
    );
    let granted = crate::repository::access::organization_grants(
        &server,
        &linked,
        [(organization, false)].into(),
    )
    .await
    .unwrap();
    assert!(granted[&organization].owner);
    let mut other = active_session();
    Arc::get_mut(&mut other).unwrap().account = accounts[1];
    let denied = crate::repository::access::organization_grants(
        &server,
        &Principal::user(other),
        [(organization, false)].into(),
    )
    .await
    .unwrap();
    assert!(!denied[&organization].member);
    let mut absent = active_session();
    Arc::get_mut(&mut absent).unwrap().account = Uuid::now_v7();
    assert_eq!(
        crate::repository::access::credential_account(&server, &Principal::user(absent))
            .await
            .unwrap(),
        None
    );
    crate::tests::server::close(&server).await;
}

#[test]
fn human_worker_account_does_not_grant_interactive_account_authority() {
    let session = active_session();
    let principal = Principal::auto_merge(
        Uuid::from_u128(10),
        session.account,
        session.identity.clone(),
    );
    assert_eq!(principal.account_id(), Some(session.account));
    assert!(!principal.has_browser_session());
    assert!(!principal.is_user());
    assert!(crate::app::account(&principal).is_err());
}

#[test]
fn oidc_groups_union_exact_current_grants_without_exceeding_the_token_scope() {
    let mut session = active_session();
    Arc::get_mut(&mut session).unwrap().groups = vec!["/Engineering".into()];
    let id = Uuid::from_u128(1);
    let mut config = member_repository(RepositoryAccess::Read);
    config.groups = vec![crate::RepositoryGroup {
        group: "/Engineering".into(),
        access: RepositoryAccess::Admin,
    }];
    let browser = Principal::user(session.clone());
    assert!(browser.with_membership(id, &config, None).can_admin(id));
    let git = Principal::git(Arc::new(GitToken {
        repository_id: id,
        session,
        owner: config.owner.clone(),
        repository: config.name.clone(),
        access: RepositoryAccess::Read,
        close_related_issues: false,
        revoked: AtomicBool::new(false),
    }));
    let scoped = git.with_membership(id, &config, None);
    assert!(scoped.can_read(id));
    assert!(!scoped.can_triage(id));
    config.groups[0].access = RepositoryAccess::Maintain;
    let maintainer = browser.with_membership(id, &config, None);
    assert!(maintainer.can_maintain(id));
    assert!(!maintainer.can_admin(id));
    config.groups[0].group = "/engineering".into();
    assert!(!browser.with_membership(id, &config, None).can_triage(id));
    let mut independent = active_session();
    let session = Arc::get_mut(&mut independent).unwrap();
    session.groups = vec!["engineering".into()];
    session.context.identity.source = crate::auth::IdentitySource::Independent {
        original_connection: Uuid::from_u128(99),
        preparation_digest: [4; 32],
    };
    config.groups[0].group = "engineering".into();
    let independent = Principal::user(independent).with_membership(id, &config, None);
    assert!(independent.can_read(id));
    assert!(!independent.can_triage(id));
}

#[test]
fn request_scope_cannot_widen_when_browser_or_local_grants_refresh() {
    let original = Uuid::from_u128(1);
    let replacement = Uuid::from_u128(2);
    let config = member_repository(RepositoryAccess::Admin);
    for principal in [Principal::local(), Principal::user(active_session())] {
        let admitted = principal
            .with_membership(original, &config, None)
            .scoped_to_repository(Some(original));
        assert!(admitted.can_admin(original));
        let rebound = admitted
            .with_membership(replacement, &config, None)
            .scoped_to_repository(Some(replacement));
        assert!(!rebound.can_read(replacement));
    }
}

#[test]
fn repository_administration_stays_out_of_write_scoped_git_tokens() {
    let repository = member_repository(RepositoryAccess::Admin);
    let session = active_session();
    let browser = Principal::user(Arc::clone(&session)).with_membership(
        Uuid::from_u128(1),
        &repository,
        None,
    );
    assert!(browser.can_read(Uuid::from_u128(1)));
    assert!(browser.can_write(Uuid::from_u128(1)));
    assert!(browser.can_admin(Uuid::from_u128(1)));

    let git = Principal::git(Arc::new(GitToken {
        repository_id: uuid::Uuid::from_u128(1),
        session,
        owner: repository.owner.clone(),
        repository: repository.name.clone(),
        access: RepositoryAccess::Write,
        close_related_issues: false,
        revoked: AtomicBool::new(false),
    }));
    let git = git.with_membership(Uuid::from_u128(1), &repository, None);
    assert!(git.can_write(Uuid::from_u128(1)));
    assert!(!git.can_maintain(Uuid::from_u128(1)));
    assert!(!git.can_admin(Uuid::from_u128(1)));
    assert!(
        !Principal::user(active_session())
            .with_membership(
                Uuid::from_u128(1),
                &member_repository(RepositoryAccess::Write),
                None
            )
            .can_admin(Uuid::from_u128(1))
    );
}

#[test]
fn triage_manages_collaboration_without_code_write_or_repository_administration() {
    let principal = Principal::user(active_session());
    for (access, triage, moderate, write, admin) in [
        (RepositoryAccess::Read, false, false, false, false),
        (RepositoryAccess::Triage, true, false, false, false),
        (RepositoryAccess::Moderate, true, true, false, false),
        (RepositoryAccess::Write, true, true, true, false),
        (RepositoryAccess::Maintain, true, true, true, false),
        (RepositoryAccess::Admin, true, true, true, true),
    ] {
        let repo = member_repository(access);
        let principal = principal.with_membership(Uuid::from_u128(1), &repo, None);
        assert_eq!(
            (
                principal.can_read(Uuid::from_u128(1)),
                principal.can_triage(Uuid::from_u128(1)),
                principal.can_moderate(Uuid::from_u128(1)),
                principal.can_write(Uuid::from_u128(1)),
                principal.can_admin(Uuid::from_u128(1))
            ),
            (true, triage, moderate, write, admin),
            "{access:?}"
        );
    }
    let token = Principal::git(Arc::new(GitToken {
        repository_id: uuid::Uuid::from_u128(1),
        session: active_session(),
        owner: "team".into(),
        repository: "private".into(),
        access: RepositoryAccess::Read,
        close_related_issues: false,
        revoked: AtomicBool::new(false),
    }));
    assert!(
        !token
            .with_membership(
                Uuid::from_u128(1),
                &member_repository(RepositoryAccess::Triage),
                None
            )
            .can_triage(Uuid::from_u128(1))
    );
}

#[test]
fn credentials_need_a_grant_and_grants_cannot_retarget_another_repository_uuid() {
    let principal = Principal::user(active_session());
    let id = Uuid::from_u128(1);
    assert!(!principal.can_read(id));
    let admitted = principal.with_membership(id, &member_repository(RepositoryAccess::Admin), None);
    assert_eq!(
        (admitted.can_read(id), admitted.can_read(Uuid::from_u128(2))),
        (true, false)
    );
}

#[test]
fn repository_grants_follow_account_uuid_without_borrowing_matching_provider_claims() {
    let id = Uuid::from_u128(10);
    let config = member_repository(RepositoryAccess::Admin);
    let mut same_account = active_session();
    let session = Arc::get_mut(&mut same_account).unwrap();
    session.identity.issuer = "https://another.example".into();
    session.identity.subject = "another-subject".into();
    assert!(
        Principal::user(same_account)
            .with_membership(id, &config, None)
            .can_admin(id)
    );
    let mut another_account = active_session();
    Arc::get_mut(&mut another_account).unwrap().account = Uuid::from_u128(2);
    assert!(
        !Principal::user(another_account)
            .with_membership(id, &config, None)
            .can_read(id)
    );
}

#[test]
fn a_write_token_cannot_raise_a_triage_member_to_code_write_access() {
    let principal = Principal::git(Arc::new(GitToken {
        repository_id: uuid::Uuid::from_u128(1),
        session: active_session(),
        owner: "team".into(),
        repository: "private".into(),
        access: RepositoryAccess::Write,
        close_related_issues: false,
        revoked: AtomicBool::new(false),
    }));
    let id = Uuid::from_u128(1);
    let admitted =
        principal.with_membership(id, &member_repository(RepositoryAccess::Triage), None);
    assert_eq!(
        (
            admitted.can_triage(id),
            admitted.can_write(id),
            admitted.can_admin(id)
        ),
        (true, false, false)
    );
}

#[test]
fn revoking_a_session_invalidates_its_already_admitted_grant() {
    let session = active_session();
    let principal = Principal::user(Arc::clone(&session));
    let id = Uuid::from_u128(1);
    let admitted = principal.with_membership(id, &member_repository(RepositoryAccess::Admin), None);
    assert!(admitted.can_read(id));
    session.revoked.store(true, Ordering::Release);
    assert!(!admitted.can_read(id));
}

#[test]
fn a_token_cannot_resolve_new_scope_for_a_repository_that_reuses_its_name() {
    let principal = Principal::git(Arc::new(GitToken {
        repository_id: Uuid::from_u128(1),
        session: active_session(),
        owner: "team".into(),
        repository: "private".into(),
        access: RepositoryAccess::Write,
        close_related_issues: false,
        revoked: AtomicBool::new(false),
    }));
    let replacement = Uuid::from_u128(2);
    let admitted = principal.with_membership(
        replacement,
        &member_repository(RepositoryAccess::Admin),
        None,
    );
    assert!(!admitted.can_read(replacement));
}

#[test]
fn public_projection_removes_identity_and_grants_without_widening_the_repository_scope() {
    let id = Uuid::from_u128(1);
    let other = Uuid::from_u128(2);
    let mut principal = Principal::user(active_session())
        .with_membership(id, &member_repository(RepositoryAccess::Admin), None)
        .scoped_to_repository(Some(id));
    principal.allow_public_reads();
    let public = principal.public_only().with_public_visibility(id, true);
    assert!(public.can_read(id));
    assert!(!public.can_write(id));
    assert!(public.identity().is_none());
    assert!(
        !principal
            .public_only()
            .with_public_visibility(other, true)
            .can_read(other)
    );
}

#[test]
fn a_public_projection_cannot_reenable_a_credential_without_public_read_authority() {
    let id = Uuid::from_u128(1);
    let token = Principal::git(Arc::new(GitToken {
        repository_id: id,
        session: active_session(),
        owner: "team".into(),
        repository: "private".into(),
        access: RepositoryAccess::Write,
        close_related_issues: false,
        revoked: AtomicBool::new(false),
    }));
    let mut denied = token.public_only();
    denied.allow_public_reads();
    assert!(!denied.with_public_visibility(id, true).can_read(id));
}
