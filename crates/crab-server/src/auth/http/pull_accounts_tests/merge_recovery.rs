use super::*;
use crate::{
    cells::repository::{
        GetPullMergeSubmission, MergeQualificationInput, MergeQualificationSnapshot,
        PullSubmissionKey, QualifyLegacyMergeReservation, ReadMergeQualification,
        legacy_merge_digest,
    },
    git::receive,
};
use std::sync::Arc;

const PULL: &str = "/api/repos/team/private/pulls/1";

async fn writable_fixture() -> Fixture {
    let mut f = Fixture::new().await;
    let repo =
        f.h.server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
    let mut members = repo.config.members.clone();
    for member in &mut members {
        member.access = RepositoryAccess::Admin;
    }
    f.h.server
        .catalog()
        .unwrap()
        .set_members("team", "private", members, true)
        .await
        .unwrap();
    // Merge admission checks the configured review and CI policy before it
    // reserves pending work. Satisfy it before testing publication throttling.
    write(
        &f.h,
        &f.other,
        Method::POST,
        &format!("{PULL}/reviews"),
        json!({"request_id":Uuid::now_v7(),"state":"approved",
            "body":"Approve the recovery fixture", "commit_oid":f.pull["head_oid"]}),
    )
    .await;
    for check in f.pull["merge_requirements"]["checks"].as_array().unwrap() {
        write(
            &f.h,
            &f.original,
            Method::POST,
            "/api/repos/team/private/check-runs",
            json!({"request_id":Uuid::now_v7(),"head_sha":f.pull["head_oid"],
                "name":check["context"],"status":"completed","conclusion":"success",
                "details_url":null,"output":{"title":"Passed",
                    "summary":"Recovery fixture CI passed","text":null}}),
        )
        .await;
    }
    // A decision advances the pull's version; reserve against the current CAS.
    f.pull = f.h.json(PULL, &f.original).await;
    assert_eq!(f.pull["can_merge"], true, "{}", f.pull);
    f
}

