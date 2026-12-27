use serde_json::{Value, json};

use super::*;

fn features(json: &str) -> Features {
    Features::from_json(json).unwrap()
}

fn render(subsets: &[Subset<'_>]) -> Value {
    document(&Dataset {
        address: "team/data",
        name: "data",
        url: "https://hub.example/datasets/team/data",
        files: "https://hub.example/datasets/team/data/tree/refs%2Fconvert%2Fparquet",
        subsets,
    })
}

/// The feature `RecordSet` of the first Configuration.
fn fields(document: &Value) -> &Vec<Value> {
    document["recordSet"][1]["field"].as_array().unwrap()
}

#[test]
fn each_configuration_has_a_file_set_a_split_record_set_and_a_field_per_column() {
    let subsets = [
        Subset {
            name: "default",
            splits: vec!["train", "test"],
            features: features(
                r#"{"id": {"dtype": "int64", "_type": "Value"}, "text": {"dtype": "string", "_type": "Value"}}"#,
            ),
        },
        Subset {
            name: "extra",
            splits: vec!["train"],
            features: features(r#"{"label": {"names": ["a", "b"], "_type": "ClassLabel"}}"#),
        },
    ];
    let document = render(&subsets);
    let ids = |key: &str| -> Vec<String> {
        document[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["@id"].as_str().unwrap().to_owned())
            .collect()
    };
    let field_types: Vec<(&str, &str)> = fields(&document)
        .iter()
        .map(|field| {
            (
                field["@id"].as_str().unwrap(),
                field["dataType"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        (
            ids("distribution"),
            ids("recordSet"),
            field_types,
            &document["recordSet"][0]["data"],
            &document["recordSet"][3]["field"][1]["dataType"],
        ),
        (
            vec![
                "repo".to_owned(),
                "parquet-files-for-config-default".to_owned(),
                "parquet-files-for-config-extra".to_owned(),
            ],
            vec![
                "default_splits".to_owned(),
                "default".to_owned(),
                "extra_splits".to_owned(),
                "extra".to_owned(),
            ],
            vec![
                ("default/split", "sc:Text"),
                ("default/id", "cr:Int64"),
                ("default/text", "sc:Text"),
            ],
            &json!([
                {"default_splits/split_name": "train"},
                {"default_splits/split_name": "test"},
            ]),
            &json!("sc:Integer"),
        )
    );
}

#[test]
fn split_field_extracts_the_split_from_the_conversion_path() {
    let subsets = [Subset {
        name: "a.b",
        splits: vec!["train", "x+y"],
        features: features(r#"{"id": {"dtype": "int64", "_type": "Value"}}"#),
    }];
    let document = render(&subsets);
    assert_eq!(
        fields(&document)[0]["source"],
        json!({
            "fileSet": {"@id": "parquet-files-for-config-a.b"},
            "extract": {"fileProperty": "fullpath"},
            "transform": {"regex": r"a\.b/(?:partial-)?(train|x\+y)/.+parquet$"},
        })
    );
}

#[test]
fn nested_fields_carry_json_paths_and_lists_carry_their_shape() {
    let subsets = [Subset {
        name: "default",
        splits: vec!["train"],
        features: features(
            r#"{"meta": {"a b": {"dtype": "bool", "_type": "Value"}, "pic": {"_type": "Image"}},
                "grid": {"feature": {"feature": {"dtype": "float32", "_type": "Value"}, "length": 3, "_type": "List"}, "_type": "List"}}"#,
        ),
    }];
    let document = render(&subsets);
    let fields = fields(&document);
    assert_eq!(
        (&fields[1], &fields[2]),
        (
            &json!({
                "@type": "cr:Field",
                "@id": "default/meta",
                "subField": [
                    {
                        "@type": "cr:Field",
                        "@id": "default/meta/a_b",
                        "dataType": "sc:Boolean",
                        "source": {
                            "fileSet": {"@id": "parquet-files-for-config-default"},
                            "extract": {"column": "meta"},
                            "transform": {"jsonPath": "['a b']"},
                        },
                    },
                    {
                        "@type": "cr:Field",
                        "@id": "default/meta/pic",
                        "dataType": "sc:ImageObject",
                        "source": {
                            "fileSet": {"@id": "parquet-files-for-config-default"},
                            "extract": {"column": "meta"},
                            "transform": [{"jsonPath": "pic"}, {"jsonPath": "bytes"}],
                        },
                    },
                ],
            }),
            &json!({
                "@type": "cr:Field",
                "@id": "default/grid",
                "dataType": "cr:Float32",
                "source": {
                    "fileSet": {"@id": "parquet-files-for-config-default"},
                    "extract": {"column": "grid"},
                },
                "isArray": true,
                "arrayShape": "-1,3",
            }),
        )
    );
}

#[test]
fn columns_without_a_croissant_type_are_skipped_and_described() {
    let subsets = [Subset {
        name: "default",
        splits: vec!["train"],
        features: features(
            r#"{"id": {"dtype": "int64", "_type": "Value"}, "span": {"dtype": "duration[s]", "_type": "Value"}}"#,
        ),
    }];
    let document = render(&subsets);
    assert_eq!(
        (
            fields(&document).len(),
            &document["recordSet"][1]["description"]
        ),
        (
            2,
            &json!(
                "team/data - 'default' subset\n\nAdditional information:\n- 1 skipped column: span"
            )
        )
    );
}

#[test]
fn escaped_ids_stay_unique() {
    let mut ids = HashSet::from([REPOSITORY.to_owned()]);
    let escaped: Vec<String> = ["repo", "a/b", "a_b", "é"]
        .iter()
        .map(|id| escape_id(id, &mut ids))
        .collect();
    assert_eq!(escaped, ["repo_0", "a_b", "a_b_0", "_"]);
}

#[test]
fn json_path_keys_bracket_and_escape_non_identifiers() {
    let keys: Vec<String> = ["plain_1", "it's [x]", r"a\'b"]
        .iter()
        .map(|name| json_path_key(name))
        .collect();
    assert_eq!(keys, ["plain_1", r"['it\'s \[x\]']", r"['a\'b']"]);
}
