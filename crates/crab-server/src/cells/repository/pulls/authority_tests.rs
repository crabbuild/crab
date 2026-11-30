use super::*;
use crate::{
    app::mutation_identity, auth::ActorAuthority, cells::RepositoryCell, tests::server as fixtures,
};
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
pub(in crate::cells::repository) struct ReapplyInput {
    pub pull: u64,
    pub review: u64,
    pub actor: RepositoryActor,
}
pub(in crate::cells::repository) struct ReapplyDecision;
impl Mutation for ReapplyDecision {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 66_601;
    type Input = ReapplyInput;
    type Output = bool;
    fn execute(
        context: &mut Transaction<'_>,
        input: ReapplyInput,
    ) -> crate::cells::Result<MutationResult<bool>> {
        storage::prepare_decision(context, input.pull, input.review, &input.actor)?;
        Ok(MutationResult::Success(storage::decision_ready(
            context,
            input.pull,
            input.review,
            input.actor.authority,
        )?))
    }
}

fn actor(subject: &str) -> RepositoryActor {
    RepositoryActor {
        authority: ActorAuthority::Account {
            account: Uuid::now_v7(),
        },
        attribution: RepositoryAuthor {
            issuer: "https://first.example".into(),
            subject: subject.into(),
            name: subject.into(),
        },
    }
}
fn alias(actor: &RepositoryActor) -> RepositoryActor {
    RepositoryActor {
        authority: actor.authority,
        attribution: RepositoryAuthor {
            issuer: "https://second.example".into(),
            subject: "another-subject".into(),
            name: "Another display name".into(),
        },
    }
}
fn cell(server: &crate::server::Server) -> RepositoryCell {
    server
        .cells()
        .unwrap()
        .repository(server.repositories.values()[0].id)
        .unwrap()
}
async fn write<M: Mutation>(cell: &RepositoryCell, input: M::Input) -> M::Output {
    cell.client
        .command::<M>(&cell.target, mutation_identity().unwrap(), input)
        .await
        .unwrap()
        .output
}
async fn create(cell: &RepositoryCell, author: &RepositoryActor) -> PullRecord {
    let value = write::<CreatePull>(
        cell,
        CreatePullInput {
            metadata: Default::default(),
            code_owner_requests: Default::default(),
            draft: false,
            submission_id: *Uuid::now_v7().as_bytes(),
            author: author.clone(),
            title: "Review".into(),
            body: String::new(),
            base_ref: "refs/heads/main".into(),
            base_oid: "a".repeat(40),
            head_ref: "refs/heads/feature".into(),
            head_repository: None,
            head_oid: "b".repeat(40),
        },
    )
    .await;
    let CreatePullOutcome::Created(record) = value else {
        panic!("Pull must be created")
    };
    *record
}
async fn pull(cell: &RepositoryCell) -> PullRecord {
    cell.client
        .query::<GetPull>(&cell.target, None, 1)
        .await
        .unwrap()
        .output
        .unwrap()
}
async fn review(
    cell: &RepositoryCell,
    author: &RepositoryActor,
    state: ReviewState,
) -> CreatePullReviewOutcome {
    write::<CreatePullReview>(
        cell,
        CreatePullReviewInput {
            can_post_locked: false,
            review_teams: Vec::new(),
            pull: 1,
            submission_id: *Uuid::now_v7().as_bytes(),
            author: author.clone(),
            body: "Review".into(),
            state,
            commit_oid: "b".repeat(40),
            comparison: None,
            base_revision: None,
        },
    )
    .await
}
#[tokio::test(flavor = "multi_thread")]
async fn pull_and_comment_edits_follow_the_account_without_accepting_equal_provider_claims() {
    let server = fixtures::fixture().await;
    let cell = cell(&server);
    let original = actor("owner");
    let mut different = original.clone();
    different.authority = ActorAuthority::Account {
        account: Uuid::now_v7(),
    };
    let created = create(&cell, &original).await;
    let change = UpdatePullInput {
        number: 1,
        actor: alias(&original),
        can_triage: false,
        version: created.version,
        title: Some("Edited through another identity".into()),
        body: None,
        state: None,
        reopen_available: false,
        label_ids: None,
        assignees: None,
    };
    assert!(
        matches!(write::<UpdatePull>(&cell,change.clone()).await,UpdatePullOutcome::Updated(record) if record.version==2 && record.author==original)
    );
    assert!(matches!(
        write::<UpdatePull>(
            &cell,
            UpdatePullInput {
                actor: different.clone(),
                version: 2,
                ..change
            }
        )
        .await,
        UpdatePullOutcome::Forbidden
    ));
    let submission = CreatePullCommentInput {
        can_post_locked: false,
        can_mark_duplicate: false,
        pull: 1,
        submission_id: *Uuid::now_v7().as_bytes(),
        author: original.clone(),
        body: "Original".into(),
    };
    let comment = write::<CreatePullComment>(&cell, submission.clone()).await;
    let CreatePullCommentOutcome::Created(comment) = comment else {
        panic!("Comment must be created")
    };
    assert!(
        matches!(write::<CreatePullComment>(&cell,CreatePullCommentInput {author:alias(&original),..submission.clone()}).await,CreatePullCommentOutcome::Created(record) if record.number==comment.number)
    );
    assert!(matches!(
        write::<CreatePullComment>(
            &cell,
            CreatePullCommentInput {
                author: different.clone(),
                ..submission
            }
        )
        .await,
        CreatePullCommentOutcome::RequestConflict
    ));
    let update = UpdatePullCommentInput {
        can_post_locked: false,
        key: PullChildKey {
            pull: 1,
            number: comment.number,
        },
        actor: alias(&original),
        version: comment.version,
        body: "Alias edit".into(),
    };
    assert!(
        matches!(write::<UpdatePullComment>(&cell,update.clone()).await,UpdatePullCommentOutcome::Updated(record) if record.body=="Alias edit" && record.author==original)
    );
    assert!(matches!(
        write::<UpdatePullComment>(
            &cell,
            UpdatePullCommentInput {
                actor: different,
                version: 2,
                ..update
            }
        )
        .await,
        UpdatePullCommentOutcome::Forbidden
    ));
    fixtures::close(&server).await;
}
#[tokio::test(flavor = "multi_thread")]
async fn current_review_decisions_are_unique_by_authority_and_not_provider_provenance() {
    let server = fixtures::fixture().await;
    let cell = cell(&server);
    let owner = actor("owner");
    create(&cell, &owner).await;
    assert!(matches!(
        review(&cell, &alias(&owner), ReviewState::Approved).await,
        CreatePullReviewOutcome::OwnReview
    ));
    let first = actor("reviewer");
    let mut other = first.clone();
    other.authority = ActorAuthority::Account {
        account: Uuid::now_v7(),
    };
    let approved = review(&cell, &first, ReviewState::Approved).await;
    let CreatePullReviewOutcome::Created(approved) = approved else {
        panic!("First approval must be created")
    };
    let second = review(&cell, &other, ReviewState::ChangesRequested).await;
    let CreatePullReviewOutcome::Created(second) = second else {
        panic!("Another account must retain its independent review")
    };
    let latest = review(&cell, &alias(&first), ReviewState::ChangesRequested).await;
    let CreatePullReviewOutcome::Created(latest) = latest else {
        panic!("An alias must replace its own latest decision")
    };
    let decisions = pull(&cell).await.review_decisions;
    assert_eq!(decisions.len(), 2);
    assert!(
        decisions
            .iter()
            .any(|decision| decision.author.authority == first.authority
                && decision.review == latest.number)
    );
    assert!(
        decisions
            .iter()
            .any(|decision| decision.author.authority == other.authority
                && decision.review == second.number)
    );
    let dismissed = write::<review_dismissals::DismissReview>(
        &cell,
        review_dismissals::Input {
            submission_id: *Uuid::now_v7().as_bytes(),
            key: PullChildKey {
                pull: 1,
                number: latest.number,
            },
            version: latest.version,
            actor: owner,
            body: "Retire the current decision".into(),
            can_write: true,
            can_admin: true,
            configured_protected: false,
            base_ref: "refs/heads/main".into(),
            policy: crate::cells::repository::rulesets::ReviewDismissalPolicy::Unrestricted,
        },
    )
    .await;
    assert!(matches!(dismissed, review_dismissals::Outcome::Dismissed));
    assert!(
        write::<ReapplyDecision>(
            &cell,
            ReapplyInput {
                pull: 1,
                review: approved.number,
                actor: first.clone()
            }
        )
        .await
    );
    assert_eq!(pull(&cell).await.review_decisions.len(), 1);
    assert!(matches!(
        review(&cell, &alias(&first), ReviewState::Commented).await,
        CreatePullReviewOutcome::Created(_)
    ));
    assert_eq!(pull(&cell).await.review_decisions.len(), 1);
    assert!(matches!(
        review(&cell, &alias(&first), ReviewState::Approved).await,
        CreatePullReviewOutcome::Created(_)
    ));
    assert_eq!(pull(&cell).await.review_decisions.len(), 2);
    fixtures::close(&server).await;
}
#[tokio::test(flavor = "multi_thread")]
async fn thread_and_reply_owners_remain_distinct_from_the_current_resolver_attribution() {
    let server = fixtures::fixture().await;
    let cell = cell(&server);
    let owner = actor("owner");
    create(&cell, &owner).await;
    let thread = write::<CreatePullReviewThread>(
        &cell,
        CreatePullReviewThreadInput {
            can_post_locked: false,
            pull: 1,
            submission_id: *Uuid::now_v7().as_bytes(),
            author: owner.clone(),
            body: "Original thread".into(),
            suggested_text: None,
            base_oid: "a".repeat(40),
            head_oid: "b".repeat(40),
            path: b"README.md".to_vec(),
            old_blob_oid: Some("c".repeat(40)),
            new_blob_oid: Some("d".repeat(40)),
            side: PullReviewThreadSide::New,
            start_line: 1,
            end_line: 1,
        },
    )
    .await;
    let CreatePullReviewThreadOutcome::Created(thread) = thread else {
        panic!("Thread must be created")
    };
    let edit = UpdatePullReviewThreadInput {
        can_post_locked: false,
        key: PullReviewThreadKey {
            pull: 1,
            number: thread.number,
        },
        actor: alias(&owner),
        can_resolve: false,
        version: 1,
        body: Some("Alias thread edit".into()),
        suggested_text: None,
        resolved: None,
    };
    assert!(
        matches!(write::<UpdatePullReviewThread>(&cell,edit.clone()).await,UpdatePullReviewThreadOutcome::Updated(record) if record.author==owner)
    );
    let mut resolver = owner.clone();
    resolver.authority = ActorAuthority::Account {
        account: Uuid::now_v7(),
    };
    let resolved = write::<UpdatePullReviewThread>(
        &cell,
        UpdatePullReviewThreadInput {
            actor: resolver.clone(),
            can_resolve: true,
            version: 2,
            body: None,
            resolved: Some(true),
            ..edit.clone()
        },
    )
    .await;
    let UpdatePullReviewThreadOutcome::Updated(resolved) = resolved else {
        panic!("Current resolver must be recorded")
    };
    assert_eq!(resolved.resolved_by.as_ref(), Some(&resolver));
    let saved = cell
        .client
        .query::<GetPullReviewThread>(
            &cell.target,
            None,
            PullReviewThreadKey {
                pull: 1,
                number: thread.number,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(saved.resolved_by, Some(resolver.clone()));
    assert!(matches!(
        write::<UpdatePullReviewThread>(
            &cell,
            UpdatePullReviewThreadInput {
                actor: resolver.clone(),
                version: 3,
                ..edit.clone()
            }
        )
        .await,
        UpdatePullReviewThreadOutcome::Forbidden
    ));
    assert!(
        matches!(write::<UpdatePullReviewThread>(&cell,UpdatePullReviewThreadInput {actor:alias(&owner),can_resolve:true,version:3,body:None,resolved:Some(false),..edit}).await,UpdatePullReviewThreadOutcome::Updated(record) if record.resolved_by.is_none())
    );
    let reply = write::<CreatePullReviewReply>(
        &cell,
        CreatePullReviewReplyInput {
            can_post_locked: false,
            pull: 1,
            thread: thread.number,
            submission_id: *Uuid::now_v7().as_bytes(),
            author: owner.clone(),
            body: "Original reply".into(),
        },
    )
    .await;
    let CreatePullReviewReplyOutcome::Created(reply) = reply else {
        panic!("Reply must be created")
    };
    let update = UpdatePullReviewReplyInput {
        can_post_locked: false,
        key: PullReviewReplyKey {
            pull: 1,
            thread: thread.number,
            number: reply.number,
        },
        actor: alias(&owner),
        version: 1,
        body: "Alias reply edit".into(),
    };
    assert!(
        matches!(write::<UpdatePullReviewReply>(&cell,update.clone()).await,UpdatePullReviewReplyOutcome::Updated(record) if record.author==owner)
    );
    assert!(matches!(
        write::<UpdatePullReviewReply>(
            &cell,
            UpdatePullReviewReplyInput {
                actor: resolver,
                version: 2,
                ..update
            }
        )
        .await,
        UpdatePullReviewReplyOutcome::Forbidden
    ));
    fixtures::close(&server).await;
}
