use std::collections::BTreeSet;

use super::*;

fn pointer(transaction_id: &str) -> CapsulePointer {
    CapsulePointer::new(
        "3".repeat(64),
        2,
        1,
        1,
        "5".repeat(64),
        0,
        vec![transaction_id.to_owned()],
        "4".repeat(64),
    )
    .unwrap()
}

#[test]
fn committed_transaction_snapshot_selects_prepared_state_atomically() {
    let head = CapsuleRefHead::from_root("refs/heads/main", "9".repeat(64), None, None).unwrap();
    let transaction_id = "1".repeat(64);
    let state = head
        .successor_state(
            &BTreeSet::new(),
            Some("2".repeat(40)),
            None,
            transaction_id.clone(),
            vec![pointer(&transaction_id)],
        )
        .unwrap();
    let prepared = head
        .prepare(
            head.visible(&BTreeSet::new()).clone(),
            "5".repeat(64),
            state,
        )
        .unwrap();
    let expected = "2".repeat(40);

    assert_eq!(prepared.visible(&BTreeSet::new()).oid(), None);
    assert_eq!(
        prepared.visible(&BTreeSet::from(["5".repeat(64)])).oid(),
        Some(expected.as_str())
    );
}

#[test]
fn ref_head_round_trips_canonically() {
    let head = CapsuleRefHead::from_root(
        "refs/tags/v1",
        "9".repeat(64),
        Some("2".repeat(40)),
        Some("3".repeat(40)),
    )
    .unwrap();

    assert_eq!(
        CapsuleRefHead::decode(&head.encode().unwrap()).unwrap(),
        head
    );
}

#[test]
fn committed_and_prepared_heads_reject_inconsistent_capsule_counts() {
    for prepared in [false, true] {
        for count in [0, 2, u32::MAX] {
            let head =
                CapsuleRefHead::from_root("refs/heads/main", "9".repeat(64), None, None).unwrap();
            let transaction_id = "1".repeat(64);
            let mut state = head
                .successor_state(
                    &BTreeSet::new(),
                    Some("2".repeat(40)),
                    None,
                    transaction_id.clone(),
                    vec![pointer(&transaction_id)],
                )
                .unwrap();
            let mut pointer = serde_json::to_value(&state.frontier[0]).unwrap();
            pointer["capsule_count"] = count.into();
            state.frontier[0] = serde_json::from_value(pointer).unwrap();
            let mut malformed = head.clone();
            let built = if prepared {
                malformed.prepared = Some(CapsulePreparedRefState {
                    activation_id: "5".repeat(64),
                    state: state.clone(),
                });
                head.prepare(head.committed.clone(), "5".repeat(64), state)
            } else {
                malformed.committed = state.clone();
                head.commit(state)
            };
            let bytes = serde_json::to_vec(&malformed).unwrap();
            let decoded = CapsuleRefHead::decode(&bytes);

            assert!(
                matches!(built, Err(MetadataError::CapsuleContract { reason, .. })
                    if reason.contains("root capsule run descriptor is invalid")),
                "builder admitted capsule count {count} (prepared={prepared})"
            );
            assert!(
                matches!(decoded, Err(MetadataError::CorruptObject { reason, .. })
                    if reason.contains("root capsule run descriptor is invalid")),
                "decoder admitted capsule count {count} (prepared={prepared})"
            );
        }
    }
}

#[test]
fn ref_name_object_key_is_reversible() {
    let name = "refs/heads/agents/a";
    assert_eq!(
        capsule_ref_name_from_key(&capsule_ref_name_key(name)).unwrap(),
        name
    );
}
