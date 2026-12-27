use std::{collections::HashMap, sync::Arc};

use super::*;
use arrow_schema::{DataType, Field, Fields, Schema, TimeUnit};

const CARD: &str = r#"
- name: text
  dtype: string
- name: label
  dtype:
    class_label:
      names:
        '0': neg
        '1': pos
- name: tokens
  list: string
- name: embedding
  list: float32
  length: 4
- name: answers
  sequence:
  - name: text
    dtype: string
  - name: answer_start
    dtype: int32
- name: meta
  struct:
  - name: created
    dtype: timestamp[us, tz=UTC]
  - name: price
    dtype: decimal128(10, 2)
- name: image
  dtype: image
- name: audio
  dtype:
    audio:
      sampling_rate: 16000
"#;

fn value(name: &str) -> Feature {
    match Dtype::parse(name) {
        Ok(dtype) => Feature::Value(dtype),
        Err(error) => panic!("{name}: {error}"),
    }
}

fn card() -> Features {
    let yaml: serde_yaml::Value = serde_yaml::from_str(CARD).expect("card YAML");
    Features::from_yaml(&yaml).expect("card features")
}

fn expected() -> Features {
    Features(vec![
        ("text".into(), value("string")),
        (
            "label".into(),
            Feature::ClassLabel(vec!["neg".into(), "pos".into()]),
        ),
        (
            "tokens".into(),
            Feature::List(Box::new(value("string")), None),
        ),
        (
            "embedding".into(),
            Feature::List(Box::new(value("float32")), Some(4)),
        ),
        (
            "answers".into(),
            Feature::Sequence(
                Box::new(Feature::Struct(vec![
                    ("text".into(), value("string")),
                    ("answer_start".into(), value("int32")),
                ])),
                None,
            ),
        ),
        (
            "meta".into(),
            Feature::Struct(vec![
                ("created".into(), value("timestamp[us, tz=UTC]")),
                ("price".into(), value("decimal128(10, 2)")),
            ]),
        ),
        ("image".into(), Feature::Image),
        ("audio".into(), Feature::Audio(Some(16_000))),
    ])
}

fn item(data_type: DataType) -> Arc<Field> {
    Arc::new(Field::new_list_field(data_type, true))
}

#[test]
fn card_yaml_parses_every_feature_kind() {
    assert_eq!(card(), expected());
}

#[test]
fn card_yaml_round_trips_through_to_yaml() {
    let yaml: serde_yaml::Value = serde_yaml::from_str(CARD).expect("card YAML");
    assert_eq!(expected().to_yaml(), yaml);
}

#[test]
fn arrow_schema_matches_datasets_types() {
    let asset = DataType::Struct(Fields::from(vec![
        Field::new("bytes", DataType::Binary, true),
        Field::new("path", DataType::Utf8, true),
    ]));
    let fields = vec![
        Field::new("text", DataType::Utf8, true),
        Field::new("label", DataType::Int64, true),
        Field::new("tokens", DataType::List(item(DataType::Utf8)), true),
        Field::new(
            "embedding",
            DataType::FixedSizeList(item(DataType::Float32), 4),
            true,
        ),
        // A sequence of structs is stored as a struct of lists.
        Field::new(
            "answers",
            DataType::Struct(Fields::from(vec![
                Field::new("text", DataType::List(item(DataType::Utf8)), true),
                Field::new("answer_start", DataType::List(item(DataType::Int32)), true),
            ])),
            true,
        ),
        Field::new(
            "meta",
            DataType::Struct(Fields::from(vec![
                Field::new(
                    "created",
                    DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into())),
                    true,
                ),
                Field::new("price", DataType::Decimal128(10, 2), true),
            ])),
            true,
        ),
        Field::new("image", asset.clone(), true),
        Field::new("audio", asset, true),
    ];
    assert_eq!(card().to_arrow().fields(), &Fields::from(fields));
}

#[test]
fn arrow_metadata_matches_python_json_dumps() {
    let features = Features(vec![
        ("caf\u{e9}".into(), value("string")),
        (
            "label".into(),
            Feature::ClassLabel(vec!["neg".into(), "pos".into()]),
        ),
    ]);
    let expected = r#"{"info": {"features": {"caf\u00e9": {"dtype": "string", "_type": "Value"}, "label": {"names": ["neg", "pos"], "_type": "ClassLabel"}}}}"#;
    assert_eq!(
        features
            .to_arrow()
            .metadata()
            .get("huggingface")
            .map(String::as_str),
        Some(expected)
    );
}

#[test]
fn arrow_round_trip_keeps_declared_features() {
    let features = card();
    assert_eq!(
        Features::from_arrow(&features.to_arrow()).ok(),
        Some(features)
    );
}

