use super::*;
use apache_avro::types::Value as Avro;
use serde_json::json;

#[test]
fn identity_pruning_binds_spec_and_source_ids_and_retains_unknowns() {
    let specs = [
        json!({"spec-id":1,"fields":[{"source-id":3,"field-id":1000,"transform":"identity"}]}),
        json!({"spec-id":2,"fields":[{"source-id":3,"field-id":1000,"transform":"bucket[8]"}]}),
    ];
    let filter = Filter {
        id: 3,
        kind: Kind::Long,
        test: Predicate::Compare(Comparison::Eq, Literal::Integer(17)),
    };
    for (spec_id, value, keep) in [
        (1, PartitionValue::Int(16), false),
        (1, PartitionValue::Long(17), true),
        (1, PartitionValue::Null, false),
        (2, PartitionValue::Int(1), true),
        (0, PartitionValue::Long(0), true),
    ] {
        let partition = Partition {
            spec_id,
            values: [(1000, value)].into(),
        };
        assert_eq!(filter.partition(&specs, &partition), keep);
    }
}

#[test]
fn comparisons_keep_boundary_values_and_unknown_bounds() {
    for (op, below, equal, above) in [
        (Comparison::Eq, false, true, false),
        (Comparison::Ne, true, false, true),
        (Comparison::Lt, true, false, false),
        (Comparison::Le, true, true, false),
        (Comparison::Gt, false, false, true),
        (Comparison::Ge, false, true, true),
    ] {
        let filter = Filter {
            id: 1,
            kind: Kind::Long,
            test: Predicate::Compare(op, Literal::Integer(0)),
        };
        let possible = |lo, hi| filter.possible(&Literal::Integer(lo), &Literal::Integer(hi));
        assert_eq!(possible(i64::MIN, -1), below);
        assert_eq!(possible(0, 0), equal);
        assert_eq!(possible(1, i64::MAX), above);
        assert!(possible(-1, 1));
        assert!(possible(1, -1));
    }
}

fn summary(lo: &[u8], hi: &[u8]) -> Summary {
    Summary::from(&Avro::Record(vec![
        ("contains_null".into(), Avro::Boolean(false)),
        (
            "lower_bound".into(),
            Avro::Union(1, Box::new(Avro::Bytes(lo.to_vec()))),
        ),
        ("upper_bound".into(), Avro::Bytes(hi.to_vec())),
    ]))
}

#[test]
fn manifest_bounds_follow_the_historical_spec_and_preserve_unknowns() {
    let specs = [json!({"spec-id":7,"fields":[
        {"source-id":3,"field-id":1004,"transform":"bucket[8]"},
        {"source-id":3,"field-id":1005,"transform":"identity"}
    ]})];
    let pred = Predicate::In(vec![Literal::Integer(-7), Literal::Integer(42)]);
    let filter = Filter::bind(3, &json!("long"), &pred).unwrap();
    let range = |lo: i32, hi: i32| summary(&lo.to_le_bytes(), &hi.to_le_bytes());
    let keep = |spec, bounds| filter.manifest(&specs, spec, &[range(0, 1), bounds]);
    assert!(!keep(7, range(-6, 41)));
    assert!(keep(7, range(-7, 41)));
    assert!(keep(7, range(2, 42)));
    assert!(keep(7, range(41, -6)));
    assert!(keep(7, summary(&[1], &[3])));
    assert!(keep(7, Summary::from(&Avro::Null)));
    assert!(keep(8, range(-6, 41)));
    assert!(filter.manifest(&specs, 7, &[range(0, 1)]));
}

#[test]
fn manifest_null_string_and_boolean_bounds_are_typed() {
    let specs = [json!({"spec-id":0,"fields":[
        {"source-id":1,"field-id":1000,"transform":"identity"}
    ]})];
    let keep = |typ: &str, pred, summary| {
        Filter::bind(1, &json!(typ), &pred)
            .unwrap()
            .manifest(&specs, 0, &[summary])
    };
    let eq = |v| Predicate::Compare(Comparison::Eq, v);
    assert!(!keep(
        "string",
        Predicate::IsNull(true),
        summary(b"a", b"c")
    ));
    assert!(keep(
        "string",
        Predicate::IsNull(true),
        Summary::from(&Avro::Record(vec![]))
    ));
    assert!(!keep(
        "string",
        eq(Literal::String("z".into())),
        summary(b"a", b"c")
    ));
    assert!(keep(
        "string",
        eq(Literal::String("z".into())),
        summary(b"a", &[255])
    ));
    assert!(!keep(
        "boolean",
        eq(Literal::Boolean(false)),
        summary(&[1], &[1])
    ));
    assert!(keep(
        "boolean",
        eq(Literal::Boolean(true)),
        summary(&[0], &[2])
    ));
}
