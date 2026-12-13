use super::*;

fn snapshot(id: i64, parent: Option<i64>) -> Snapshot {
    serde_json::from_value(serde_json::json!({
        "snapshot-id":id,"sequence-number":id,"parent-snapshot-id":parent,
        "manifest-list":"list","timestamp-ms":1,"summary":{"operation":"delete"},
        "first-row-id":0,"added-rows":0
    }))
    .unwrap()
}

fn state(first: u64, positions: &[u64]) -> State {
    let data = Data {
        first: Some(first),
        sequence: 1,
        rows: Arc::default(),
        count: 4,
        deleted: Arc::new(positions.iter().copied().collect()),
    };
    State {
        lineage: true,
        files: BTreeMap::from([("data".to_owned(), data)]),
        weight: 0,
    }
}

#[test]
fn sibling_snapshots_use_their_shared_parent_until_both_are_checked() {
    let root = snapshot(1, None);
    let a = snapshot(2, Some(1));
    let b = snapshot(3, Some(1));
    let mut history = History::new(&[&b, &root, &a]).unwrap();
    history.compare(&root, state(3, &[2])).unwrap();
    history.compare(&a, state(3, &[1, 2])).unwrap();
    history.compare(&b, state(3, &[2, 3])).unwrap();
    assert!(history.parents.is_empty());
    assert_eq!(history.weight, 0);
}

#[test]
fn retained_files_cannot_be_reassigned_and_expired_parents_are_not_siblings() {
    let root = snapshot(1, None);
    let child = snapshot(3, Some(1));
    let mut history = History::new(&[&root, &child]).unwrap();
    history.compare(&root, state(10, &[])).unwrap();
    assert!(history.compare(&child, state(11, &[])).is_err());
    assert!(History::new(&[&root, &snapshot(3, Some(3))]).is_err());
    let mut expired = History::new(&[&child]).unwrap();
    expired.compare(&child, state(11, &[])).unwrap();
}

#[test]
fn rewrite_comparison_matches_explicit_sets_with_holes_and_overrides() {
    let physical = |first: u64, positions: u64, stored: bool| {
        let mut rows = Rows::default();
        let mut ids = std::collections::BTreeSet::new();
        for pos in 0..4 {
            if positions & (1 << pos) != 0 {
                Arc::make_mut(&mut rows.matches).insert(pos);
            } else if stored {
                let id = 3 - pos;
                rows.record(pos, Some(id), None).unwrap();
                ids.insert(id);
            } else {
                ids.insert(first + pos);
            }
        }
        (
            Data {
                rows: Arc::new(rows),
                first: Some(first),
                sequence: 1,
                count: 4,
                deleted: Mask::default(),
            },
            ids,
        )
    };
    for a in 0..16 {
        for b in 0..16 {
            for (base, stored) in [(0, false), (1, false), (4, true), (1 << 40, true)] {
                let (old, old_ids) = physical(0, a, false);
                let (new, new_ids) = physical(base, b, stored);
                assert_eq!(
                    verify_rewrite(vec![old], vec![new], true).is_ok(),
                    old_ids == new_ids,
                    "mask {a} to {b}, base {base}, stored {stored}"
                );
            }
        }
    }
}

#[test]
fn rewrite_follows_sequences_across_masked_rows_and_independent_nulls() {
    // The snapshot mask is already known when reading explicit IDs.
    // IDs [10, 11, 8, 7] last updated at [5, 2, 5, 3].
    for deleted in 0..4 {
        let mut parent = Rows::default();
        Arc::make_mut(&mut parent.deleted).insert(deleted);
        parent.record(1, None, Some(2)).unwrap();
        parent.record(2, Some(8), None).unwrap();
        parent.record(3, Some(7), Some(3)).unwrap();
        let old = Data {
            deleted: parent.deleted.clone(),
            rows: Arc::new(parent),
            first: Some(10),
            sequence: 5,
            count: 4,
        };
        for changed in 0..4 {
            let mut rewritten = Rows::default();
            for (i, (id, seq)) in [(10, 5), (11, 2), (8, 5), (7, 3)].into_iter().enumerate() {
                let index = i as u64;
                if index != deleted {
                    let pos = index - u64::from(index > deleted);
                    rewritten
                        .record(pos, Some(id), Some(if index == changed { 4 } else { seq }))
                        .unwrap();
                }
            }
            let new = Data {
                rows: Arc::new(rewritten),
                first: Some(14),
                count: 3,
                sequence: 9,
                deleted: Mask::default(),
            };
            assert_eq!(
                verify_rewrite(vec![old.clone()], vec![new], true).is_ok(),
                deleted == changed
            );
        }
    }
}

#[tokio::test]
async fn avro_position_deletes_project_field_ids_and_ignore_deleted_row_payloads() {
    use super::super::{lineage::Rows, physical};
    use apache_avro::{Schema, Writer, types::Value};
    use crab_storage::Store;
    use object_store::{memory::InMemory, path::Path};
    let schema = Schema::parse_str(
        r#"{"type":"record","name":"entry","fields":[
            {"name":"offset","type":"long","field-id":2147483545},
            {"name":"target","type":"string","field-id":2147483546},
            {"name":"row","field-id":2147483544,"type":{"type":"record","name":"data","fields":[]}}
        ]}"#,
    )
    .unwrap();
    let mut writer = Writer::new(&schema, Vec::new());
    for (name, pos) in [("a", 1), ("a", 9), ("b", 0)] {
        writer
            .append(Value::Record(vec![
                ("offset".into(), Value::Long(pos)),
                ("target".into(), Value::String(name.into())),
                ("row".into(), Value::Record(Vec::new())),
            ]))
            .unwrap();
    }
    let bytes = writer.into_inner().unwrap();
    let store = Store::new(Arc::new(InMemory::new()));
    let path = Path::from("positions.avro");
    let claim = physical::Claim {
        format: physical::Format::Avro,
        rows: 3,
        size: bytes.len() as u64,
        file_sequence: 1,
        content: 1,
    };
    store.put(&path, bytes.into()).await.unwrap();
    let rows = physical::verify(
        &store,
        &super::super::source::Source::new(&store, path.clone(), claim.size),
        path.as_ref(),
        claim,
        0,
        Rows::default(),
        Default::default(),
    )
    .await
    .unwrap();
    assert_eq!(rows.positions.files["a"].iter().collect::<Vec<_>>(), [1, 9]);
    assert_eq!(rows.positions.files["b"].iter().collect::<Vec<_>>(), [0]);
}

#[test]
fn positions_require_sorted_targets_and_nonnegative_offsets() {
    let mut positions = Positions::default();
    positions.add("a", 10).unwrap();
    positions.add("b", 2).unwrap();
    assert!(positions.add("a", 11).is_err());
    assert!(positions.add("b", 1).is_err());
    assert!(positions.add("c", -1).is_err());
}
