use super::super::index;
use super::super::people::Binding;
use super::*;
use crate::cells::repository::RepositoryActor;
use crate::{
    cells::{RepositoryCell, application::Mutation, repository::*},
    tests::server as fixtures,
};
use uuid::Uuid;

fn actor(account: u128, issuer: &str, subject: &str) -> RepositoryActor {
    RepositoryActor {
        authority: crate::auth::ActorAuthority::Account {
            account: uuid::Uuid::from_u128(account),
        },
        attribution: RepositoryAuthor {
            issuer: issuer.into(),
            subject: subject.into(),
            name: subject.into(),
        },
    }
}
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
async fn search(
    cell: &RepositoryCell,
    query: &str,
    reviewer: &RepositoryActor,
) -> index::Page<DiscussionSummary> {
    let parsed = Query::parse(Some(query)).unwrap();
    let review_teams = teams::Bindings {
        users: parsed
            .review_team_users()
            .into_iter()
            .filter(|name| name != "@me")
            .map(|name| (name, Vec::new()))
            .collect(),
        ..Default::default()
    };
    let people = parsed
        .people()
        .into_iter()
        .map(|name| Binding {
            name,
            identity: Some(crate::cells::repository::actors::identity(reviewer.authority).unwrap()),
            account: None,
        })
        .collect();
    cell.client
        .query::<ListDiscussions>(
            &cell.target,
            None,
            SearchInput {
                query: Some(query.into()),
                people,
                review_teams,
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .output
}
async fn create_pull(cell: &RepositoryCell, author: &RepositoryActor, number: u64) {
    let outcome = write::<CreatePull>(
        cell,
        CreatePullInput {
            code_owner_requests: Default::default(),
            metadata: Default::default(),
            submission_id: *Uuid::now_v7().as_bytes(),
            author: author.clone(),
            draft: false,
            title: format!("Pull {number}"),
            body: String::new(),
            base_ref: "refs/heads/main".into(),
            head_ref: format!("refs/heads/feature-{number}"),
            head_repository: None,
            base_oid: "a".repeat(40),
            head_oid: "b".repeat(40),
        },
    )
    .await;
    assert!(matches!(outcome, CreatePullOutcome::Created(_)));
}
async fn request(
    cell: &RepositoryCell,
    pull: u64,
    author: &RepositoryActor,
    reviewer: &RepositoryActor,
    requested: bool,
) {
    let current = cell
        .client
        .query::<GetPull>(&cell.target, None, pull)
        .await
        .unwrap()
        .output
        .unwrap();
    let outcome = write::<pulls::review_requests::SetReviewRequest>(
        cell,
        pulls::review_requests::Selection {
            pull,
            version: current.version,
            actor: author.clone(),
            can_manage: true,
            reviewer: reviewer.clone(),
            requested,
        },
    )
    .await;
    assert!(matches!(
        outcome,
        pulls::review_requests::Outcome::Applied(_)
    ));
}
#[test]
fn reviewer_navigation_preserves_conditional_groups_and_native_personal_selection() {
    for (source, mine) in [
        ("is:open review-requested:BOB", false),
        ("(review-requested:bob OR label:bug) is:open", false),
        ("is:open user-review-requested:@me", true),
        ("-review-requested:@me", false),
    ] {
        assert_eq!(
            Query::parse(Some(source))
                .unwrap()
                .review_requested_from_me(),
            mine
        );
    }
    for source in [
        "review-requested:",
        "reviewed-by:@unknown",
        "review-involves:a,b",
        "user-review-requested:team/name",
    ] {
        assert!(Query::parse(Some(source)).is_err(), "{source}");
    }
    let query = Query::parse(Some("review-requested:@me")).unwrap();
    assert!(query.validate_people(&[]).is_err());
    assert!(
        query
            .validate_people(&[Binding {
                name: "@me".into(),
                identity: None,
                account: None,
            }])
            .is_err()
    );
}
#[tokio::test(flavor = "multi_thread")]
async fn request_review_cancel_replay_and_refresh_preserve_indexed_participation() {
    let server = fixtures::fixture().await;
    let cell = server
        .cells()
        .unwrap()
        .repository(server.repositories.values()[0].id)
        .unwrap();
    let alice = actor(1, "https://one.test", "alice");
    let bob = actor(2, "https://one.test", "bob");
    create_pull(&cell, &alice, 1).await;
    request(&cell, 1, &alice, &bob, true).await;
    let mut alias = bob.clone();
    alias.attribution = RepositoryAuthor {
        issuer: "https://okta.test".into(),
        subject: "enterprise-reviewer".into(),
        name: "Renamed Bob".into(),
    };
    assert_eq!(
        search(&cell, "review-requested:bob", &alias).await.matching,
        1
    );
    let mut distinct = bob.clone();
    distinct.authority = crate::auth::ActorAuthority::Account {
        account: Uuid::from_u128(999),
    };
    assert_eq!(
        search(&cell, "review-requested:bob", &distinct)
            .await
            .matching,
        0
    );
    assert_eq!(
        search(&cell, "review-requested:bob", &bob).await.matching,
        1
    );
    assert_eq!(search(&cell, "reviewed-by:bob", &bob).await.matching, 0);
    assert_eq!(
        search(
            &cell,
            "review-requested:bob",
            &actor(3, "https://two.test", "bob")
        )
        .await
        .matching,
        0
    );
    request(&cell, 1, &alice, &bob, false).await;
    assert_eq!(search(&cell, "review-involves:bob", &bob).await.matching, 0);
    request(&cell, 1, &alice, &bob, true).await;
    let review = CreatePullReviewInput {
        can_post_locked: false,
        base_revision: None,
        review_teams: Vec::new(),
        submission_id: *Uuid::now_v7().as_bytes(),
        pull: 1,
        author: bob.clone(),
        body: "Review comment".into(),
        state: ReviewState::Commented,
        commit_oid: "b".repeat(40),
        comparison: None,
    };
    write::<CreatePullReview>(&cell, review.clone()).await;
    assert_eq!(
        search(&cell, "review-requested:bob", &bob).await.matching,
        0
    );
    assert_eq!(search(&cell, "reviewed-by:bob", &bob).await.matching, 1);
    assert_eq!(search(&cell, "review-involves:bob", &bob).await.matching, 1);
    request(&cell, 1, &alice, &bob, true).await;
    write::<CreatePullReview>(&cell, review).await;
    assert_eq!(
        search(&cell, "user-review-requested:bob", &bob)
            .await
            .matching,
        1
    );
    let pull = cell
        .client
        .query::<GetPull>(&cell.target, None, 1)
        .await
        .unwrap()
        .output
        .unwrap();
    write::<UpdatePull>(
        &cell,
        UpdatePullInput {
            number: 1,
            actor: alice.clone(),
            can_triage: true,
            version: pull.version,
            title: Some("Refreshed title".into()),
            body: None,
            state: None,
            reopen_available: false,
            label_ids: None,
            assignees: None,
        },
    )
    .await;
    assert_eq!(
        search(&cell, "review-requested:bob reviewed-by:bob", &bob)
            .await
            .matching,
        1
    );
    fixtures::close(&server).await;
}
#[tokio::test(flavor = "multi_thread")]
async fn rebuild_pages_review_history_and_sparse_requests_without_changing_versions_or_submissions()
{
    let server = fixtures::fixture().await;
    let cell = server
        .cells()
        .unwrap()
        .repository(server.repositories.values()[0].id)
        .unwrap();
    let alice = actor(1, "https://one.test", "alice");
    let bob = actor(2, "https://one.test", "bob");
    for number in 1..=17 {
        create_pull(&cell, &alice, number).await;
        request(&cell, number, &alice, &bob, true).await;
        write::<CreatePullReview>(
            &cell,
            CreatePullReviewInput {
                can_post_locked: false,
                base_revision: None,
                review_teams: Vec::new(),
                submission_id: *Uuid::now_v7().as_bytes(),
                pull: number,
                author: bob.clone(),
                body: "Reviewed".into(),
                state: ReviewState::Commented,
                commit_oid: "b".repeat(40),
                comparison: None,
            },
        )
        .await;
        if number % 2 == 0 {
            request(&cell, number, &alice, &bob, true).await;
        }
    }
    use review_requests::teams::{SetTeamReviewRequest, TeamOutcome, TeamSelection};
    let team = Uuid::now_v7();
    let pull = cell
        .client
        .query::<GetPull>(&cell.target, None, 1)
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(matches!(
        write::<SetTeamReviewRequest>(
            &cell,
            TeamSelection {
                pull: 1,
                version: pull.version,
                actor: alice.clone(),
                team,
                recipients: Some(Vec::new()),
                routing: None,
            }
        )
        .await,
        TeamOutcome::Applied,
    ));
    let before = cell
        .client
        .query::<GetPull>(&cell.target, None, 1)
        .await
        .unwrap()
        .output;
    let status = cell
        .client
        .query::<index::GetSearchIndexStatus>(&cell.target, None, ())
        .await
        .unwrap()
        .output;
    let index::SearchIndexStatus::Ready {
        generation: old, ..
    } = status
    else {
        panic!("not ready")
    };
    let generation = Uuid::now_v7();
    write::<index::RebuildIndex>(
        &cell,
        index::RebuildSearchInput::Begin {
            expected: Some(old),
            generation,
        },
    )
    .await;
    let mut review_steps = 0;
    let mut request_steps = 0;
    loop {
        let status = cell
            .client
            .query::<index::GetSearchIndexStatus>(&cell.target, None, ())
            .await
            .unwrap()
            .output;
        let index::SearchIndexStatus::Building { progress, .. } = status else {
            break;
        };
        if progress.phase == index::SearchIndexPhase::Reviews {
            review_steps += 1;
        }
        if progress.phase == index::SearchIndexPhase::ReviewRequests {
            request_steps += 1;
        }
        write::<index::RebuildIndex>(
            &cell,
            index::RebuildSearchInput::Step {
                generation,
                version: progress.version,
            },
        )
        .await;
    }
    assert!(review_steps >= 3 && request_steps >= 3);
    assert_eq!(search(&cell, "reviewed-by:bob", &bob).await.matching, 17);
    let pending = search(&cell, "review-requested:bob", &bob).await;
    assert_eq!((pending.matching, pending.counts.open), (8, 8));
    assert_eq!(
        cell.client
            .query::<GetPull>(&cell.target, None, 1)
            .await
            .unwrap()
            .output,
        before
    );
    let rebuilt = cell
        .client
        .query::<ListDiscussions>(
            &cell.target,
            None,
            SearchInput {
                query: Some("is:open team-review-requested:team/engineering".into()),
                review_teams: teams::Bindings {
                    named: vec![("team/engineering".into(), Some(team))],
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(rebuilt.matching, 1);
    fixtures::close(&server).await;
}
