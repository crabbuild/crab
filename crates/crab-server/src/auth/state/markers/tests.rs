use super::*;
use crate::{
    auth::{GitToken, key},
    cells::directory::{
        IdentityKey, LookupIdentities,
        connections::platform::lifecycle,
        identities::{self, login},
    },
    tests::auth::{Fixture, session_for, write},
};
use crab_storage::Store;
use std::{sync::atomic::AtomicUsize, time::Duration};
use tokio::sync::Semaphore;

fn grants() -> [RepositoryGroup; 1] {
    [RepositoryGroup {
        group: "engineering".into(),
        access: crate::RepositoryAccess::Read,
    }]
}

#[tokio::test(flavor = "multi_thread")]
async fn an_original_connection_account_without_an_origin_can_earn_group_evidence() {
    let f = Fixture::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let login::Outcome::Applied(binding) = write::<login::RegisterVerified>(
        &f.runtime.client,
        login::Input {
            identity: QualifiedIdentity {
                connection: f.snapshot.connection,
                identity: IdentityKey {
                    issuer: f.snapshot.evidence.client.issuer().into(),
                    subject: "new-verified-person".into(),
                },
            },
            expected_connection: f.snapshot.digest().unwrap(),
        },
    )
    .await
    else {
        panic!("Verified account registration failed")
    };
    let origins = f
        .runtime
        .client
        .query::<LookupIdentities>(Address::Directory, None, vec![binding.account])
        .await
        .unwrap()
        .output;
    assert_eq!(origins, vec![None]);
    let mut session = session_for(
        &f.snapshot,
        f.source.clone(),
        &binding,
        key("originless-groups"),
    );
    Arc::get_mut(&mut session)
        .unwrap()
        .groups
        .push("engineering".into());
    f.auth.store_session(session.clone()).await.unwrap();
    let evidence = f
        .auth
        .mention_group(binding.account, &grants())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(evidence.account_id(), binding.account);
    assert!(evidence.can_read(&grants()));
    let path = f.auth.state.account_session_path(
        binding.account,
        f.snapshot.connection,
        &session.session_key,
    );
    let bytes = f
        .auth
        .state
        .store
        .get_with_etag_bounded(&path, MARKER_BYTES)
        .await
        .unwrap()
        .0;
    let marker: IdentitySessionMarker = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        (marker.account, marker.connection, marker.subject.as_str()),
        (
            binding.account,
            f.snapshot.connection,
            "new-verified-person"
        )
    );
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn qualified_logout_revokes_an_inactive_binding_without_touching_sibling_claims() {
    let f = Fixture::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let identities::Outcome::Applied(alias) = write::<identities::OperatorSetBinding>(
        &f.runtime.client,
        identities::OperatorChange {
            actor: f.alice.account,
            connection_version: f.snapshot.draft_version,
            account: f.alice.account,
            identity: QualifiedIdentity {
                connection: f.snapshot.connection,
                identity: IdentityKey {
                    issuer: f.snapshot.evidence.client.issuer().into(),
                    subject: "alice-alias".into(),
                },
            },
            expected_version: 0,
            active: true,
            reason: "Bind an explicit sibling identity to the same account".into(),
        },
    )
    .await
    else {
        panic!("Alias binding failed")
    };
    let first = f.session("alice", key("logout-primary"));
    let sibling = session_for(&f.snapshot, f.source.clone(), &alias, key("logout-sibling"));
    for session in [&first, &sibling] {
        f.auth.store_session(session.clone()).await.unwrap();
    }
    let token_key = key("logout-derived-git");
    f.auth
        .store_git_token(
            token_key,
            Arc::new(GitToken {
                repository_id: uuid::Uuid::now_v7(),
                session: first.clone(),
                owner: "team".into(),
                repository: "private".into(),
                access: crate::RepositoryAccess::Read,
                close_related_issues: false,
                revoked: AtomicBool::new(false),
            }),
        )
        .await
        .unwrap();
    let sibling_path = f.auth.state.account_session_path(
        sibling.account,
        f.snapshot.connection,
        &sibling.session_key,
    );
    let before = f
        .auth
        .state
        .store
        .get_with_etag_bounded(&sibling_path, MARKER_BYTES)
        .await
        .unwrap()
        .0;
    assert!(matches!(
        write::<identities::OperatorSetBinding>(
            &f.runtime.client,
            identities::OperatorChange {
                actor: f.alice.account,
                connection_version: f.snapshot.draft_version,
                account: f.alice.account,
                identity: f.alice.identity.clone(),
                expected_version: f.alice.version,
                active: false,
                reason: "Retire the original external identity".into()
            }
        )
        .await,
        identities::Outcome::Applied(_)
    ));
    assert_eq!(f.auth.revoke_identity(&f.alice.identity).await.unwrap(), 1);
    assert!(
        f.auth
            .load_session(first.session_key)
            .await
            .unwrap()
            .is_none()
    );
    assert!(f.auth.load_git_token(token_key).await.unwrap().is_none());
    assert!(
        f.auth
            .load_session(sibling.session_key)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        f.auth
            .state
            .store
            .get_with_etag_bounded(&sibling_path, MARKER_BYTES)
            .await
            .unwrap()
            .0,
        before
    );
    assert_eq!(f.auth.revoke_identity(&f.alice.identity).await.unwrap(), 0);
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn disabling_and_replacing_a_connection_never_reuses_its_old_group_session() {
    let f = Fixture::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let mut session = f.session("alice", key("old-group-session"));
    Arc::get_mut(&mut session)
        .unwrap()
        .groups
        .push("engineering".into());
    f.auth.store_session(session).await.unwrap();
    assert!(
        f.auth
            .mention_group(f.alice.account, &grants())
            .await
            .unwrap()
            .is_some()
    );
    let lifecycle::Outcome::Applied(disabled) = write::<lifecycle::Disable>(
        &f.runtime.client,
        lifecycle::DisableInput {
            actor: f.alice.account,
            connection: f.snapshot.connection,
            expected_version: 2,
            reason: "Fence group evidence before replacing the runtime".into(),
        },
    )
    .await
    else {
        panic!("Disable failed")
    };
    assert!(
        f.auth
            .mention_group(f.alice.account, &grants())
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        write::<lifecycle::Activate>(
            &f.runtime.client,
            lifecycle::ActivateInput {
                actor: f.alice.account,
                connection: f.snapshot.connection,
                expected_version: disabled.version,
                test: f.snapshot.test,
                reason: "Publish a new active generation".into()
            }
        )
        .await,
        lifecycle::Outcome::Applied(_)
    ));
    assert!(
        f.auth
            .mention_group(f.alice.account, &grants())
            .await
            .unwrap()
            .is_none()
    );
    let runtime = f
        .runtime
        .client
        .query::<lifecycle::GetRuntime>(Address::Directory, None, f.snapshot.connection)
        .await
        .unwrap()
        .output
        .unwrap();
    let mut fresh = session_for(
        &runtime,
        f.source.clone(),
        &f.alice,
        key("new-group-session"),
    );
    Arc::get_mut(&mut fresh)
        .unwrap()
        .groups
        .push("engineering".into());
    f.auth.store_session(fresh).await.unwrap();
    assert!(
        f.auth
            .mention_group(f.alice.account, &grants())
            .await
            .unwrap()
            .is_some()
    );
    f.close().await;
}

