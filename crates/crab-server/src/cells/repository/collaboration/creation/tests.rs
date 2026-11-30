use super::*;
use crate::cells::repository::RepositoryActor;
use crate::{
    cells::{MutationIdentity, RepositoryCell, repository::*},
    server::Server,
    tests::server as fixtures,
};
use serde_json::{Value, json};

fn actor() -> RepositoryActor {
    RepositoryActor {
        authority: crate::auth::ActorAuthority::Account {
            account: uuid::Uuid::from_u128(1),
        },
        attribution: RepositoryAuthor {
            issuer: "https://identity.test".into(),
            subject: "alice".into(),
            name: "Alice".into(),
        },
    }
}
fn identity() -> MutationIdentity {
    let now = crate::cells::unix_now_ms().unwrap();
    MutationIdentity {
        request_id: Uuid::now_v7(),
        issued_at_ms: now,
        expires_at_ms: now + 60_000,
    }
}
fn cell(server: &Server) -> RepositoryCell {
    server
        .cells()
        .unwrap()
        .repository(server.repositories.values()[0].id)
        .unwrap()
}
async fn create(
    cell: &RepositoryCell,
    kind: SubjectKind,
    id: [u8; 16],
    metadata: Input,
) -> Result<Value> {
    match kind {
        SubjectKind::Issue => serde_json::to_value(
            cell.client
                .command::<CreateIssue>(
                    &cell.target,
                    identity(),
                    CreateIssueInput {
                        metadata,
                        submission_id: id,
                        author: actor(),
                        title: "Initial selection".into(),
                        body: "Native creation".into(),
                    },
                )
                .await?
                .output,
        )
        .map_err(Error::sdk),
        SubjectKind::Pull => serde_json::to_value(
            cell.client
                .command::<CreatePull>(
                    &cell.target,
                    identity(),
                    CreatePullInput {
                        code_owner_requests: Default::default(),
                        metadata,
                        draft: false,
                        submission_id: id,
                        author: actor(),
                        title: "Initial selection".into(),
                        body: "Native creation".into(),
                        base_ref: "refs/heads/main".into(),
                        base_oid: "a".repeat(40),
                        head_ref: "refs/heads/feature".into(),
                        head_repository: None,
                        head_oid: "b".repeat(40),
                    },
                )
                .await?
                .output,
        )
        .map_err(Error::sdk),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn initial_selections_and_rejections_are_consistent_for_both_discussion_kinds() {
    let server = fixtures::fixture().await;
    let cell = cell(&server);
    let CreateLabelOutcome::Created(label) = cell
        .client
        .command::<CreateLabel>(
            &cell.target,
            identity(),
            CreateLabelInput {
                author: actor(),
                submission_id: *Uuid::now_v7().as_bytes(),
                name: "triage".into(),
                color: "1d76db".into(),
                description: None,
            },
        )
        .await
        .unwrap()
        .output
    else {
        panic!("label not created");
    };
    let label_id = label.number;
    cell.client
        .command::<milestones::CreateMilestone>(
            &cell.target,
            identity(),
            milestones::CreateMilestoneInput {
                submission_id: *Uuid::now_v7().as_bytes(),
                author: actor(),
                title: "Release".into(),
                description: String::new(),
                due_on: None,
            },
        )
        .await
        .unwrap();
    let person = Assignee {
        id: Uuid::now_v7(),
        name: "Bob".into(),
    };
    let metadata = Input {
        can_triage: true,
        selection: Selection {
            label_ids: vec![label_id],
            assignee_ids: vec![person.id],
            milestone: Some(1),
        },
        eligible: vec![person.clone()],
    };
    for kind in [SubjectKind::Issue, SubjectKind::Pull] {
        let request = *Uuid::now_v7().as_bytes();
        let mut denied = metadata.clone();
        denied.can_triage = false;
        let rejected = create(&cell, kind, request, denied).await.unwrap();
        assert_eq!(rejected, json!({"MetadataRejected":"forbidden"}));
        if kind == SubjectKind::Pull {
            let comparison = cell
                .client
                .query::<GetPullSubmission>(
                    &cell.target,
                    None,
                    PullSubmissionKey {
                        pull: None,
                        submission_id: request,
                    },
                )
                .await
                .unwrap()
                .output
                .unwrap();
            assert_eq!(comparison.base_oid, "a".repeat(40));
            assert_eq!(comparison.head_oid, "b".repeat(40));
        }
        assert_eq!(
            create(&cell, kind, request, metadata.clone())
                .await
                .unwrap(),
            rejected
        );
        let created = create(&cell, kind, *Uuid::now_v7().as_bytes(), metadata.clone())
            .await
            .unwrap();
        assert_eq!(created["Created"]["number"], 1);
        assert_eq!(created["Created"]["version"], 1);
        assert_eq!(created["Created"]["label_ids"], json!([label_id]));
        assert_eq!(created["Created"]["assignees"][0]["id"], json!(person.id));
    }
    let milestone = cell
        .client
        .query::<milestones::GetMilestone>(&cell.target, None, 1)
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(milestone.open_count, 2);
    fixtures::close(&server).await;
}

pub(in crate::cells::repository) struct ExhaustProgress;
impl Mutation for ExhaustProgress {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 65_513;
    type Input = u64;
    type Output = ();
    fn execute(context: &mut Transaction<'_>, count: u64) -> Result<MutationResult<()>> {
        let mut milestone = milestones::GetMilestone::execute(context, 1)?.unwrap();
        milestone.open_count = count;
        context.put_document("collaboration/v1/milestones/0000000000000001", &milestone)?;
        Ok(MutationResult::Success(()))
    }
}

fn legacy_issue_digest(input: &CreateIssueInput) -> blake3::Hash {
    let mut historical = blake3::Hasher::new();
    historical.update(b"crab.repository.issue-submission.v1\0");
    for value in [
        &input.author.attribution.issuer,
        &input.author.attribution.subject,
        &input.title,
        &input.body,
    ] {
        historical.update(&(value.len() as u64).to_be_bytes());
        historical.update(value.as_bytes());
    }
    historical.finalize()
}

fn legacy_comment_digest(input: &CreateCommentInput) -> blake3::Hash {
    let mut historical = blake3::Hasher::new();
    historical.update(b"crab.repository.comment-submission.v1\0");
    historical.update(&input.issue.to_be_bytes());
    for value in [
        &input.author.attribution.issuer,
        &input.author.attribution.subject,
        &input.body,
    ] {
        historical.update(&(value.len() as u64).to_be_bytes());
        historical.update(value.as_bytes());
    }
    historical.finalize()
}

#[test]
fn submission_identity_follows_accounts_across_aliases_and_refuses_provider_bound_digests() {
    let original = CreateIssueInput {
        metadata: Input::default(),
        submission_id: [1; 16],
        author: actor(),
        title: "Original".into(),
        body: "Body".into(),
    };
    let canonical = issue_submission_digest(&original).unwrap();
    assert_ne!(canonical, legacy_issue_digest(&original));
    let mut alias = original.clone();
    alias.author.attribution = RepositoryAuthor {
        issuer: "https://okta.test".into(),
        subject: "another-subject".into(),
        name: "Renamed".into(),
    };
    assert_eq!(canonical, issue_submission_digest(&alias).unwrap());
    let mut different = original.clone();
    different.author.authority = crate::auth::ActorAuthority::Account {
        account: Uuid::from_u128(2),
    };
    assert_ne!(canonical, issue_submission_digest(&different).unwrap());
    let mut selected = original.clone();
    selected
        .metadata
        .selection
        .assignee_ids
        .push(Uuid::now_v7());
    assert_ne!(canonical, issue_submission_digest(&selected).unwrap());
    let comment = CreateCommentInput {
        can_mark_duplicate: false,
        can_post_locked: false,
        submission_id: [2; 16],
        issue: 1,
        author: original.author,
        body: "Comment".into(),
    };
    let comment_digest = comment_submission_digest(&comment).unwrap();
    assert_ne!(comment_digest, legacy_comment_digest(&comment));
    let mut alias_comment = comment.clone();
    alias_comment.author = alias.author;
    assert_eq!(
        comment_digest,
        comment_submission_digest(&alias_comment).unwrap()
    );
    alias_comment.author.authority = different.author.authority;
    assert_ne!(
        comment_digest,
        comment_submission_digest(&alias_comment).unwrap()
    );
}

pub(in crate::cells::repository) struct LegacySubmissionReceipt;
impl Mutation for LegacySubmissionReceipt {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 66617;
    type Input = (Option<u64>, [u8; 16], Option<[u8; 32]>);
    type Output = Vec<u8>;
    fn execute(
        context: &mut Transaction<'_>,
        (issue, request, digest): Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        use crate::cells::application::SqlValue;
        let (table, condition, parameters) = if let Some(issue) = issue {
            (
                "repository_comment_submissions",
                "issue_number=? AND request_id=?",
                vec![integer(issue)?, SqlValue::Blob(request.to_vec())],
            )
        } else {
            (
                "repository_issue_submissions",
                "request_id=?",
                vec![SqlValue::Blob(request.to_vec())],
            )
        };
        if let Some(digest) = digest {
            let mut update = vec![SqlValue::Blob(digest.to_vec())];
            update.extend(parameters.clone());
            context.query(
                &format!("UPDATE {table} SET payload_digest=? WHERE {condition}"),
                &update,
            )?;
        }
        let rows = context.query(
            &format!("SELECT payload_digest FROM {table} WHERE {condition}"),
            &parameters,
        )?;
        let [SqlValue::Blob(digest)] = rows.rows[0].as_slice() else {
            panic!("submission digest missing");
        };
        Ok(MutationResult::Success(digest.clone()))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn provider_bound_submission_stays_reserved_and_is_never_rewritten_by_account_retry() {
    let server = fixtures::fixture().await;
    let cell = cell(&server);
    let original = CreateIssueInput {
        metadata: Input::default(),
        submission_id: *Uuid::now_v7().as_bytes(),
        author: actor(),
        title: "Retained submission".into(),
        body: "Original body".into(),
    };
    let created = cell
        .client
        .command::<CreateIssue>(&cell.target, identity(), original.clone())
        .await
        .unwrap()
        .output;
    let legacy = *legacy_issue_digest(&original).as_bytes();
    cell.client
        .command::<LegacySubmissionReceipt>(
            &cell.target,
            identity(),
            (None, original.submission_id, Some(legacy)),
        )
        .await
        .unwrap();
    for authority in [
        original.author.authority,
        crate::auth::ActorAuthority::Account {
            account: Uuid::from_u128(2),
        },
    ] {
        let mut retry = original.clone();
        retry.author.authority = authority;
        assert!(matches!(
            cell.client
                .command::<CreateIssue>(&cell.target, identity(), retry)
                .await
                .unwrap()
                .output,
            CreateIssueOutcome::RequestConflict
        ));
    }
    assert_eq!(
        cell.client
            .command::<LegacySubmissionReceipt>(
                &cell.target,
                identity(),
                (None, original.submission_id, None)
            )
            .await
            .unwrap()
            .output,
        legacy
    );
    let CreateIssueOutcome::Created(created) = created else {
        panic!("original issue not created");
    };
    assert_eq!(
        cell.client
            .query::<GetIssue>(&cell.target, None, 1)
            .await
            .unwrap()
            .output
            .unwrap(),
        *created
    );
    let comment = CreateCommentInput {
        can_mark_duplicate: false,
        can_post_locked: false,
        submission_id: *Uuid::now_v7().as_bytes(),
        issue: 1,
        author: actor(),
        body: "Retained comment".into(),
    };
    let committed = cell
        .client
        .command::<CreateComment>(&cell.target, identity(), comment.clone())
        .await
        .unwrap()
        .output;
    let legacy_comment = *legacy_comment_digest(&comment).as_bytes();
    cell.client
        .command::<LegacySubmissionReceipt>(
            &cell.target,
            identity(),
            (Some(1), comment.submission_id, Some(legacy_comment)),
        )
        .await
        .unwrap();
    for authority in [
        comment.author.authority,
        crate::auth::ActorAuthority::Account {
            account: Uuid::from_u128(2),
        },
    ] {
        let mut retry = comment.clone();
        retry.author.authority = authority;
        assert!(matches!(
            cell.client
                .command::<CreateComment>(&cell.target, identity(), retry)
                .await
                .unwrap()
                .output,
            CreateCommentOutcome::RequestConflict
        ));
    }
    assert_eq!(
        cell.client
            .command::<LegacySubmissionReceipt>(
                &cell.target,
                identity(),
                (Some(1), comment.submission_id, None)
            )
            .await
            .unwrap()
            .output,
        legacy_comment.to_vec()
    );
    let CreateCommentOutcome::Created(committed) = committed else {
        panic!("original comment not created");
    };
    assert_eq!(
        cell.client
            .query::<GetComment>(
                &cell.target,
                None,
                CommentKey {
                    issue: 1,
                    number: 1
                }
            )
            .await
            .unwrap()
            .output
            .unwrap(),
        committed
    );
    fixtures::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_initial_milestone_write_rolls_back_discussion_number_and_reservation() {
    let server = fixtures::fixture().await;
    let cell = cell(&server);
    cell.client
        .command::<milestones::CreateMilestone>(
            &cell.target,
            identity(),
            milestones::CreateMilestoneInput {
                submission_id: *Uuid::now_v7().as_bytes(),
                author: actor(),
                title: "Release".into(),
                description: String::new(),
                due_on: None,
            },
        )
        .await
        .unwrap();
    for kind in [SubjectKind::Issue, SubjectKind::Pull] {
        cell.client
            .command::<ExhaustProgress>(
                &cell.target,
                identity(),
                crate::cells::repository::MAX_NUMBER,
            )
            .await
            .unwrap();
        let id = *Uuid::now_v7().as_bytes();
        let metadata = Input {
            can_triage: true,
            selection: Selection {
                milestone: Some(1),
                ..Default::default()
            },
            eligible: vec![],
        };
        assert!(create(&cell, kind, id, metadata.clone()).await.is_err());
        cell.client
            .command::<ExhaustProgress>(&cell.target, identity(), 0)
            .await
            .unwrap();
        let saved = create(&cell, kind, id, metadata).await.unwrap();
        assert_eq!(saved["Created"]["number"], 1);
        assert_eq!(saved["Created"]["version"], 1);
    }
    fixtures::close(&server).await;
}
