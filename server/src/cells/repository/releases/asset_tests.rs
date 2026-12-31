use super::*;
use crate::cells::{
    RepositoryCell,
    application::{Mutation, Read},
};
use crate::tests::server as fixtures;
use uuid::Uuid;

async fn write<M: Mutation>(cell: &RepositoryCell, input: M::Input) -> M::Output {
    cell.client
        .command::<M>(
            &cell.target,
            crate::app::mutation_identity().unwrap(),
            input,
        )
        .await
        .unwrap()
        .output
}

async fn read<R: Read>(cell: &RepositoryCell, input: R::Input) -> R::Output {
    cell.client
        .query::<R>(&cell.target, None, input)
        .await
        .unwrap()
        .output
}

fn author() -> RepositoryAuthor {
    RepositoryAuthor {
        issuer: "https://identity.test".into(),
        subject: "alice".into(),
        name: "Alice".into(),
    }
}

async fn create(cell: &RepositoryCell, draft: bool) -> ReleaseRecord {
    match write::<CreateRelease>(
        cell,
        CreateReleaseInput {
            policy_version: None,
            submission_id: *Uuid::now_v7().as_bytes(),
            author: author(),
            tag_name: "v1.0.0".into(),
            target_oid: "0123456789abcdef0123456789abcdef01234567".into(),
            title: "Release".into(),
            body: String::new(),
            prerelease: false,
            draft,
        },
    )
    .await
    {
        CreateReleaseOutcome::Created(release)
        | CreateReleaseOutcome::PublicationPending(release) => *release,
        other => panic!("{other:?}"),
    }
}

fn reservation(version: u64, name: &str) -> ReleaseAssetReservation {
    ReleaseAssetReservation {
        release: 1,
        request_id: *Uuid::now_v7().as_bytes(),
        expected_version: version,
        name: name.into(),
        content_type: "application/octet-stream".into(),
        uploader: author(),
        size: 10,
        sha256: [7; 32],
    }
}

async fn reserve(
    cell: &RepositoryCell,
    input: &ReleaseAssetReservation,
) -> ReserveReleaseAssetOutcome {
    write::<ReserveReleaseAsset>(
        cell,
        ReserveReleaseAssetInput {
            reservation: input.clone(),
        },
    )
    .await
}

async fn attach(
    cell: &RepositoryCell,
    input: &ReleaseAssetReservation,
) -> AttachReleaseAssetOutcome {
    write::<AttachReleaseAsset>(
        cell,
        AttachReleaseAssetInput {
            reservation: input.clone(),
            size: 10,
            digest: "07".repeat(32),
        },
    )
    .await
}

async fn cancel(
    cell: &RepositoryCell,
    input: &ReleaseAssetReservation,
    version: u64,
) -> ReleaseRecord {
    match write::<DeleteReleaseAsset>(
        cell,
        DeleteReleaseAssetInput {
            release: 1,
            request_id: input.request_id,
            version,
        },
    )
    .await
    {
        DeleteReleaseAssetOutcome::Deleted(release) => *release,
        other => panic!("{other:?}"),
    }
}

async fn workspace(cell: &RepositoryCell) -> asset_state::Workspace {
    read::<asset_state::GetWorkspace>(cell, asset_state::Selector::Number(1))
        .await
        .unwrap()
}

async fn edit(cell: &RepositoryCell, version: u64, draft: bool) -> UpdateReleaseOutcome {
    write::<UpdateRelease>(
        cell,
        UpdateReleaseInput {
            policy_version: None,
            number: 1,
            version,
            title: "Edited".into(),
            body: String::new(),
            prerelease: false,
            draft,
        },
    )
    .await
}

