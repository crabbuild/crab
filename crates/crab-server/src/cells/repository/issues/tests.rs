use super::*;
use crate::{
    auth::ActorAuthority,
    cells::{Address, runtime::TestRuntime},
};
use uuid::Uuid;

fn actor(account: Uuid, subject: &str) -> RepositoryActor {
    RepositoryActor {
        authority: ActorAuthority::Account { account },
        attribution: RepositoryAuthor {
            issuer: "https://identity.test".into(),
            subject: subject.into(),
            name: subject.into(),
        },
    }
}
async fn write<M: Mutation>(runtime: &TestRuntime, target: Address, input: M::Input) -> M::Output {
    runtime
        .client
        .command::<M>(target, crate::app::mutation_identity().unwrap(), input)
        .await
        .unwrap()
        .output
}
async fn history(runtime: &TestRuntime, target: Address) -> serde_json::Value {
    serde_json::to_value(
        runtime
            .client
            .query::<activity::ListActivity>(
                target,
                None,
                activity::Query {
                    subject: Some(collaboration::Subject {
                        kind: collaboration::SubjectKind::Issue,
                        number: 1,
                    }),
                    before: None,
                    limit: 50,
                },
            )
            .await
            .unwrap()
            .output,
    )
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn issue_and_comment_authority_survives_aliases_and_refuses_colliding_provider_subjects() {
    let runtime = TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let target = Address::Repository(Uuid::now_v7());
    runtime.client.initialize(target).await.unwrap();
    let account = Uuid::now_v7();
    let original = actor(account, "original-login");
    let alias = actor(account, "another-approved-login");
    let other = actor(Uuid::now_v7(), "original-login");
    let input = CreateIssueInput {
        metadata: Default::default(),
        submission_id: *Uuid::now_v7().as_bytes(),
        author: original.clone(),
        title: "Account-owned issue".into(),
        body: "Original issue".into(),
    };
    let CreateIssueOutcome::Created(first) =
        write::<CreateIssue>(&runtime, target, input.clone()).await
    else {
        panic!("Issue creation failed");
    };
    let mut retry = input.clone();
    retry.author = alias.clone();
    assert_eq!(
        write::<CreateIssue>(&runtime, target, retry).await,
        CreateIssueOutcome::Created(first.clone())
    );
    let mut collision = input;
    collision.author = other.clone();
    assert_eq!(
        write::<CreateIssue>(&runtime, target, collision).await,
        CreateIssueOutcome::RequestConflict
    );
    let issue_edit = UpdateIssueInput {
        number: first.number,
        actor: alias.clone(),
        can_triage: false,
        can_moderate: false,
        version: first.version,
        title: None,
        body: Some("Alias visible issue edit".into()),
        state: None,
        state_reason: None,
        label_ids: None,
        assignees: None,
    };
    let UpdateIssueOutcome::Updated(updated) =
        write::<UpdateIssue>(&runtime, target, issue_edit.clone()).await
    else {
        panic!("Alias issue edit failed");
    };
    assert_eq!(updated.author, original);
    assert_eq!(updated.body, "Alias visible issue edit");
    let comment_input = CreateCommentInput {
        can_post_locked: false,
        can_mark_duplicate: false,
        submission_id: *Uuid::now_v7().as_bytes(),
        issue: first.number,
        author: original.clone(),
        body: "Original comment".into(),
    };
    let CreateCommentOutcome::Created(comment) =
        write::<CreateComment>(&runtime, target, comment_input.clone()).await
    else {
        panic!("Comment creation failed");
    };
    let mut retry = comment_input.clone();
    retry.author = alias.clone();
    assert_eq!(
        write::<CreateComment>(&runtime, target, retry).await,
        CreateCommentOutcome::Created(comment.clone())
    );
    let mut collision = comment_input;
    collision.author = other.clone();
    assert_eq!(
        write::<CreateComment>(&runtime, target, collision).await,
        CreateCommentOutcome::RequestConflict
    );
    let edit = UpdateCommentInput {
        key: CommentKey {
            issue: first.number,
            number: comment.number,
        },
        actor: alias,
        can_moderate: false,
        version: comment.version,
        body: "Alias visible comment edit".into(),
    };
    let UpdateCommentOutcome::Updated(comment) =
        write::<UpdateComment>(&runtime, target, edit.clone()).await
    else {
        panic!("Alias comment edit failed");
    };
    assert_eq!(comment.author, original);
    assert_eq!(comment.body, "Alias visible comment edit");
    let before = history(&runtime, target).await;
    let mut denied = issue_edit;
    denied.actor = other.clone();
    denied.version = updated.version;
    denied.body = Some("Must not replace issue".into());
    assert_eq!(
        write::<UpdateIssue>(&runtime, target, denied).await,
        UpdateIssueOutcome::Forbidden
    );
    let mut denied = edit;
    denied.actor = other;
    denied.version = comment.version;
    denied.body = "Must not replace comment".into();
    assert_eq!(
        write::<UpdateComment>(&runtime, target, denied).await,
        UpdateCommentOutcome::Forbidden
    );
    assert_eq!(
        runtime
            .client
            .query::<GetIssue>(target, None, first.number)
            .await
            .unwrap()
            .output,
        Some(*updated)
    );
    assert_eq!(
        runtime
            .client
            .query::<GetComment>(
                target,
                None,
                CommentKey {
                    issue: first.number,
                    number: comment.number
                }
            )
            .await
            .unwrap()
            .output,
        Some(comment)
    );
    assert_eq!(history(&runtime, target).await, before);
    runtime.shutdown().await.unwrap();
}
