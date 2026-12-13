use crab_metadata::commit_graph::{CommitEntry, CommitGraphSummary};

use super::*;

fn manifest_with_refs(pairs: &[(&str, &str)]) -> Manifest {
    let refs = pairs
        .iter()
        .map(|(name, sha)| ((*name).to_owned(), (*sha).to_owned()))
        .collect();
    let mut manifest = Manifest::default_for_repo("refs/heads/main");
    manifest.generation = 1;
    manifest.refs = refs;
    manifest.seal_git_validation();
    manifest
}

#[test]
fn tip_sha_is_accepted_by_default_policy() {
    let tip = "a".repeat(40);
    let manifest = manifest_with_refs(&[("refs/heads/main", &tip)]);
    let wants = vec![FetchWant::new(&tip, "refs/heads/main")];

    let result = validate_fetch_wants_with_manifest(&wants, &manifest, None, &Default::default());

    assert_eq!(result.len(), 1);
    assert!(result[0].1.is_ok());
}

#[test]
fn non_tip_sha_is_rejected_when_only_tips_are_allowed() {
    let tip = "a".repeat(40);
    let non_tip = "b".repeat(40);
    let manifest = manifest_with_refs(&[("refs/heads/main", &tip)]);
    let wants = vec![FetchWant::new(&non_tip, "refs/heads/feature")];
    let policy = FetchAdmissionPolicy {
        allow_any_sha_in_want: false,
        allow_tip_sha_in_want: true,
        allow_reachable_sha_in_want: false,
        transfer_hide_refs: Vec::new(),
    };

    let result = validate_fetch_wants_with_manifest(&wants, &manifest, None, &policy);

    assert_eq!(
        result[0].1,
        Err(FetchAdmissionReject::NotAtTip { sha: non_tip })
    );
}

#[test]
fn allow_any_sha_accepts_non_tip_wants() {
    let tip = "a".repeat(40);
    let non_tip = "b".repeat(40);
    let manifest = manifest_with_refs(&[("refs/heads/main", &tip)]);
    let wants = vec![FetchWant::new(&non_tip, "refs/heads/feature")];
    let policy = FetchAdmissionPolicy {
        allow_any_sha_in_want: true,
        allow_tip_sha_in_want: false,
        allow_reachable_sha_in_want: false,
        transfer_hide_refs: Vec::new(),
    };

    let result = validate_fetch_wants_with_manifest(&wants, &manifest, None, &policy);

    assert!(result[0].1.is_ok());
}

#[test]
fn reachable_sha_is_accepted_when_summary_proves_reachability() {
    let ancestor = "a".repeat(40);
    let tip = "b".repeat(40);
    let summary = CommitGraphSummary {
        generation: 1,
        commits: vec![
            CommitEntry {
                oid: ancestor.clone(),
                gen_number: 0,
                parents: vec![],
            },
            CommitEntry {
                oid: tip.clone(),
                gen_number: 1,
                parents: vec![ancestor.clone()],
            },
        ],
    };
    let manifest = manifest_with_refs(&[("refs/heads/main", &tip)]);
    let wants = vec![FetchWant::new(&ancestor, "refs/heads/main")];
    let policy = FetchAdmissionPolicy {
        allow_any_sha_in_want: false,
        allow_tip_sha_in_want: true,
        allow_reachable_sha_in_want: true,
        transfer_hide_refs: Vec::new(),
    };

    let result = validate_fetch_wants_with_manifest(&wants, &manifest, Some(&summary), &policy);

    assert!(result[0].1.is_ok());
}

#[test]
fn unreachable_sha_is_rejected_when_reachable_policy_is_required() {
    let tip = "a".repeat(40);
    let unknown = "f".repeat(40);
    let summary = CommitGraphSummary {
        generation: 1,
        commits: vec![CommitEntry {
            oid: tip.clone(),
            gen_number: 0,
            parents: vec![],
        }],
    };
    let manifest = manifest_with_refs(&[("refs/heads/main", &tip)]);
    let wants = vec![FetchWant::new(&unknown, "refs/heads/feature")];
    let policy = FetchAdmissionPolicy {
        allow_any_sha_in_want: false,
        allow_tip_sha_in_want: true,
        allow_reachable_sha_in_want: true,
        transfer_hide_refs: Vec::new(),
    };

    let result = validate_fetch_wants_with_manifest(&wants, &manifest, Some(&summary), &policy);

    assert_eq!(
        result[0].1,
        Err(FetchAdmissionReject::NotReachable { sha: unknown })
    );
}

#[test]
fn hidden_ref_target_is_rejected_before_allow_any_policy() {
    let hidden = "b".repeat(40);
    let manifest = manifest_with_refs(&[("refs/heads/secret", &hidden)]);
    let wants = vec![FetchWant::new(&hidden, "refs/heads/secret")];
    let policy = FetchAdmissionPolicy {
        allow_any_sha_in_want: true,
        allow_tip_sha_in_want: true,
        allow_reachable_sha_in_want: true,
        transfer_hide_refs: vec!["refs/heads/secret".to_owned()],
    };

    let result = validate_fetch_wants_with_manifest(&wants, &manifest, None, &policy);

    assert_eq!(
        result[0].1,
        Err(FetchAdmissionReject::NotAllowed {
            sha: hidden,
            reason: "hidden-ref target".to_owned()
        })
    );
}

#[test]
fn hidden_refs_are_removed_from_reachable_set() {
    let hidden_ancestor = "a".repeat(40);
    let hidden_tip = "b".repeat(40);
    let visible_tip = "c".repeat(40);
    let summary = CommitGraphSummary {
        generation: 1,
        commits: vec![
            CommitEntry {
                oid: hidden_ancestor.clone(),
                gen_number: 0,
                parents: vec![],
            },
            CommitEntry {
                oid: hidden_tip.clone(),
                gen_number: 1,
                parents: vec![hidden_ancestor.clone()],
            },
            CommitEntry {
                oid: visible_tip.clone(),
                gen_number: 1,
                parents: vec![],
            },
        ],
    };
    let manifest = manifest_with_refs(&[
        ("refs/heads/main", &visible_tip),
        ("refs/heads/secret", &hidden_tip),
    ]);
    let wants = vec![FetchWant::new(&hidden_ancestor, "refs/heads/main")];
    let policy = FetchAdmissionPolicy {
        allow_any_sha_in_want: false,
        allow_tip_sha_in_want: false,
        allow_reachable_sha_in_want: true,
        transfer_hide_refs: vec!["refs/heads/secret".to_owned()],
    };

    let result = validate_fetch_wants_with_manifest(&wants, &manifest, Some(&summary), &policy);

    assert_eq!(
        result[0].1,
        Err(FetchAdmissionReject::NotReachable {
            sha: hidden_ancestor
        })
    );
}
