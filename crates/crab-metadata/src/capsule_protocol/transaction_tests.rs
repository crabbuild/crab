use super::*;

#[test]
fn transaction_reuses_canonical_git_ref_validation() {
    let error = CapsuleTransaction::new(
        &"1".repeat(64),
        vec![CapsuleRefEdit::new(
            "refs/heads/main.lock",
            None,
            Some("2".repeat(40)),
            None,
        )],
    )
    .expect_err("Git-reserved ref suffix must fail");

    assert!(matches!(
        error,
        MetadataError::CapsuleContract {
            record: "transaction",
            ..
        }
    ));
}

#[test]
fn unplanned_repeated_edits_have_distinct_transaction_identities() {
    let edit = CapsuleRefEdit::new("refs/tags/v1", None, Some("2".repeat(40)), None);

    let first = CapsuleTransaction::new(&"1".repeat(64), vec![edit.clone()]).unwrap();
    let second = CapsuleTransaction::new(&"1".repeat(64), vec![edit]).unwrap();

    assert_ne!(first.publication_id(), second.publication_id());
    assert_ne!(first.id().unwrap(), second.id().unwrap());
}

#[test]
fn planned_retries_have_the_same_transaction_identity() {
    let plan_id = "3".repeat(64);
    let edit = CapsuleRefEdit::new("refs/heads/main", None, Some("2".repeat(40)), None);

    let first =
        CapsuleTransaction::for_plan(&"1".repeat(64), &plan_id, vec![edit.clone()]).unwrap();
    let second = CapsuleTransaction::for_plan(&"1".repeat(64), &plan_id, vec![edit]).unwrap();

    assert_eq!(first.publication_id(), plan_id);
    assert_eq!(first.id().unwrap(), second.id().unwrap());
}

#[test]
fn reserved_attempts_have_distinct_transactions_under_the_same_plan() {
    let root = "1".repeat(64);
    let plan = "3".repeat(64);
    let edit = CapsuleRefEdit::new("refs/heads/main", None, Some("2".repeat(40)), None);
    let first = CapsuleTransaction::for_plan_attempt(&root, &plan, vec![edit.clone()]).unwrap();
    let second = CapsuleTransaction::for_plan_attempt(&root, &plan, vec![edit.clone()]).unwrap();
    let unattributed = CapsuleTransaction::for_plan(&root, &plan, vec![edit]).unwrap();

    assert_eq!(first.plan_id(), second.plan_id());
    assert_eq!(first.plan_id(), unattributed.plan_id());
    assert_ne!(first.id().unwrap(), second.id().unwrap());
    assert_ne!(first.id().unwrap(), unattributed.id().unwrap());
    assert_eq!(
        CapsuleTransaction::decode(&first.encode().unwrap()).unwrap(),
        first
    );
}

#[test]
fn protected_source_retries_bind_candidate_and_source_base() {
    let candidate = "3".repeat(64);
    let edit = CapsuleRefEdit::new("refs/heads/main", None, Some("2".repeat(40)), None);
    let first =
        CapsuleTransaction::for_protected_source(&"1".repeat(64), &candidate, vec![edit.clone()])
            .unwrap();
    let second =
        CapsuleTransaction::for_protected_source(&"1".repeat(64), &candidate, vec![edit.clone()])
            .unwrap();
    let different_base =
        CapsuleTransaction::for_protected_source(&"4".repeat(64), &candidate, vec![edit]).unwrap();

    assert_eq!(first.id().unwrap(), second.id().unwrap());
    assert_ne!(first.id().unwrap(), different_base.id().unwrap());
    assert!(first.plan_id().is_none());
}
