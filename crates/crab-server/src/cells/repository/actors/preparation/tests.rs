use super::*;
use crate::cells::{
    Address, CellClient,
    repository::{
        self, RepositoryActor, RepositoryAuthor,
        actors::tests::{Edit, EditFixture, InspectRetained},
    },
    runtime::{self, RunningCells},
};
use crate::tests::server::lose_responses;
use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

const SOURCE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
fn identity(actor: &RepositoryActor) -> crate::cells::directory::IdentityKey {
    crate::cells::directory::IdentityKey {
        issuer: actor.attribution.issuer.clone(),
        subject: actor.attribution.subject.clone(),
    }
}
fn viewed_digest(identity: &crate::cells::directory::IdentityKey) -> String {
    let mut hash = blake3::Hasher::new_derive_key("crab pull viewed files account v1");
    for part in [&identity.issuer, &identity.subject] {
        hash.update(&(part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    hash.finalize().to_hex().to_string()
}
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
async fn write<M: Mutation>(client: &CellClient, target: Address, input: M::Input) -> M::Output {
    client
        .command::<M>(target, crate::app::mutation_identity().unwrap(), input)
        .await
        .unwrap()
        .output
}
async fn read<R: Read>(client: &CellClient, target: Address, input: R::Input) -> R::Output {
    client.query::<R>(target, None, input).await.unwrap().output
}
async fn seed(
    client: &CellClient,
    target: Address,
    alice: &RepositoryActor,
    bob: &RepositoryActor,
    duplicate: bool,
) {
    use repository::*;
    assert!(matches!(
        write::<CreateIssue>(
            client,
            target,
            CreateIssueInput {
                metadata: Default::default(),
                submission_id: *Uuid::now_v7().as_bytes(),
                author: alice.clone(),
                title: "Retained source".into(),
                body: "Original issue bytes".into()
            }
        )
        .await,
        CreateIssueOutcome::Created(_)
    ));
    assert!(matches!(
        write::<CreateComment>(
            client,
            target,
            CreateCommentInput {
                can_post_locked: false,
                can_mark_duplicate: false,
                issue: 1,
                submission_id: *Uuid::now_v7().as_bytes(),
                author: bob.clone(),
                body: "Original comment bytes".into()
            }
        )
        .await,
        CreateCommentOutcome::Created(_)
    ));
    assert!(matches!(
        write::<CreatePull>(
            client,
            target,
            CreatePullInput {
                metadata: Default::default(),
                code_owner_requests: Default::default(),
                draft: false,
                submission_id: *Uuid::now_v7().as_bytes(),
                author: alice.clone(),
                title: "Retained review source".into(),
                body: String::new(),
                base_ref: "refs/heads/main".into(),
                base_oid: "a".repeat(40),
                head_ref: "refs/heads/feature".into(),
                head_repository: None,
                head_oid: "b".repeat(40)
            }
        )
        .await,
        CreatePullOutcome::Created(_)
    ));
    assert!(matches!(
        write::<CreatePullReview>(
            client,
            target,
            CreatePullReviewInput {
                can_post_locked: false,
                review_teams: vec![],
                pull: 1,
                submission_id: *Uuid::now_v7().as_bytes(),
                author: bob.clone(),
                body: "Original approval bytes".into(),
                state: ReviewState::Approved,
                commit_oid: "b".repeat(40),
                comparison: None,
                base_revision: None
            }
        )
        .await,
        CreatePullReviewOutcome::Created(_)
    ));
    write::<EditFixture>(
        client,
        target,
        Edit::Unprepare {
            identity: identity(alice),
            duplicate,
        },
    )
    .await;
}
fn mappings(
    frame: &Frame,
    alice: &RepositoryActor,
    bob: &RepositoryActor,
    duplicate: bool,
) -> Vec<Mapping> {
    frame
        .entries
        .iter()
        .filter(|entry| entry.authority.is_none())
        .map(|entry| {
            if matches!(entry.evidence, Evidence::OpaqueReceipt { .. }) {
                return Mapping::Reserve {
                    address: entry.address.clone(),
                };
            }
            let original = match &entry.evidence {
                Evidence::Recorded { attribution } => crate::cells::directory::IdentityKey {
                    issuer: attribution.issuer.clone(),
                    subject: attribution.subject.clone(),
                },
                Evidence::Qualified { identity } => identity.clone(),
                Evidence::Hashed { algorithm, digest } => {
                    assert!(matches!(algorithm, HashKind::Viewed));
                    let first = identity(alice);
                    if viewed_digest(&first) == *digest {
                        first
                    } else {
                        assert!(duplicate, "unexpected retained private preimage");
                        let alias = crate::cells::directory::IdentityKey {
                            issuer: first.issuer,
                            subject: "second-approved-login".into(),
                        };
                        assert_eq!(viewed_digest(&alias), *digest);
                        alias
                    }
                }
                Evidence::OpaqueReceipt { .. } => unreachable!(),
            };
            let authority = if original.subject == bob.attribution.subject {
                bob.authority
            } else {
                alice.authority
            };
            Mapping::Bind {
                address: entry.address.clone(),
                identity: original,
                authority,
            }
        })
        .collect()
}
fn input(
    frame: &Frame,
    alice: &RepositoryActor,
    bob: &RepositoryActor,
    operator: Uuid,
    duplicate: bool,
) -> Input {
    Input {
        query: frame.query.clone(),
        expected_digest: frame.digest.clone(),
        source: SOURCE.into(),
        actor: operator,
        reason: "Reviewed original account identities and captured source".into(),
        mappings: mappings(frame, alice, bob, duplicate),
    }
}
async fn stop(started: RunningCells) {
    runtime::finish_shutdown(
        started
            .node
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}
async fn version(client: &CellClient, target: Address) -> u64 {
    let PreparationStatus::Preparing { version, .. } = read::<GetStatus>(client, target, ()).await
    else {
        panic!("preparation must remain closed")
    };
    version
}

#[tokio::test(flavor = "multi_thread")]
async fn retained_native_preparation_preserves_source_and_checkpoint_across_lost_reply_restart_and_full_certification()
 {
    let local = tempfile::TempDir::new().unwrap();
    let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let loss = Arc::new(AtomicUsize::new(0));
    let started = runtime::test_node_with_application(
        local.path(),
        public.local_addr().unwrap(),
        lose_responses(loss.clone()),
    )
    .await;
    let target = Address::Repository(Uuid::now_v7());
    started.client.initialize(target).await.unwrap();
    let alice = actor(Uuid::now_v7(), "alice");
    let bob = actor(Uuid::now_v7(), "bob");
    let operator = Uuid::now_v7();
    seed(&started.client, target, &alice, &bob, false).await;
    let original = read::<InspectRetained>(&started.client, target, ()).await;
    assert!(matches!(
        read::<GetStatus>(&started.client, target, ()).await,
        PreparationStatus::Outdated
    ));
    assert!(
        started
            .client
            .query::<repository::GetIssue>(target, None, 1)
            .await
            .is_err()
    );
    let first = read::<Inspect>(
        &started.client,
        target,
        Query {
            kind: SourceKind::Issue,
            after: None,
        },
    )
    .await;
    let prepared = input(&first, &alice, &bob, operator, false);
    let mut changed = prepared.clone();
    changed.expected_digest = "0".repeat(64);
    assert!(matches!(
        write::<Prepare>(&started.client, target, changed).await,
        Prepared::Conflict
    ));
    assert!(matches!(
        read::<GetStatus>(&started.client, target, ()).await,
        PreparationStatus::Outdated
    ));
    let mut incomplete = prepared.clone();
    incomplete.mappings.clear();
    assert!(
        started
            .client
            .command::<Prepare>(target, crate::app::mutation_identity().unwrap(), incomplete)
            .await
            .is_err()
    );
    assert!(matches!(
        read::<GetStatus>(&started.client, target, ()).await,
        PreparationStatus::Outdated
    ));
    let retry = crate::app::mutation_identity().unwrap();
    loss.store(3, Ordering::SeqCst);
    assert!(matches!(
        started
            .client
            .command::<Prepare>(target, retry, prepared.clone())
            .await,
        Err(crate::cells::Error::Pending { .. })
    ));
    loss.store(0, Ordering::SeqCst);
    assert_eq!(version(&started.client, target).await, 1);
    stop(started).await;
    let restored = runtime::test_node(local.path(), public.local_addr().unwrap()).await;
    let replayed = restored
        .client
        .command::<Prepare>(target, retry, prepared.clone())
        .await
        .unwrap();
    let again = restored
        .client
        .command::<Prepare>(target, retry, prepared.clone())
        .await
        .unwrap();
    assert_eq!(replayed.receipt, again.receipt);
    assert_eq!(
        serde_json::to_value(&replayed.output).unwrap(),
        serde_json::to_value(&again.output).unwrap()
    );
    assert_eq!(version(&restored.client, target).await, 1);
    assert!(matches!(
        write::<Prepare>(&restored.client, target, prepared.clone()).await,
        Prepared::Conflict
    ));
    let Prepared::Applied(first) = replayed.output else {
        panic!("durable prepare response missing")
    };
    let mut query = source::following(&first.query, first.next);
    let mut kinds = BTreeSet::from([SourceKind::Issue]);
    let mut capture_count = 1usize;
    let mut private_refused = false;
    while let Some(next) = query {
        assert!(
            capture_count < 200,
            "bounded source capture did not advance"
        );
        kinds.insert(next.kind);
        let frame = read::<Inspect>(&restored.client, target, next).await;
        let prepared = input(&frame, &alice, &bob, operator, false);
        let mut wrong_source = prepared.clone();
        wrong_source.source = "b".repeat(64);
        assert!(matches!(
            write::<Prepare>(&restored.client, target, wrong_source).await,
            Prepared::SourceConflict
        ));
        if frame.query.kind == SourceKind::PrivatePullState && !prepared.mappings.is_empty() {
            let before = version(&restored.client, target).await;
            let mut wrong = prepared.clone();
            let Mapping::Bind { identity, .. } = &mut wrong.mappings[0] else {
                panic!("private source must require a preimage")
            };
            identity.subject = "unrelated-login".into();
            assert!(
                restored
                    .client
                    .command::<Prepare>(target, crate::app::mutation_identity().unwrap(), wrong)
                    .await
                    .is_err()
            );
            assert_eq!(version(&restored.client, target).await, before);
            private_refused = true;
        }
        let Prepared::Applied(applied) = write::<Prepare>(&restored.client, target, prepared).await
        else {
            panic!("reviewed source not copied")
        };
        query = source::following(&applied.query, applied.next);
        capture_count += 1;
    }
    assert_eq!(kinds.len(), 35);
    assert!(private_refused);
    assert_eq!(
        read::<InspectRetained>(&restored.client, target, ()).await,
        original
    );
    let mut certify_count = 0usize;
    let mut altered = false;
    let mut saw_source_conflict = false;
    loop {
        let state = read::<GetStatus>(&restored.client, target, ()).await;
        let PreparationStatus::Preparing {
            version,
            after: Some(next),
            ..
        } = state
        else {
            panic!("certificate unexpectedly ready")
        };
        assert!(
            certify_count < 200,
            "bounded source certification did not advance"
        );
        if next.kind == SourceKind::PrivatePullState && !altered {
            write::<EditFixture>(
                &restored.client,
                target,
                Edit::ViewedVersion {
                    identity: identity(&alice),
                    version: 8,
                },
            )
            .await;
            altered = true;
        }
        let certification = Certification {
            source: SOURCE.into(),
            expected_version: version,
            actor: operator,
            reason: "Verified unchanged retained source and canonical ownership".into(),
        };
        let mut stale = certification.clone();
        stale.expected_version = version.saturating_sub(1);
        assert!(matches!(
            write::<Certify>(&restored.client, target, stale).await,
            Certified::Conflict
        ));
        let outcome = write::<Certify>(&restored.client, target, certification).await;
        if matches!(outcome, Certified::Conflict) {
            assert!(altered && next.kind == SourceKind::PrivatePullState);
            assert_eq!(self::version(&restored.client, target).await, version);
            assert!(
                restored
                    .client
                    .query::<repository::GetIssue>(target, None, 1)
                    .await
                    .is_err()
            );
            write::<EditFixture>(
                &restored.client,
                target,
                Edit::ViewedVersion {
                    identity: identity(&alice),
                    version: 7,
                },
            )
            .await;
            saw_source_conflict = true;
            continue;
        }
        certify_count += 1;
        if matches!(outcome, Certified::Ready) {
            break;
        }
        assert!(matches!(outcome, Certified::Incomplete));
    }
    assert!(saw_source_conflict);
    assert!(
        matches!(read::<GetStatus>(&restored.client,target,()).await,PreparationStatus::Ready {source:Some(source),..} if source==SOURCE)
    );
    assert_eq!(
        read::<InspectRetained>(&restored.client, target, ()).await,
        original
    );
    let mut events = Vec::new();
    let mut after = None;
    loop {
        let page = read::<Audit>(&restored.client, target, after).await;
        events.extend(page.items);
        after = page.next;
        if after.is_none() {
            break;
        }
    }
    assert_eq!(events.len(), capture_count + certify_count);
    assert_eq!(
        events.iter().filter(|event| event.certification).count(),
        certify_count
    );
    assert!(
        events
            .iter()
            .enumerate()
            .all(|(index, event)| event.version == index as u64 + 1
                && event.source == SOURCE
                && event.actor == operator)
    );
    stop(restored).await;
    let ready = runtime::test_node(local.path(), public.local_addr().unwrap()).await;
    let issue = read::<repository::GetIssue>(&ready.client, target, 1)
        .await
        .unwrap();
    assert_eq!(issue.author.authority, alice.authority);
    let comment = read::<repository::GetComment>(
        &ready.client,
        target,
        repository::CommentKey {
            issue: 1,
            number: 1,
        },
    )
    .await
    .unwrap();
    assert_eq!(comment.author.authority, bob.authority);
    let pull = read::<repository::GetPull>(&ready.client, target, 1)
        .await
        .unwrap();
    assert_eq!(pull.review_decisions.len(), 1);
    assert_eq!(pull.review_decisions[0].author.authority, bob.authority);
    let alias = RepositoryActor {
        authority: alice.authority,
        attribution: RepositoryAuthor {
            issuer: "https://other-provider.test".into(),
            subject: "approved-alias".into(),
            name: "New login".into(),
        },
    };
    let viewed = read::<repository::pulls::viewed::GetViewedFiles>(
        &ready.client,
        target,
        repository::pulls::viewed::ViewedQuery {
            target: repository::pulls::viewed::ViewedKey {
                pull: 1,
                actor: alias,
            },
            cursor: None,
        },
    )
    .await;
    let viewed = serde_json::to_value(viewed).unwrap();
    assert_eq!(viewed["Page"]["version"], 7);
    assert_eq!(viewed["Page"]["files"]["a".repeat(64)], "b".repeat(64));
    assert_eq!(
        read::<InspectRetained>(&ready.client, target, ()).await,
        original
    );
    stop(ready).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retained_private_aliases_cannot_bind_two_physical_drafts_to_one_canonical_owner() {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let target = Address::Repository(Uuid::now_v7());
    runtime.client.initialize(target).await.unwrap();
    let alice = actor(Uuid::now_v7(), "alice");
    let bob = actor(Uuid::now_v7(), "bob");
    let operator = Uuid::now_v7();
    seed(&runtime.client, target, &alice, &bob, true).await;
    let original = read::<InspectRetained>(&runtime.client, target, ()).await;
    let mut next = Query {
        kind: SourceKind::Issue,
        after: None,
    };
    for _ in 0..200 {
        let frame = read::<Inspect>(&runtime.client, target, next).await;
        let prepared = input(&frame, &alice, &bob, operator, true);
        if frame.query.kind == SourceKind::PrivatePullState && !prepared.mappings.is_empty() {
            assert_eq!(prepared.mappings.len(), 2);
            let before = version(&runtime.client, target).await;
            assert!(
                runtime
                    .client
                    .command::<Prepare>(target, crate::app::mutation_identity().unwrap(), prepared)
                    .await
                    .is_err()
            );
            assert_eq!(version(&runtime.client, target).await, before);
            let refused = read::<Inspect>(&runtime.client, target, frame.query.clone()).await;
            assert!(
                refused
                    .entries
                    .iter()
                    .all(|entry| entry.authority.is_none())
            );
            assert_eq!(
                read::<InspectRetained>(&runtime.client, target, ()).await,
                original
            );
            assert!(
                runtime
                    .client
                    .query::<repository::GetIssue>(target, None, 1)
                    .await
                    .is_err()
            );
            runtime.shutdown().await.unwrap();
            return;
        }
        let Prepared::Applied(applied) = write::<Prepare>(&runtime.client, target, prepared).await
        else {
            panic!("retained capture failed")
        };
        next = source::following(&applied.query, applied.next)
            .expect("private retained source must be inspected");
    }
    panic!("private retained source was not reached");
}

mod process;
