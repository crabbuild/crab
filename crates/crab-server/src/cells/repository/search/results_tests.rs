use super::*;
use crate::cells::application::Mutation;
use crate::cells::repository::search::index::{Direction, Sort};
use crate::cells::repository::*;
use crate::cells::{MutationIdentity, RepositoryCell};
use crate::tests::server as fixtures;
use uuid::Uuid;

async fn write<M: Mutation>(cell: &RepositoryCell, input: M::Input) -> M::Output {
    let identity: MutationIdentity = crate::app::mutation_identity().unwrap();
    cell.client
        .command::<M>(&cell.target, identity, input)
        .await
        .unwrap()
        .output
}

async fn create_issue(cell: &RepositoryCell, actor: &RepositoryAuthor) {
    assert!(matches!(
        write::<CreateIssue>(
            cell,
            CreateIssueInput {
                metadata: Default::default(),
                submission_id: *Uuid::now_v7().as_bytes(),
                author: actor.clone(),
                title: "Shared searchable title".into(),
                body: "Shared searchable body".into(),
            }
        )
        .await,
        CreateIssueOutcome::Created(_)
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn issue_page_read_budget() {
    let server = fixtures::fixture().await;
    let cell = server
        .cells()
        .unwrap()
        .repository(server.repositories.values()[0].id)
        .unwrap();
    let actor = RepositoryAuthor {
        issuer: "https://identity.test".into(),
        subject: "alice".into(),
        name: "Alice".into(),
    };
    for _ in 0..30 {
        create_issue(&cell, &actor).await;
    }
    for limit in [1, 10, 30] {
        let input = SearchInput {
            limit,
            query: Some("is:issue is:open".into()),
            ..Default::default()
        };
        let started = std::time::Instant::now();
        let page = cell
            .client
            .query::<ListDiscussions>(&cell.target, None, input)
            .await
            .unwrap()
            .output;
        eprintln!(
            "issues={limit} summary_reads={} elapsed={:?}",
            page.summary_reads,
            started.elapsed()
        );
        assert_eq!(page.items.len(), usize::from(limit));
        assert_eq!(page.matching, 30);
        assert_eq!(page.summary_reads, 3);
    }
    fixtures::close(&server).await;
}

async fn seed(cell: &RepositoryCell) {
    let actor = RepositoryAuthor {
        issuer: "https://identity.test".into(),
        subject: "alice".into(),
        name: "Alice".into(),
    };
    for number in 1..=3 {
        create_issue(cell, &actor).await;
        assert!(matches!(
            write::<CreatePull>(
                cell,
                CreatePullInput {
                    code_owner_requests: Default::default(),
                    metadata: Default::default(),
                    submission_id: *Uuid::now_v7().as_bytes(),
                    author: actor.clone(),
                    draft: number == 2,
                    title: "Shared searchable title".into(),
                    body: "Shared searchable body".into(),
                    base_ref: "refs/heads/main".into(),
                    head_ref: format!("refs/heads/topic-{number}"),
                    head_repository: None,
                    base_oid: "a".repeat(40),
                    head_oid: format!("{number:040x}"),
                }
            )
            .await,
            CreatePullOutcome::Created(_)
        ));
    }
}

fn subjects(page: &Page<DiscussionSummary>) -> Vec<(SubjectKind, u64)> {
    page.items
        .iter()
        .map(|item| match item {
            DiscussionSummary::Issue(issue) => (SubjectKind::Issue, issue.number),
            DiscussionSummary::Pull(pull) => (SubjectKind::Pull, pull.number),
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn colliding_numbers_paginate_without_skips_for_tied_sorts_in_both_directions() {
    let server = fixtures::fixture().await;
    let cell = server
        .cells()
        .unwrap()
        .repository(server.repositories.values()[0].id)
        .unwrap();
    seed(&cell).await;
    let ascending = (1..=3)
        .flat_map(|number| [(SubjectKind::Issue, number), (SubjectKind::Pull, number)])
        .collect::<Vec<_>>();
    for sort in [
        Sort::Comments,
        Sort::Reactions,
        Sort::ThumbsUp,
        Sort::ThumbsDown,
        Sort::Laugh,
        Sort::Hooray,
        Sort::Confused,
        Sort::Heart,
        Sort::Rocket,
        Sort::Eyes,
        Sort::Relevance,
    ] {
        for direction in [Direction::Asc, Direction::Desc] {
            let mut input = SearchInput {
                limit: 1,
                sort,
                direction,
                query: Some("searchable".into()),
                ..Default::default()
            };
            let mut seen = Vec::new();
            for position in 0..6 {
                let page = cell
                    .client
                    .query::<ListDiscussions>(&cell.target, None, input.clone())
                    .await
                    .unwrap()
                    .output;
                assert_eq!(page.matching, 6);
                seen.extend(subjects(&page));
                assert_eq!(page.next.is_some(), position != 5);
                input.before = page.next;
            }
            let expected = if direction == Direction::Asc {
                ascending.clone()
            } else {
                ascending.iter().rev().copied().collect()
            };
            assert_eq!(seen, expected, "{sort:?} {direction:?}");
        }
    }
    fixtures::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mixed_query_kinds_counts_and_scoped_cursors_share_the_authoritative_snapshot() {
    let server = fixtures::fixture().await;
    let cell = server
        .cells()
        .unwrap()
        .repository(server.repositories.values()[0].id)
        .unwrap();
    seed(&cell).await;
    for (query, expected) in [
        ("is:issue", 3),
        ("is:pr", 3),
        ("draft:true", 1),
        ("is:issue OR draft:true", 4),
        ("is:issue is:pr", 0),
        ("base:main", 3),
        ("base:mai", 0),
        ("head:topic-", 3),
        ("head:Topic-", 0),
        ("is:pr -head:topic-2", 2),
        ("is:issue OR (base:main head:\"topic-3\")", 4),
    ] {
        let page = cell
            .client
            .query::<ListDiscussions>(
                &cell.target,
                None,
                SearchInput {
                    query: Some(query.into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .output;
        assert_eq!(
            (page.matching, page.counts.open, page.items.len()),
            (expected, expected, expected as usize),
            "{query}"
        );
    }
    let input = SearchInput {
        limit: 1,
        sort: Sort::Comments,
        ..Default::default()
    };
    let page = cell
        .client
        .query::<ListDiscussions>(&cell.target, None, input.clone())
        .await
        .unwrap()
        .output;
    let error = cell
        .client
        .query::<ListPulls>(
            &cell.target,
            None,
            SearchInput {
                before: page.next,
                ..input
            },
        )
        .await
        .err()
        .unwrap();
    assert!(matches!(error, crate::cells::Error::StaleSearch));
    let pulls = cell
        .client
        .query::<ListPulls>(&cell.target, None, SearchInput::default())
        .await
        .unwrap()
        .output;
    assert_eq!(pulls.matching, 3);
    fixtures::close(&server).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn relationship_search_excludes_pulls_and_invalidates_cursors_on_detach() {
    let server = fixtures::fixture().await;
    let cell = server
        .cells()
        .unwrap()
        .repository(server.repositories.values()[0].id)
        .unwrap();
    seed(&cell).await;
    let parent = |child, parent, version| projects::Request {
        request_id: Uuid::now_v7(),
        actor: RepositoryAuthor {
            issuer: "https://identity.test".into(),
            subject: "alice".into(),
            name: "Alice".into(),
        },
        can_write: true,
        can_triage: false,
        issue_type: None,
        cancel: false,
        command: projects::Command::Parent {
            restore_priority: None,
            child,
            parent,
            version,
        },
    };
    for child in [2, 3] {
        assert!(matches!(
            write::<projects::Change>(&cell, parent(child, Some(child - 1), 0)).await,
            projects::Outcome::Applied { .. }
        ));
    }
    for public_reader in [false, true] {
        let input = SearchInput {
            public_reader,
            query: Some("is:issue".into()),
            ..Default::default()
        };
        let page = cell
            .client
            .query::<ListDiscussions>(&cell.target, None, input)
            .await
            .unwrap()
            .output;
        assert_eq!(page.summary_reads, if public_reader { 2 } else { 5 });
        for item in page.items {
            let DiscussionSummary::Issue(issue) = item else {
                panic!("unexpected pull")
            };
            if public_reader {
                assert!(issue.hierarchy.is_none());
            } else {
                let edge = issue.hierarchy.unwrap();
                assert_eq!(edge.parent, (issue.number > 1).then_some(issue.number - 1));
                assert_eq!(edge.progress.total, u64::from(issue.number < 3));
            }
        }
    }
    let search = |query: &str| SearchInput {
        query: Some(query.into()),
        ..Default::default()
    };
    for (query, expected) in [
        ("parent-issue:#1", vec![2]),
        ("descendant-of:1", vec![3, 2]),
        ("descendant-of:1 parent-issue:1", vec![2]),
        ("is:issue -descendant-of:1", vec![1]),
        ("parent-issue:1 OR parent-issue:2", vec![3, 2]),
        ("is:issue is:open descendant-of:1", vec![3, 2]),
        ("has:parent-issue", vec![3, 2]),
        ("has:sub-issue", vec![2, 1]),
        ("no:parent-issue", vec![1]),
        ("has:sub-issue -has:parent-issue", vec![1]),
    ] {
        let page = cell
            .client
            .query::<ListDiscussions>(&cell.target, None, search(query))
            .await
            .unwrap()
            .output;
        assert_eq!(
            subjects(&page),
            expected
                .into_iter()
                .map(|n| (SubjectKind::Issue, n))
                .collect::<Vec<_>>(),
            "{query}"
        );
    }
    for query in ["-is:blocked", "is:issue OR has:sub-issue"] {
        let denied = cell
            .client
            .query::<ListDiscussions>(
                &cell.target,
                None,
                SearchInput {
                    public_reader: true,
                    ..search(query)
                },
            )
            .await;
        assert!(matches!(denied, Err(crate::cells::Error::Invalid(_))));
    }
    let input = SearchInput {
        limit: 1,
        ..search("descendant-of:1")
    };
    let first = cell
        .client
        .query::<ListDiscussions>(&cell.target, None, input.clone())
        .await
        .unwrap()
        .output;
    assert_eq!(first.matching, 2);
    assert!(matches!(
        write::<projects::Change>(&cell, parent(2, None, 1)).await,
        projects::Outcome::Applied { .. }
    ));
    let stale = cell
        .client
        .query::<ListDiscussions>(
            &cell.target,
            None,
            SearchInput {
                before: first.next,
                ..input
            },
        )
        .await;
    assert!(matches!(stale, Err(crate::cells::Error::StaleSearch)));
    let roots = cell
        .client
        .query::<ListDiscussions>(&cell.target, None, search("no:parent-issue"))
        .await
        .unwrap()
        .output;
    assert_eq!(
        subjects(&roots),
        [(SubjectKind::Issue, 2), (SubjectKind::Issue, 1)]
    );
    fixtures::close(&server).await;
}