struct ListingGate {
    calls: AtomicUsize,
    pending: AtomicUsize,
    entered: Semaphore,
    cancellation: tokio_util::sync::CancellationToken,
}
struct Pending<'a>(&'a AtomicUsize);
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
#[async_trait::async_trait]
impl crab_storage::ReadAdmission for ListingGate {
    fn cancellation(&self) -> &tokio_util::sync::CancellationToken {
        &self.cancellation
    }
    async fn request(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        // The qualified original-source receipt is the first read. Hold the
        // following lazy list request so cancellation occurs inside the scan.
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            return Ok(());
        }
        self.pending.fetch_add(1, Ordering::SeqCst);
        let _pending = Pending(&self.pending);
        self.entered.add_permits(1);
        std::future::pending().await
    }
    async fn bytes(&self, _: u64) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_an_account_group_scan_releases_its_inflight_storage_read() {
    let f = Fixture::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let mut session = f.session("alice", key("cancel-group-scan"));
    Arc::get_mut(&mut session)
        .unwrap()
        .groups
        .push("engineering".into());
    f.auth.store_session(session).await.unwrap();
    let mut auth = f.replica().await;
    let gate = Arc::new(ListingGate {
        calls: AtomicUsize::new(0),
        pending: AtomicUsize::new(0),
        entered: Semaphore::new(0),
        cancellation: tokio_util::sync::CancellationToken::new(),
    });
    auth.state.store = auth.state.store.clone().with_read_admission(gate.clone());
    let account = f.alice.account;
    let task = tokio::spawn(async move { auth.mention_group(account, &grants()).await });
    tokio::time::timeout(Duration::from_secs(5), gate.entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    task.abort();
    match task.await {
        Err(error) => assert!(error.is_cancelled()),
        Ok(_) => panic!("Cancelled group scan completed instead"),
    }
    assert_eq!(gate.pending.load(Ordering::SeqCst), 0);
    assert!(
        f.auth
            .mention_group(account, &grants())
            .await
            .unwrap()
            .is_some()
    );
    f.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn native_group_authority_outage_is_an_error_instead_of_no_matching_group() {
    let f = Fixture::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    f.close().await;
    assert!(matches!(
        f.auth.mention_group(f.alice.account, &grants()).await,
        Err(AuthError::NativeAuthority(_))
    ));
    assert!(matches!(
        f.auth.revoke_identity(&f.alice.identity).await,
        Err(AuthError::NativeAuthority(_))
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retained_claim_hashed_marker_is_inert_and_is_not_adopted_or_deleted() {
    let f = Fixture::new(Store::new(Arc::new(object_store::memory::InMemory::new()))).await;
    let mut session = f.session("alice", key("claim-hashed-marker"));
    Arc::get_mut(&mut session)
        .unwrap()
        .groups
        .push("engineering".into());
    f.auth.store_session(session.clone()).await.unwrap();
    let current = f.auth.state.account_session_path(
        session.account,
        f.snapshot.connection,
        &session.session_key,
    );
    let bytes = f
        .auth
        .state
        .store
        .get_with_etag_bounded(&current, MARKER_BYTES)
        .await
        .unwrap()
        .0;
    let mut hash = blake3::Hasher::new_derive_key("crab connection identity session index v1");
    hash.update(f.snapshot.connection.as_bytes());
    for value in [&session.identity.issuer, &session.identity.subject] {
        hash.update(&(value.len() as u64).to_be_bytes());
        hash.update(value.as_bytes());
    }
    let old = ObjectPath::from(format!(
        "{}/connection-session-markers/{}/{}/{}.json",
        f.auth.state.prefix,
        f.snapshot.connection,
        hash.finalize().to_hex(),
        hex_key(&session.session_key)
    ));
    f.auth
        .state
        .store
        .create_strict(&old, bytes.clone())
        .await
        .unwrap();
    f.auth.state.store.delete(&current).await.unwrap();
    assert!(
        f.auth
            .load_session(session.session_key)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        f.auth
            .mention_group(session.account, &grants())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(f.auth.revoke_identity(&f.alice.identity).await.unwrap(), 0);
    assert_eq!(
        f.auth
            .state
            .store
            .get_with_etag_bounded(&old, MARKER_BYTES)
            .await
            .unwrap()
            .0,
        bytes
    );
    f.close().await;
}
