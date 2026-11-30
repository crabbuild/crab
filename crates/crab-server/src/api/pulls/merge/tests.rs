use super::*;
use crate::{
    auth::ActorAuthority,
    cells::repository::{RepositoryActor, RepositoryAuthor, rulesets::RulesetId},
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
fn record(author: RepositoryActor) -> PullMerge {
    PullMerge {
        request_id: Uuid::now_v7().to_string(),
        author,
        method: MergeMethod::MergeCommit,
        pull_version: 1,
        base_oid: "a".repeat(40),
        head_oid: "b".repeat(40),
        commit_oid: "c".repeat(40),
        message: "Captured merge".into(),
        created_at: 1,
        publication_plan: None,
        tested_candidate: false,
        bypass_rulesets: vec![],
    }
}

#[test]
fn unpublished_bypass_recovery_matches_account_authority_and_keeps_original_attribution() {
    let account = Uuid::now_v7();
    let author = actor(account, "original-login");
    let mut saved = record(author.clone());
    saved
        .bypass_rulesets
        .push(RulesetId::Repository(Uuid::now_v7()));
    assert!(validate_bypass_actor(&saved, &actor(account, "another-approved-login")).is_ok());
    assert!(matches!(
        validate_bypass_actor(&saved, &actor(Uuid::now_v7(), "original-login")),
        Err(Error::Forbidden)
    ));
    assert_eq!(saved.author, author);
}

#[test]
fn ordinary_recovery_keeps_saved_author_while_allowing_an_independently_admitted_writer() {
    let author = actor(Uuid::now_v7(), "original-login");
    let saved = record(author.clone());
    let other = actor(Uuid::now_v7(), "original-login");
    let retry = NewPullMerge {
        author: other.clone(),
        request_id: saved.request_id.clone(),
        method: saved.method,
        tested_candidate_oid: None,
        pull_version: saved.pull_version,
        base_oid: saved.base_oid.clone(),
        head_oid: saved.head_oid.clone(),
        message: saved.message.clone(),
        bypass_rulesets: vec![],
    };
    assert!(same_request(&saved, &retry));
    assert!(validate_bypass_actor(&saved, &other).is_ok());
    assert_eq!(saved.author, author);
}