async fn pending(
    f: &Fixture,
) -> (
    Value,
    crate::cells::RepositoryCell,
    crate::cells::repository::PullMerge,
) {
    let repo =
        f.h.server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
    let cell = f.h.server.cells().unwrap().repository(repo.id).unwrap();
    let request = Uuid::now_v7();
    let input = json!({"request_id":request,"version":f.pull["version"],"method":"fast_forward", "base_oid":f.pull["base_oid"],"head_oid":f.pull["head_oid"]});
    let busy = Arc::clone(&f.h.server.transfer_admission.local)
        .acquire_many_owned(4)
        .await
        .unwrap();
    let result =
        f.h.write(
            Method::POST,
            &format!("{PULL}/merge"),
            &f.original,
            input.clone(),
        )
        .await;
    let status = result.status();
    let body: Value = result.json().await.unwrap();
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    drop(busy);
    let saved = cell
        .client
        .query::<GetPullMergeSubmission>(
            &cell.target,
            None,
            PullSubmissionKey {
                pull: Some(1),
                submission_id: *request.as_bytes(),
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(
        f.h.json(PULL, &f.original).await["merge_pending"]["request_id"],
        request.to_string()
    );
    assert_eq!(
        repo.ref_oid("refs/heads/main").await.unwrap().as_deref(),
        f.pull["base_oid"].as_str()
    );
    (input, cell, saved)
}

async fn snapshot(
    cell: &crate::cells::RepositoryCell,
    saved: &crate::cells::repository::PullMerge,
) -> MergeQualificationSnapshot {
    cell.client
        .query::<ReadMergeQualification>(
            &cell.target,
            None,
            PullSubmissionKey {
                pull: Some(1),
                submission_id: saved.request_id,
            },
        )
        .await
        .unwrap()
        .output
}

async fn retain_old_digest(
    cell: &crate::cells::RepositoryCell,
    saved: &crate::cells::repository::PullMerge,
) -> MergeQualificationSnapshot {
    let original = snapshot(cell, saved).await;
    let digest = legacy_merge_digest(1, saved).unwrap();
    assert_ne!(original.payload_digest, digest);
    let retained = cell
        .client
        .command::<QualifyLegacyMergeReservation>(
            &cell.target,
            crate::app::mutation_identity().unwrap(),
            MergeQualificationInput {
                pull: 1,
                request: saved.request_id,
                digest,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(retained.merge_record, original.merge_record);
    assert_eq!(retained.pending_merge, original.pending_merge);
    assert_eq!(retained.payload_digest, digest);
    retained
}

#[tokio::test(flavor = "multi_thread")]
async fn canonical_pending_merge_recovery_preserves_saved_author_for_aliases_and_other_current_writers()
 {
    for alias in [true, false] {
        let f = writable_fixture().await;
        let (input, cell, saved) = pending(&f).await;
        let original = snapshot(&cell, &saved).await;
        let recoverer = if alias { &f.alias } else { &f.other };
        let recovered = write(
            &f.h,
            recoverer,
            Method::POST,
            &format!("{PULL}/merge"),
            input,
        )
        .await;
        assert_eq!(recovered["state"], "merged");
        assert!(recovered["merge_pending"].is_null());
        assert_eq!(recovered["merge"]["author"], f.pull["author"]);
        let after = snapshot(&cell, &saved).await;
        assert_eq!(after.payload_digest, original.payload_digest);
        assert_eq!(after.merge_record, original.merge_record);
        assert!(after.pending_merge.is_none());
        let repo =
            f.h.server
                .repositories
                .get(&("team".into(), "private".into()))
                .unwrap();
        assert_eq!(
            repo.ref_oid("refs/heads/main").await.unwrap().as_deref(),
            f.pull["head_oid"].as_str()
        );
        f.h.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn unpublished_provider_digest_reservation_refuses_before_git_and_preserves_exact_source() {
    let f = writable_fixture().await;
    let (input, cell, saved) = pending(&f).await;
    let retained = retain_old_digest(&cell, &saved).await;
    for recoverer in [&f.alias, &f.other] {
        let response =
            f.h.write(
                Method::POST,
                &format!("{PULL}/merge"),
                recoverer,
                input.clone(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(snapshot(&cell, &saved).await, retained);
        let repo =
            f.h.server
                .repositories
                .get(&("team".into(), "private".into()))
                .unwrap();
        assert_eq!(
            repo.ref_oid("refs/heads/main").await.unwrap().as_deref(),
            f.pull["base_oid"].as_str()
        );
        assert!(matches!(
            repo.store
                .get_with_etag(
                    &repo
                        .layout
                        .capsule_plan_intent_path(saved.publication_plan.as_deref().unwrap())
                )
                .await,
            Err(crab_storage::StorageError::NotFound { .. })
        ));
        assert!(f.h.json(PULL, recoverer).await["merge"].is_null());
    }
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn historical_commit_receipt_can_finalize_metadata_without_requalifying_or_rewriting_old_digest()
 {
    let f = writable_fixture().await;
    let (input, cell, saved) = pending(&f).await;
    let repo =
        f.h.server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
    let auth = f.h.server.auth.as_ref().unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, f.original.parse().unwrap());
    let principal = auth.principal(&headers).await.unwrap();
    // Publish through the real receive path, deliberately leaving SQL completion
    // pending to model a lost completion reply after the Git marker committed.
    receive::fast_forward(
        Arc::clone(&f.h.server),
        principal,
        ("team".into(), "private".into()),
        "refs/heads/main".into(),
        gix_hash::ObjectId::from_hex(saved.base_oid.as_bytes()).unwrap(),
        gix_hash::ObjectId::from_hex(saved.head_oid.as_bytes()).unwrap(),
        receive::PullPublication {
            number: 1,
            head_ref: "refs/heads/feature".into(),
            head_repository: None,
            head_oid: gix_hash::ObjectId::from_hex(saved.head_oid.as_bytes()).unwrap(),
            plan_id: saved.publication_plan.clone(),
            cancel: f.h.server.cancellation.clone(),
            candidate: None,
            tested_candidate: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        repo.ref_oid("refs/heads/main").await.unwrap().as_deref(),
        f.pull["head_oid"].as_str()
    );
    let retained = retain_old_digest(&cell, &saved).await;
    let receipt = repo
        .store
        .get_with_etag(
            &repo
                .layout
                .capsule_plan_receipt_path(saved.publication_plan.as_deref().unwrap()),
        )
        .await
        .unwrap();
    let recovered = write(
        &f.h,
        &f.other,
        Method::POST,
        &format!("{PULL}/merge"),
        input,
    )
    .await;
    assert_eq!(recovered["state"], "merged");
    assert_eq!(recovered["merge"]["author"], f.pull["author"]);
    let after = snapshot(&cell, &saved).await;
    assert_eq!(after.payload_digest, retained.payload_digest);
    assert_eq!(after.merge_record, retained.merge_record);
    assert!(after.pending_merge.is_none());
    assert_eq!(
        repo.store
            .get_with_etag(
                &repo
                    .layout
                    .capsule_plan_receipt_path(saved.publication_plan.as_deref().unwrap())
            )
            .await
            .unwrap(),
        receipt
    );
    f.h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn archived_canonical_pending_merge_aborts_without_publishing_git() {
    let f = writable_fixture().await;
    let (input, cell, saved) = pending(&f).await;
    let original = snapshot(&cell, &saved).await;
    let lifecycle =
        f.h.json("/api/repos?owner=team&name=private", &f.original)
            .await;
    f.h.write(Method::PUT,"/api/repos/team/private/settings/archive",&f.original,
        json!({"expected_version":lifecycle["repositories"][0]["archive_version"],"archived":true,"repository":"team/private"}),
    ).await.error_for_status().unwrap();
    let response =
        f.h.write(Method::POST, &format!("{PULL}/merge"), &f.alias, input)
            .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let after = snapshot(&cell, &saved).await;
    assert_eq!(after.payload_digest, original.payload_digest);
    assert_eq!(after.merge_record, original.merge_record);
    assert!(after.pending_merge.is_none());
    let repo =
        f.h.server
            .repositories
            .get(&("team".into(), "private".into()))
            .unwrap();
    assert_eq!(
        repo.ref_oid("refs/heads/main").await.unwrap().as_deref(),
        f.pull["base_oid"].as_str()
    );
    f.h.close().await;
}
