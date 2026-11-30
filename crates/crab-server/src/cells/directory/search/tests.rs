use super::*;
use crate::{cells::Address, tests::server as fixtures};

#[tokio::test(flavor = "multi_thread")]
async fn indexed_handle_completion_and_private_resolution_follow_renames_without_name_matching() {
    let server = fixtures::fixture().await;
    let client = server.cells().unwrap();
    client.initialize(Address::Directory).await.unwrap();
    let mut accounts = Vec::new();
    for index in 0..24 {
        let account = client
            .command::<RegisterAccounts>(
                Address::Directory,
                crate::app::mutation_identity().unwrap(),
                vec![IdentityKey {
                    issuer: "https://one.test".into(),
                    subject: format!("subject-{index}"),
                }],
            )
            .await
            .unwrap()
            .output[0];
        accounts.push(account);
        client
            .command::<CreateProfile>(
                Address::Directory,
                crate::app::mutation_identity().unwrap(),
                CreateProfileInput {
                    submission_id: Uuid::now_v7(),
                    account,
                    handle: format!("alice-{index:02}"),
                    name: "Same public name".into(),
                },
            )
            .await
            .unwrap();
        if index == 19 {
            let exact_limit = client
                .query::<CompleteHandles>(Address::Directory, None, "alice".into())
                .await
                .unwrap()
                .output;
            assert_eq!(
                (exact_limit.items.len(), exact_limit.truncated),
                (20, false)
            );
        }
    }
    let first = client
        .query::<CompleteHandles>(Address::Directory, None, "alice".into())
        .await
        .unwrap();
    assert_eq!(first.output.items.len(), 20);
    assert!(first.output.truncated);
    let exact = client
        .query::<CompleteHandles>(Address::Directory, None, "alice-23".into())
        .await
        .unwrap();
    assert_eq!(exact.output.items.len(), 1);
    assert!(!exact.output.truncated);
    let resolved = client
        .query::<ResolveHandleAccounts>(
            Address::Directory,
            None,
            vec!["alice-23".into(), "unknown".into(), "alice-00".into()],
        )
        .await
        .unwrap();
    assert_eq!(resolved.output[0], Some(accounts[23]));
    assert!(resolved.output[1].is_none());
    assert_eq!(resolved.output[2], Some(accounts[0]));
    let account = exact.output.items[0].id;
    client
        .command::<EditProfile>(
            Address::Directory,
            crate::app::mutation_identity().unwrap(),
            EditProfileInput {
                account,
                version: 1,
                handle: "renamed".into(),
                name: "Same public name".into(),
            },
        )
        .await
        .unwrap();
    assert!(
        client
            .query::<CompleteHandles>(Address::Directory, None, "alice-23".into())
            .await
            .unwrap()
            .output
            .items
            .is_empty()
    );
    let renamed = client
        .query::<ResolveHandleAccounts>(
            Address::Directory,
            None,
            vec!["renamed".into(), "alice-23".into()],
        )
        .await
        .unwrap();
    assert_eq!(renamed.output[0], resolved.output[0]);
    assert!(renamed.output[1].is_none());
    assert!(
        client
            .query::<CompleteHandles>(Address::Directory, None, "same public".into())
            .await
            .is_err()
    );
    assert!(
        client
            .query::<ResolveHandleAccounts>(Address::Directory, None, vec!["alice-00".into(); 65])
            .await
            .is_err()
    );
    fixtures::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mention_candidates_rank_canonical_zero_origin_profiles_and_follow_profile_changes() {
    use crate::cells::directory::identities::{self, preparation};
    let fixture = crate::tests::auth::Fixture::new(crab_storage::Store::new(std::sync::Arc::new(
        object_store::memory::InMemory::new(),
    )))
    .await;
    let client = &fixture.runtime.client;
    let progress = client
        .query::<preparation::Status>(Address::Directory, None, ())
        .await
        .unwrap()
        .output
        .unwrap();
    let mut ids = Vec::new();
    for (handle, name) in [
        ("bobby", "Robert Other"),
        ("bob", "Robert Example"),
        ("robert", "Exact handle"),
    ] {
        let identity = identities::Identity {
            connection: fixture.snapshot.connection,
            identity: IdentityKey {
                issuer: fixture.snapshot.evidence.client.issuer().into(),
                subject: format!("fresh-{handle}"),
            },
        };
        let outcome = client
            .command::<identities::RegisterProvisioned>(
                Address::Directory,
                crate::app::mutation_identity().unwrap(),
                identities::ProvisioningInput {
                    identity: identity.clone(),
                    expected_preparation: progress.completed_digest().unwrap(),
                },
            )
            .await
            .unwrap()
            .output;
        let identities::ProvisioningOutcome::Applied(binding) = outcome else {
            panic!("fresh binding must apply");
        };
        assert_eq!(
            client
                .query::<LookupAccounts>(Address::Directory, None, vec![identity.identity])
                .await
                .unwrap()
                .output,
            vec![None]
        );
        ids.push(binding.account);
        client
            .command::<CreateProfile>(
                Address::Directory,
                crate::app::mutation_identity().unwrap(),
                CreateProfileInput {
                    submission_id: Uuid::now_v7(),
                    account: binding.account,
                    handle: handle.into(),
                    name: name.into(),
                },
            )
            .await
            .unwrap();
    }
    let matches = client
        .query::<MentionCandidates>(Address::Directory, None, "robert".into())
        .await
        .unwrap()
        .output;
    assert_eq!(
        matches.iter().map(|profile| profile.id).collect::<Vec<_>>(),
        vec![ids[2], ids[1], ids[0]]
    );
    let substring = client
        .query::<MentionCandidates>(Address::Directory, None, "xample".into())
        .await
        .unwrap()
        .output;
    assert_eq!(
        substring
            .iter()
            .map(|profile| profile.id)
            .collect::<Vec<_>>(),
        vec![ids[1]]
    );
    for index in 0..62 {
        let outcome = client
            .command::<identities::RegisterProvisioned>(
                Address::Directory,
                crate::app::mutation_identity().unwrap(),
                identities::ProvisioningInput {
                    identity: identities::Identity {
                        connection: fixture.snapshot.connection,
                        identity: IdentityKey {
                            issuer: fixture.snapshot.evidence.client.issuer().into(),
                            subject: format!("bounded-{index}"),
                        },
                    },
                    expected_preparation: progress.completed_digest().unwrap(),
                },
            )
            .await
            .unwrap()
            .output;
        let identities::ProvisioningOutcome::Applied(binding) = outcome else {
            panic!("bounded candidate must apply");
        };
        client
            .command::<CreateProfile>(
                Address::Directory,
                crate::app::mutation_identity().unwrap(),
                CreateProfileInput {
                    submission_id: Uuid::now_v7(),
                    account: binding.account,
                    handle: format!("z-candidate-{index:02}"),
                    name: "Robert Bulk".into(),
                },
            )
            .await
            .unwrap();
    }
    let bounded = client
        .query::<MentionCandidates>(Address::Directory, None, "robert".into())
        .await
        .unwrap()
        .output;
    assert_eq!(bounded.len(), 64);
    assert_eq!(bounded[0].id, ids[2]);
    client
        .command::<EditProfile>(
            Address::Directory,
            crate::app::mutation_identity().unwrap(),
            EditProfileInput {
                account: ids[1],
                version: 1,
                handle: "renamed".into(),
                name: "Changed profile".into(),
            },
        )
        .await
        .unwrap();
    assert!(
        client
            .query::<MentionCandidates>(Address::Directory, None, "xample".into())
            .await
            .unwrap()
            .output
            .is_empty()
    );
    assert_eq!(
        client
            .query::<MentionCandidates>(Address::Directory, None, "renamed".into())
            .await
            .unwrap()
            .output[0]
            .id,
        ids[1]
    );
    assert!(
        client
            .query::<MentionCandidates>(Address::Directory, None, "x".repeat(241))
            .await
            .is_err()
    );
    assert!(
        client
            .query::<MentionCandidates>(Address::Directory, None, "bad\nsearch".into())
            .await
            .is_err()
    );
    fixture.close().await;
}
