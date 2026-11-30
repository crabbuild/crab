use super::*;
use crate::{cells::Address, tests::server as fixtures};

#[tokio::test(flavor = "multi_thread")]
async fn preferences_refuse_unregistered_account_ids_without_allocating_an_account() {
    use super::super::{avatar, notifications::filters, review_availability, saved_replies};

    let server = fixtures::fixture().await;
    let client = server.cells().unwrap();
    client.initialize(Address::Directory).await.unwrap();
    for account in [Uuid::nil(), Uuid::now_v7()] {
        assert!(matches!(
            client
                .query::<filters::ListFilters>(Address::Directory, None, account)
                .await,
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            client
                .command::<filters::UpdateFilters>(
                    Address::Directory,
                    crate::app::mutation_identity().unwrap(),
                    filters::Input {
                        account,
                        update: filters::Update {
                            revision: 0,
                            change: filters::Change::Delete { id: Uuid::now_v7() },
                        },
                    },
                )
                .await,
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            client
                .command::<avatar::SetOwnAvatar>(
                    Address::Directory,
                    crate::app::mutation_identity().unwrap(),
                    avatar::SetAvatarInput {
                        account,
                        avatar: None
                    },
                )
                .await,
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            client
                .command::<review_availability::SetAvailability>(
                    Address::Directory,
                    crate::app::mutation_identity().unwrap(),
                    review_availability::Input {
                        account,
                        change: review_availability::Change {
                            version: 0,
                            choice: review_availability::ReviewAvailabilityChoice::UntilCleared,
                        },
                    },
                )
                .await,
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            client
                .command::<saved_replies::PutSavedReply>(
                    Address::Directory,
                    crate::app::mutation_identity().unwrap(),
                    saved_replies::PutInput {
                        account,
                        id: Uuid::now_v7(),
                        edit: saved_replies::ReplyEdit {
                            version: 0,
                            title: "Reply".into(),
                            body: "Hello".into(),
                        },
                    },
                )
                .await,
            Err(Error::Invalid(_))
        ));
    }
    assert_eq!(
        client
            .query::<GetDirectoryRevision>(Address::Directory, None, ())
            .await
            .unwrap()
            .output,
        0
    );
    fixtures::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn private_account_registration_is_qualified_idempotent_and_keeps_profile_identity() {
    let server = fixtures::fixture().await;
    let client = server.cells().unwrap();
    client.initialize(Address::Directory).await.unwrap();
    let first = IdentityKey {
        issuer: "https://one.test".into(),
        subject: "same-subject".into(),
    };
    let second = IdentityKey {
        issuer: "https://two.test".into(),
        subject: first.subject.clone(),
    };
    let input = vec![first.clone(), second, first.clone()];
    let registered = client
        .command::<RegisterAccounts>(
            Address::Directory,
            crate::app::mutation_identity().unwrap(),
            input.clone(),
        )
        .await
        .unwrap();
    assert_eq!(registered.output[0], registered.output[2]);
    assert_ne!(registered.output[0], registered.output[1]);
    assert!(
        client
            .query::<GetOwnProfile>(Address::Directory, None, first.clone())
            .await
            .unwrap()
            .output
            .is_none()
    );
    let repeated = client
        .command::<RegisterAccounts>(
            Address::Directory,
            crate::app::mutation_identity().unwrap(),
            input,
        )
        .await
        .unwrap();
    assert_eq!(repeated.output, registered.output);
    assert_eq!(repeated.receipt.revision, registered.receipt.revision);
    let created = client
        .command::<CreateProfile>(
            Address::Directory,
            crate::app::mutation_identity().unwrap(),
            CreateProfileInput {
                submission_id: Uuid::now_v7(),
                account: registered.output[0],
                handle: "registered".into(),
                name: "Registered account".into(),
            },
        )
        .await
        .unwrap();
    let ProfileOutcome::Saved(profile) = created.output else {
        panic!("profile not saved")
    };
    assert_eq!(profile.id, registered.output[0]);
    fixtures::close(&server).await;
}