async fn complete(cell: &RepositoryCell, expected_version: u64) -> ReleaseRecord {
    match write::<CompleteReleasePublication>(
        cell,
        CompleteReleasePublicationInput {
            number: 1,
            expected_version,
            tag_oid: "0123456789abcdef0123456789abcdef01234567".into(),
            publisher: author(),
        },
    )
    .await
    {
        CompleteReleasePublicationOutcome::Completed(release) => *release,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn stale_pending_and_prearrival_cancellation_free_names_without_editing_release() {
    let server = fixtures::fixture().await;
    let repo = server.repositories.values()[0].clone();
    let cell = crate::app::repository_cell(&server, &repo).unwrap();
    create(&cell, true).await;
    let first = reservation(1, "artifact.bin");
    assert!(matches!(
        reserve(&cell, &first).await,
        ReserveReleaseAssetOutcome::Reserved(_)
    ));
    assert!(matches!(
        edit(&cell, 1, true).await,
        UpdateReleaseOutcome::Updated(_)
    ));
    assert!(matches!(
        reserve(&cell, &first).await,
        ReserveReleaseAssetOutcome::Conflict
    ));
    assert_eq!(
        workspace(&cell).await.pending.unwrap()[0].id,
        first.request_id
    );
    let before = read::<GetRelease>(&cell, 1).await.unwrap();
    assert_eq!(cancel(&cell, &first, 2).await, before);
    assert!(workspace(&cell).await.pending.unwrap().is_empty());
    assert!(matches!(
        reserve(&cell, &first).await,
        ReserveReleaseAssetOutcome::Retired
    ));
    let mut changed = first.clone();
    changed.sha256 = [8; 32];
    assert!(matches!(
        reserve(&cell, &changed).await,
        ReserveReleaseAssetOutcome::RequestConflict
    ));
    assert_eq!(cancel(&cell, &first, 1).await, before);
    let replacement = reservation(2, "artifact.bin");
    assert!(matches!(
        reserve(&cell, &replacement).await,
        ReserveReleaseAssetOutcome::Reserved(_)
    ));
    let delayed = reservation(2, "delayed.bin");
    assert_eq!(cancel(&cell, &delayed, 2).await, before);
    assert!(matches!(
        reserve(&cell, &delayed).await,
        ReserveReleaseAssetOutcome::Retired
    ));
    fixtures::close(&server).await;
}

#[tokio::test]
async fn complete_pending_inventory_bounds_capacity_and_removed_receipts_survive_reuse() {
    let server = fixtures::fixture().await;
    let repo = server.repositories.values()[0].clone();
    let cell = crate::app::repository_cell(&server, &repo).unwrap();
    create(&cell, true).await;
    let mut reservations = Vec::new();
    for index in 0..96 {
        let input = reservation(1, &format!("artifact-{index:03}.bin"));
        assert!(matches!(
            reserve(&cell, &input).await,
            ReserveReleaseAssetOutcome::Reserved(_)
        ));
        reservations.push(input);
    }
    assert_eq!(workspace(&cell).await.pending.unwrap().len(), 96);
    let extra = reservation(1, "extra.bin");
    assert!(matches!(
        reserve(&cell, &extra).await,
        ReserveReleaseAssetOutcome::AssetLimit
    ));
    cancel(&cell, &reservations[0], 1).await;
    assert!(matches!(
        reserve(&cell, &extra).await,
        ReserveReleaseAssetOutcome::Reserved(_)
    ));
    assert!(matches!(
        attach(&cell, &extra).await,
        AttachReleaseAssetOutcome::Attached(_)
    ));
    assert!(matches!(
        reserve(&cell, &extra).await,
        ReserveReleaseAssetOutcome::Attached(_)
    ));
    assert_eq!(cancel(&cell, &extra, 2).await.version, 3);
    assert!(matches!(
        reserve(&cell, &extra).await,
        ReserveReleaseAssetOutcome::Removed
    ));
    assert!(matches!(
        attach(&cell, &extra).await,
        AttachReleaseAssetOutcome::Removed
    ));
    assert!(matches!(
        reserve(&cell, &reservation(3, "extra.bin")).await,
        ReserveReleaseAssetOutcome::Reserved(_)
    ));
    fixtures::close(&server).await;
}

#[tokio::test]
async fn asset_work_cannot_consume_publication_version_but_negative_metadata_can_settle() {
    for initial_draft in [false, true] {
        let server = fixtures::fixture().await;
        let repo = server.repositories.values()[0].clone();
        let cell = crate::app::repository_cell(&server, &repo).unwrap();
        create(&cell, initial_draft).await;
        let input = reservation(1, "artifact.bin");
        if initial_draft {
            assert!(matches!(
                reserve(&cell, &input).await,
                ReserveReleaseAssetOutcome::Reserved(_)
            ));
            assert!(matches!(
                edit(&cell, 1, false).await,
                UpdateReleaseOutcome::PublicationPending(_)
            ));
            assert!(matches!(
                attach(&cell, &input).await,
                AttachReleaseAssetOutcome::PublicationPending
            ));
        }
        assert!(matches!(
            reserve(&cell, &input).await,
            ReserveReleaseAssetOutcome::PublicationPending
        ));
        let before = read::<GetRelease>(&cell, 1).await.unwrap();
        assert_eq!(cancel(&cell, &input, 1).await, before);
        let result = complete(&cell, u64::from(initial_draft)).await;
        assert_eq!(result.version, if initial_draft { 2 } else { 1 });
        assert!(matches!(
            reserve(&cell, &input).await,
            ReserveReleaseAssetOutcome::Retired
        ));
        fixtures::close(&server).await;
    }
}

#[tokio::test]
async fn attached_delete_refuses_pending_publication_and_exact_receipt_still_recovers() {
    let server = fixtures::fixture().await;
    let repo = server.repositories.values()[0].clone();
    let cell = crate::app::repository_cell(&server, &repo).unwrap();
    create(&cell, true).await;
    let input = reservation(1, "artifact.bin");
    reserve(&cell, &input).await;
    attach(&cell, &input).await;
    assert!(matches!(
        edit(&cell, 2, false).await,
        UpdateReleaseOutcome::PublicationPending(_)
    ));
    assert!(matches!(
        reserve(&cell, &input).await,
        ReserveReleaseAssetOutcome::Attached(_)
    ));
    assert!(matches!(
        write::<DeleteReleaseAsset>(
            &cell,
            DeleteReleaseAssetInput {
                release: 1,
                request_id: input.request_id,
                version: 2
            }
        )
        .await,
        DeleteReleaseAssetOutcome::PublicationPending
    ));
    assert_eq!(complete(&cell, 2).await.version, 3);
    assert_eq!(cancel(&cell, &input, 3).await.version, 4);
    fixtures::close(&server).await;
}

#[tokio::test]
async fn preparation_backfills_attached_identity_and_seals_unbound_pending_in_frames() {
    use crate::cells::repository::collaboration::lifecycle::{
        LifecycleStatus, PrepareLifecycleInput, PrepareLifecycleOutcome,
    };
    let server = fixtures::fixture().await;
    let repo = server.repositories.values()[0].clone();
    let cell = crate::app::repository_cell(&server, &repo).unwrap();
    create(&cell, true).await;
    let attached = reservation(1, "attached.bin");
    reserve(&cell, &attached).await;
    attach(&cell, &attached).await;
    let mut legacy = vec![attached.clone()];
    for index in 0..10 {
        let pending = reservation(2, &format!("pending-{index}.bin"));
        reserve(&cell, &pending).await;
        legacy.push(pending);
    }
    write::<asset_state::Historical>(&cell, (legacy.clone(), false)).await;
    assert!(workspace(&cell).await.pending.is_none());
    assert_eq!(
        read::<asset_state::GetState>(&cell, ()).await,
        LifecycleStatus::Outdated
    );
    let mut frames = 0;
    loop {
        let state = read::<asset_state::GetState>(&cell, ()).await;
        let version = match state {
            LifecycleStatus::Ready => break,
            LifecycleStatus::Outdated => 0,
            LifecycleStatus::Migrating { version, .. } => version,
        };
        assert!(matches!(
            write::<asset_state::Prepare>(&cell, PrepareLifecycleInput { version }).await,
            PrepareLifecycleOutcome::Applied(_)
        ));
        frames += 1;
        assert!(frames < 10);
    }
    assert!(frames >= 3);
    assert!(workspace(&cell).await.pending.unwrap().is_empty());
    assert!(matches!(
        reserve(&cell, &attached).await,
        ReserveReleaseAssetOutcome::Attached(_)
    ));
    for pending in &legacy[1..] {
        assert!(matches!(
            reserve(&cell, pending).await,
            ReserveReleaseAssetOutcome::Retired
        ));
    }
    assert!(matches!(
        reserve(&cell, &reservation(2, "pending-0.bin")).await,
        ReserveReleaseAssetOutcome::Reserved(_)
    ));
    fixtures::close(&server).await;
}

#[tokio::test]
async fn concurrent_exact_assets_attach_once_and_reject_changed_bytes() {
    let server = fixtures::fixture().await;
    let repo = server.repositories.values()[0].clone();
    let cell = crate::app::repository_cell(&server, &repo).unwrap();
    create(&cell, true).await;
    let input = reservation(1, "concurrent.bin");
    let (first, second) = tokio::join!(reserve(&cell, &input), reserve(&cell, &input));
    assert!(matches!(first, ReserveReleaseAssetOutcome::Reserved(_)));
    assert!(matches!(second, ReserveReleaseAssetOutcome::Reserved(_)));
    let (first, second) = tokio::join!(attach(&cell, &input), attach(&cell, &input));
    assert!(matches!(first, AttachReleaseAssetOutcome::Attached(_)));
    assert!(matches!(second, AttachReleaseAssetOutcome::Attached(_)));
    let release = read::<GetRelease>(&cell, 1).await.unwrap();
    assert_eq!(release.version, 2);
    assert_eq!(release.assets.len(), 1);
    let mut changed = input.clone();
    changed.sha256 = [8; 32];
    assert!(matches!(
        reserve(&cell, &changed).await,
        ReserveReleaseAssetOutcome::RequestConflict
    ));
    fixtures::close(&server).await;
}

#[tokio::test]
async fn invalid_legacy_asset_join_cannot_mark_preparation_ready() {
    use crate::cells::repository::collaboration::lifecycle::{
        LifecycleStatus, PrepareLifecycleInput,
    };
    let server = fixtures::fixture().await;
    let repo = server.repositories.values()[0].clone();
    let cell = crate::app::repository_cell(&server, &repo).unwrap();
    create(&cell, true).await;
    let input = reservation(1, "retained.bin");
    reserve(&cell, &input).await;
    attach(&cell, &input).await;
    let before = read::<GetRelease>(&cell, 1).await.unwrap();
    write::<asset_state::Historical>(&cell, (vec![input], true)).await;
    let result = cell
        .client
        .command::<asset_state::Prepare>(
            &cell.target,
            crate::app::mutation_identity().unwrap(),
            PrepareLifecycleInput { version: 0 },
        )
        .await;
    assert!(result.is_err());
    assert_eq!(
        read::<asset_state::GetState>(&cell, ()).await,
        LifecycleStatus::Outdated
    );
    assert_eq!(read::<GetRelease>(&cell, 1).await.unwrap(), before);
    fixtures::close(&server).await;
}

#[tokio::test]
async fn abort_invalidates_only_the_refused_publication_attempt() {
    use protection::{Abort, Change, CheckTags, SetPolicy, TagEdit};
    let server = fixtures::fixture().await;
    let repo = server.repositories.values()[0].clone();
    let cell = crate::app::repository_cell(&server, &repo).unwrap();
    write::<SetPolicy>(
        &cell,
        Change {
            request_id: *Uuid::now_v7().as_bytes(),
            expected_version: 0,
            lock_future_releases: true,
            actor: author(),
        },
    )
    .await
    .unwrap();
    let release = create(&cell, false).await;
    let attempt = |expected_version| protection::Attempt {
        number: 1,
        expected_version,
    };
    let edits = |version| {
        vec![TagEdit {
            tag: release.tag_name.clone(),
            publication: Some((attempt(version), release.target_oid.clone())),
        }]
    };
    assert!(read::<CheckTags>(&cell, edits(0)).await);
    write::<Abort>(&cell, attempt(0)).await;
    assert!(!read::<CheckTags>(&cell, edits(0)).await);
    let draft = read::<GetRelease>(&cell, 1).await.unwrap();
    assert!(draft.draft && draft.publication_pending.is_none());
    assert!(matches!(
        edit(&cell, draft.version, false).await,
        UpdateReleaseOutcome::PublicationPending(_)
    ));
    write::<Abort>(&cell, attempt(0)).await;
    assert!(!read::<CheckTags>(&cell, edits(0)).await);
    assert!(read::<CheckTags>(&cell, edits(draft.version)).await);
    let locked = complete(&cell, draft.version).await;
    assert!(locked.immutable);
    assert!(!read::<CheckTags>(&cell, edits(draft.version)).await);
    fixtures::close(&server).await;
}

#[tokio::test]
async fn locking_waits_for_uploads_and_survives_policy_changes() {
    use protection::{Change, Refusal, SetPolicy};
    let server = fixtures::fixture().await;
    let repo = server.repositories.values()[0].clone();
    let cell = crate::app::repository_cell(&server, &repo).unwrap();
    create(&cell, true).await;
    let enable = Change {
        request_id: *Uuid::now_v7().as_bytes(),
        expected_version: 0,
        lock_future_releases: true,
        actor: author(),
    };
    let first = write::<SetPolicy>(&cell, enable.clone()).await.unwrap();
    let file = reservation(1, "artifact.bin");
    assert!(matches!(
        reserve(&cell, &file).await,
        ReserveReleaseAssetOutcome::Reserved(_)
    ));
    assert_eq!(
        edit(&cell, 1, false).await,
        UpdateReleaseOutcome::Refused(Refusal::AssetsPending)
    );
    assert!(matches!(
        attach(&cell, &file).await,
        AttachReleaseAssetOutcome::Attached(_)
    ));
    assert!(matches!(
        edit(&cell, 2, false).await,
        UpdateReleaseOutcome::PublicationPending(_)
    ));
    let disable = Change {
        request_id: *Uuid::now_v7().as_bytes(),
        expected_version: first.version,
        lock_future_releases: false,
        actor: author(),
    };
    let second = write::<SetPolicy>(&cell, disable).await.unwrap();
    assert_eq!(write::<SetPolicy>(&cell, enable).await, Some(first));
    assert_eq!(read::<protection::GetPolicy>(&cell, ()).await, second);
    let locked = complete(&cell, 2).await;
    assert!(locked.immutable);
    assert_eq!(complete(&cell, 2).await, locked);
    assert_eq!(
        edit(&cell, locked.version, true).await,
        UpdateReleaseOutcome::Locked
    );
    assert_eq!(
        reserve(&cell, &reservation(locked.version, "new")).await,
        ReserveReleaseAssetOutcome::Locked
    );
    assert_eq!(
        attach(&cell, &file).await,
        AttachReleaseAssetOutcome::Attached(Box::new(locked.clone()))
    );
    assert_eq!(
        write::<DeleteReleaseAsset>(
            &cell,
            DeleteReleaseAssetInput {
                release: 1,
                request_id: file.request_id,
                version: locked.version
            }
        )
        .await,
        DeleteReleaseAssetOutcome::Locked
    );
    assert_eq!(workspace(&cell).await.release, locked);
    fixtures::close(&server).await;
}
