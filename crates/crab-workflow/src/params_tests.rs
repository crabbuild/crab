use super::*;

#[test]
fn yaml_parser_flattens_nested_maps_and_arrays() {
    let map = parse_yaml("model:\n  lr: 0.01\nwidths: [64, 128]\n").unwrap();

    assert_eq!(map.get("model.lr"), Some(&Scalar::Float(0.01)));
    assert_eq!(map.get("widths.0"), Some(&Scalar::Int(64)));
    assert_eq!(map.get("widths.1"), Some(&Scalar::Int(128)));
}

#[test]
fn dispatch_uses_extension_contract() {
    assert!(parse(b"a: 1", Path::new("params.yaml")).is_ok());
    assert!(parse(br#"{"a": 1}"#, Path::new("params.json")).is_ok());
    assert!(parse(b"a = 1", Path::new("params.toml")).is_ok());
    assert!(parse(b"a = 1", Path::new("params.py")).is_ok());

    let err = parse(b"", Path::new("params.txt")).unwrap_err();
    assert!(matches!(err, WorkflowError::ParamsInvalid { .. }));
}

#[test]
fn python_parser_reads_literal_assignments_without_executing_code() {
    let map = parse_python(
        r#"
import os

lr = 0.01
enabled = True
name = 'resnet'
widths = [64, 128]
optim = dict(kind="adam", weight_decay=0.001)
dynamic = os.getenv("DYNAMIC")

class TrainConfig:
    EPOCHS = 70

    def __init__(self):
        self.layers = 9
        self.sum = 1 + 2
"#,
    )
    .unwrap();

    assert_eq!(map.get("lr"), Some(&Scalar::Float(0.01)));
    assert_eq!(map.get("enabled"), Some(&Scalar::Bool(true)));
    assert_eq!(map.get("name"), Some(&Scalar::String("resnet".into())));
    assert_eq!(map.get("widths.0"), Some(&Scalar::Int(64)));
    assert_eq!(map.get("optim.kind"), Some(&Scalar::String("adam".into())));
    assert_eq!(map.get("TrainConfig.EPOCHS"), Some(&Scalar::Int(70)));
    assert_eq!(map.get("TrainConfig.layers"), Some(&Scalar::Int(9)));
    assert!(!map.contains_key("dynamic"));
    assert!(!map.contains_key("TrainConfig.sum"));
}

#[test]
fn parser_rejects_non_finite_floats() {
    let err = parse_yaml("x: .nan\n").unwrap_err();

    assert!(matches!(err, WorkflowError::ParamsInvalid { .. }));
}

proptest::proptest! {
    #[test]
    fn json_round_trip_preserves_flat_scalar_maps(map in arb_scalar_map()) {
        let text = to_json(&map);
        let parsed = parse_json(&text).expect("parse json");
        assert_eq!(parsed, map);
    }
}

fn arb_scalar_map() -> impl proptest::strategy::Strategy<Value = ScalarMap> {
    use proptest::prelude::*;

    let key = "[a-z][a-z0-9_]{0,7}";
    let scalar = prop_oneof![
        any::<bool>().prop_map(Scalar::Bool),
        any::<i32>().prop_map(|i| Scalar::Int(i64::from(i))),
        (-10_000i32..10_000i32).prop_map(|n| Scalar::Float(f64::from(n) / 10_000.0)),
        "[a-z0-9 _-]{0,16}".prop_map(Scalar::String),
        Just(Scalar::Null),
    ];

    proptest::collection::btree_map(key, scalar, 0..8)
}

fn to_json(map: &ScalarMap) -> String {
    let mut root = serde_json::Map::new();
    for (key, value) in map {
        root.insert(key.clone(), scalar_to_json(value));
    }
    serde_json::to_string(&serde_json::Value::Object(root)).expect("json serialize")
}

fn scalar_to_json(scalar: &Scalar) -> serde_json::Value {
    match scalar {
        Scalar::Null => serde_json::Value::Null,
        Scalar::Bool(value) => serde_json::Value::Bool(*value),
        Scalar::Int(value) => serde_json::Value::Number((*value).into()),
        Scalar::Float(value) => serde_json::Number::from_f64(*value)
            .map(serde_json::Value::Number)
            .expect("finite float"),
        Scalar::String(value) => serde_json::Value::String(value.clone()),
    }
}