#[test]
fn arrow_without_metadata_infers_features() {
    let schema = Schema::new(vec![
        Field::new("id", DataType::Int32, true),
        Field::new(
            "vector",
            DataType::FixedSizeList(item(DataType::Float64), 2),
            true,
        ),
        Field::new(
            "tags",
            DataType::Dictionary(Box::new(DataType::Int32), Box::new(DataType::Utf8)),
            true,
        ),
    ]);
    let expected = Features(vec![
        ("id".into(), value("int32")),
        (
            "vector".into(),
            Feature::List(Box::new(value("float64")), Some(2)),
        ),
        ("tags".into(), value("string")),
    ]);
    assert_eq!(Features::from_arrow(&schema).ok(), Some(expected));
}

#[test]
fn arrow_metadata_that_disagrees_with_a_column_is_ignored() {
    // The declared ClassLabel needs int64; the file stores int32.
    let metadata = card().to_arrow().metadata().clone();
    let schema =
        Schema::new_with_metadata(vec![Field::new("label", DataType::Int32, true)], metadata);
    assert_eq!(
        Features::from_arrow(&schema).ok(),
        Some(Features(vec![("label".into(), value("int32"))]))
    );
}

#[test]
fn viewer_json_uses_datasets_to_dict_shape() {
    let features = Features(vec![
        (
            "tokens".into(),
            Feature::List(Box::new(value("string")), Some(3)),
        ),
        ("image".into(), Feature::Image),
    ]);
    assert_eq!(
        features.to_json(),
        r#"{"tokens": {"feature": {"dtype": "string", "_type": "Value"}, "length": 3, "_type": "List"}, "image": {"_type": "Image"}}"#
    );
}

#[test]
fn viewer_json_round_trip_preserves_column_order() {
    let features = card();
    let order = |features: &Features| {
        features
            .0
            .iter()
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>()
    };
    let parsed = Features::from_json(&features.to_json()).expect("viewer JSON");
    assert_eq!((order(&parsed), parsed), (order(&features), features));
}

#[test]
fn legacy_json_with_spelled_out_defaults_is_accepted() {
    let legacy = r#"{
        "text": {"dtype": "string", "id": null, "_type": "Value"},
        "label": {"num_classes": 2, "names": ["neg", "pos"], "names_file": null, "id": null, "_type": "ClassLabel"},
        "tokens": {"feature": {"dtype": "string", "id": null, "_type": "Value"}, "length": -1, "id": null, "_type": "Sequence"},
        "image": {"decode": true, "id": null, "_type": "Image"},
        "audio": {"sampling_rate": 16000, "mono": true, "decode": true, "id": null, "_type": "Audio"}
    }"#;
    let expected = Features(vec![
        ("text".into(), value("string")),
        (
            "label".into(),
            Feature::ClassLabel(vec!["neg".into(), "pos".into()]),
        ),
        (
            "tokens".into(),
            Feature::Sequence(Box::new(value("string")), None),
        ),
        ("image".into(), Feature::Image),
        ("audio".into(), Feature::Audio(Some(16_000))),
    ]);
    assert_eq!(Features::from_json(legacy).ok(), Some(expected));
}

#[test]
fn dtype_names_are_canonical() {
    let names = [
        ("float", "float32"),
        ("double", "float64"),
        (
            "timestamp[ns,tz=America/New_York]",
            "timestamp[ns, tz=America/New_York]",
        ),
        ("decimal256(40,-2)", "decimal256(40, -2)"),
        ("time32[ms]", "time32[ms]"),
        ("duration[s]", "duration[s]"),
    ];
    for (input, canonical) in names {
        assert_eq!(
            Dtype::parse(input).map(|dtype| dtype.name).ok().as_deref(),
            Some(canonical),
            "{input}"
        );
    }
}

#[test]
fn unsupported_declarations_are_rejected_by_name() {
    let cases = [
        ("[{name: a, dtype: strng}]", "`strng`"),
        ("[{name: a, dtype: video}]", "`video`"),
        ("[{name: a, dtype: {image: {decode: false}}}]", "`decode`"),
        (
            "[{name: a, dtype: {class_label: {names: {'0': x, '2': y}}}}]",
            "every id",
        ),
        (
            "[{name: a, dtype: {class_label: {names: [x, x]}}}]",
            "unique",
        ),
        ("[{name: a, dtype: int8}, {name: a, dtype: int8}]", "unique"),
        ("[{name: a, dtype: 'time32[us]'}]", "`time32[us]`"),
        ("[{name: a, list: int8, length: -2}]", "length"),
    ];
    for (card, message) in cases {
        let yaml: Value = serde_yaml::from_str(card).expect("card YAML");
        let error = Features::from_yaml(&yaml)
            .err()
            .map(|error| error.to_string());
        assert!(
            error
                .as_deref()
                .is_some_and(|error| error.contains(message)),
            "{card}: {error:?}"
        );
    }
}

#[test]
fn large_list_arrow_columns_are_rejected() {
    let schema = Schema::new_with_metadata(
        vec![Field::new(
            "a",
            DataType::LargeList(item(DataType::Int8)),
            true,
        )],
        HashMap::new(),
    );
    assert!(matches!(
        Features::from_arrow(&schema),
        Err(FeatureError::Dtype(_))
    ));
}
