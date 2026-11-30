use super::*;

#[test]
fn maximum_release_fits_the_registered_output_bound() {
    let author = RepositoryActor {
        authority: crate::auth::ActorAuthority::Account {
            account: uuid::Uuid::from_u128(1),
        },
        attribution: RepositoryAuthor {
            issuer: "🦀".repeat(512),
            subject: "🦀".repeat(512),
            name: "🦀".repeat(160),
        },
    };
    let release = ReleaseRecord {
        number: 1,
        create_submission_id: [9; 16],
        author: author.clone(),
        tag_name: "v1.0.0".into(),
        tag_oid: Some("0123456789abcdef0123456789abcdef01234567".into()),
        target_oid: "0123456789abcdef0123456789abcdef01234567".into(),
        title: "🦀".repeat(256),
        body: "\u{1}".repeat(64 * 1024),
        prerelease: false,
        draft: false,
        publication_pending: None,
        version: 97,
        created_at_ms: 1,
        published_at_ms: Some(1),
        updated_at_ms: 97,
        deleted: false,
        assets: (0..96)
            .map(|index| ReleaseAssetRecord {
                request_id: [index; 16],
                name: format!("asset-{index:03}"),
                content_type: "application/octet-stream".into(),
                size: 512 * 1024 * 1024,
                digest: "a".repeat(64),
                uploader: author.clone(),
                created_at_ms: 1,
            })
            .collect(),
    };
    assert!(serde_json::to_vec(&release).unwrap().len() <= 1024 * 1024);
}

#[tokio::test(flavor = "multi_thread")]
async fn deleted_asset_uuid_stays_reserved_and_a_fresh_uuid_can_reuse_the_filename() {
    use crate::cells::{Address, runtime};
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let target = Address::Repository(uuid::Uuid::now_v7());
    runtime.client.initialize(target).await.unwrap();
    let author = RepositoryActor {
        authority: crate::auth::ActorAuthority::Account {
            account: uuid::Uuid::now_v7(),
        },
        attribution: RepositoryAuthor {
            issuer: "https://identity.test".into(),
            subject: "original".into(),
            name: "Asset uploader".into(),
        },
    };
    let create = CreateReleaseInput {
        submission_id: *uuid::Uuid::now_v7().as_bytes(),
        author: author.clone(),
        tag_name: "v1".into(),
        target_oid: "0123456789abcdef0123456789abcdef01234567".into(),
        title: "Release".into(),
        body: "Release body".into(),
        prerelease: false,
        draft: true,
    };
    let created = runtime
        .client
        .command::<CreateRelease>(
            target,
            crate::app::mutation_identity().unwrap(),
            create.clone(),
        )
        .await
        .unwrap()
        .output;
    let CreateReleaseOutcome::Created(release) = created else {
        panic!("draft release should be created")
    };
    let mut alias = create;
    alias.author.attribution.issuer = "https://other-connection.test".into();
    alias.author.attribution.subject = "other-login".into();
    let replay = runtime
        .client
        .command::<CreateRelease>(
            target,
            crate::app::mutation_identity().unwrap(),
            alias.clone(),
        )
        .await
        .unwrap()
        .output;
    let CreateReleaseOutcome::Created(replay) = replay else {
        panic!("same account should replay its release")
    };
    assert_eq!(replay.author, author);
    let reservation = ReleaseAssetReservation {
        release: release.number,
        request_id: *uuid::Uuid::now_v7().as_bytes(),
        expected_version: release.version,
        name: "bundle.txt".into(),
        content_type: "text/plain".into(),
        uploader: author.clone(),
    };
    let reserved = runtime
        .client
        .command::<ReserveReleaseAsset>(
            target,
            crate::app::mutation_identity().unwrap(),
            ReserveReleaseAssetInput {
                reservation: reservation.clone(),
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(reserved, ReserveReleaseAssetOutcome::Reserved(_)));
    let attached = runtime
        .client
        .command::<AttachReleaseAsset>(
            target,
            crate::app::mutation_identity().unwrap(),
            AttachReleaseAssetInput {
                reservation: reservation.clone(),
                size: 4,
                digest: "a".repeat(64),
            },
        )
        .await
        .unwrap()
        .output;
    let AttachReleaseAssetOutcome::Attached(attached) = attached else {
        panic!("reserved asset should attach")
    };
    let deleted = runtime
        .client
        .command::<DeleteReleaseAsset>(
            target,
            crate::app::mutation_identity().unwrap(),
            DeleteReleaseAssetInput {
                release: release.number,
                request_id: reservation.request_id,
                version: attached.version,
            },
        )
        .await
        .unwrap()
        .output;
    let DeleteReleaseAssetOutcome::Deleted(deleted) = deleted else {
        panic!("attached asset should delete")
    };
    for uploader in [
        alias.author,
        RepositoryActor {
            authority: crate::auth::ActorAuthority::Account {
                account: uuid::Uuid::now_v7(),
            },
            attribution: author.attribution.clone(),
        },
    ] {
        let mut old = reservation.clone();
        old.expected_version = deleted.version;
        old.uploader = uploader;
        let result = runtime
            .client
            .command::<ReserveReleaseAsset>(
                target,
                crate::app::mutation_identity().unwrap(),
                ReserveReleaseAssetInput { reservation: old },
            )
            .await
            .unwrap()
            .output;
        assert!(matches!(
            result,
            ReserveReleaseAssetOutcome::RequestConflict
        ));
    }
    let mut fresh = reservation;
    fresh.request_id = *uuid::Uuid::now_v7().as_bytes();
    fresh.expected_version = deleted.version;
    let result = runtime
        .client
        .command::<ReserveReleaseAsset>(
            target,
            crate::app::mutation_identity().unwrap(),
            ReserveReleaseAssetInput {
                reservation: fresh.clone(),
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(result, ReserveReleaseAssetOutcome::Reserved(_)));
    let result = runtime
        .client
        .command::<AttachReleaseAsset>(
            target,
            crate::app::mutation_identity().unwrap(),
            AttachReleaseAssetInput {
                reservation: fresh,
                size: 5,
                digest: "b".repeat(64),
            },
        )
        .await
        .unwrap()
        .output;
    let AttachReleaseAssetOutcome::Attached(visible) = result else {
        panic!("fresh UUID should attach under the same filename")
    };
    assert_eq!(visible.assets.len(), 1);
    assert_eq!(visible.assets[0].name, "bundle.txt");
    runtime.shutdown().await.unwrap();
}
