use serde_json::json;

use super::*;

fn card(readme: &str) -> Map<String, Value> {
    match card_data(readme) {
        Some(card) => card,
        None => panic!("card did not parse: {readme}"),
    }
}

#[test]
fn card_data_converts_the_yaml_mapping_to_json() {
    let readme = "---\nlicense: mit\npretty_name: Demo\nlanguage:\n- en\n- fr\nconfigs:\n- config_name: default\n  data_files:\n  - split: train\n    path: data/*.csv\ndataset_info:\n  features:\n  - name: label\n    dtype:\n      class_label:\n        names:\n          0: neg\n          '1': pos\n  splits:\n  - name: train\n    num_examples: 25000\n---\n# Demo\n";
    // crab-server builds serde_json without `preserve_order`, so object keys
    // serialize sorted rather than in YAML order.
    assert_eq!(
        Value::Object(card(readme)),
        json!({
            "license": "mit",
            "pretty_name": "Demo",
            "language": ["en", "fr"],
            "configs": [{"config_name": "default", "data_files": [{"split": "train", "path": "data/*.csv"}]}],
            "dataset_info": {
                "features": [{"name": "label", "dtype": {"class_label": {"names": {"0": "neg", "1": "pos"}}}}],
                "splits": [{"name": "train", "num_examples": 25000}],
            },
        })
    );
}

#[test]
fn card_data_is_omitted_for_missing_invalid_or_non_mapping_headers() {
    let cases = [
        ("no header", "# Title\n"),
        ("unclosed header", "---\nlicense: mit\n"),
        ("invalid YAML", "---\nlicense: [mit\n---\n"),
        (
            "duplicate key",
            "---\nlicense: mit\nlicense: apache-2.0\n---\n",
        ),
        ("scalar header", "---\njust text\n---\n"),
        ("dashes inside a line", "---\nlicense: mit ---\n"),
    ];
    for (name, readme) in cases {
        assert_eq!(card_data(readme), None, "{name}");
    }
}

#[test]
fn card_data_reads_crlf_bom_and_closing_header_at_end() {
    let cases = [
        ("crlf", "---\r\nlicense: mit\r\n---\r\nbody"),
        (
            "bom and leading blank line",
            "\u{feff}\n---\nlicense: mit\n---\n",
        ),
        ("closing at end of file", "---\nlicense: mit\n---"),
    ];
    for (name, readme) in cases {
        assert_eq!(
            card_data(readme).map(Value::Object),
            Some(json!({"license": "mit"})),
            "{name}"
        );
    }
}

/// Name, card, resolved builders, repository files and expected tags.
type Case = (
    &'static str,
    Value,
    Option<&'static [&'static str]>,
    &'static [&'static str],
    &'static [&'static str],
);

#[test]
fn catalog_tags_use_resolved_formats_and_ignore_free_form_claims() {
    let readme = "---\nlicense: mit\nlanguage: [en, fr, en]\ntags: ['license:other']\nconfigs:\n- features: [{name: photo, dtype: image}]\n---\n";
    assert_eq!(
        discovery_tags(Some(readme), &["csv", "csv"]),
        [
            "format:csv",
            "modality:image",
            "license:mit",
            "language:en",
            "language:fr"
        ]
    );
}

#[test]
fn tags_follow_hub_derivation() {
    let gsm8k = json!({
        "tags": ["math-word-problems"],
        "size_categories": ["1K<n<10K"],
        "license": ["mit"],
        "language": ["en"],
        "task_categories": ["text-generation"],
        "multilinguality": ["monolingual"],
        "task_ids": [],
        "source_datasets": ["original"],
        "language_creators": ["crowdsourced"],
        "annotations_creators": ["crowdsourced"],
        "dataset_info": {"features": [
            {"name": "question", "dtype": "string"},
            {"name": "answer", "dtype": "string"},
        ]},
    });
    let numeric = json!({
        "license": "odc-by",
        "dataset_info": [{"features": [
            {"name": "x", "dtype": "float32"},
            {"name": "y", "dtype": "int64"},
            {"name": "note", "dtype": "string"},
        ]}],
    });
    let image = json!({"dataset_info": {"features": [
        {"name": "image", "dtype": "image"},
        {"name": "label", "dtype": "int64"},
        {"name": "score", "dtype": "float32"},
    ]}});
    let cases: [Case; 7] = [
        (
            "Hub key order, plain tags last, lists expand",
            gsm8k,
            Some(&["parquet", "parquet"]),
            &["README.md", "main/train-00000-of-00001.parquet"],
            &[
                "task_categories:text-generation",
                "annotations_creators:crowdsourced",
                "language_creators:crowdsourced",
                "multilinguality:monolingual",
                "source_datasets:original",
                "language:en",
                "license:mit",
                "size_categories:1K<n<10K",
                "format:parquet",
                "modality:text",
                "library:datasets",
                "math-word-problems",
            ],
        ),
        (
            "string values and two numeric columns",
            numeric,
            Some(&["csv"]),
            &["data.csv"],
            &[
                "license:odc-by",
                "format:csv",
                "modality:tabular",
                "modality:text",
                "library:datasets",
            ],
        ),
        (
            "media columns suppress tabular",
            image,
            Some(&["parquet"]),
            &[],
            &["format:parquet", "modality:image", "library:datasets"],
        ),
        (
            "no layout keeps card tags only",
            json!({"license": "mit", "tags": ["a", "a"]}),
            None,
            &["notes.md"],
            &["license:mit", "a"],
        ),
        (
            "layout without features falls back to tabular",
            json!({}),
            Some(&["json", "csv"]),
            &["a.jsonl", "b.csv"],
            &[
                "format:csv",
                "format:json",
                "modality:tabular",
                "library:datasets",
            ],
        ),
        (
            "text builder falls back to text",
            json!({}),
            Some(&["text"]),
            &["corpus.TXT"],
            &["format:text", "modality:text", "library:datasets"],
        ),
        (
            "audio files and figure-sized image counts",
            json!({}),
            Some(&["csv"]),
            &["meta.csv", "a.wav", "b.wav", "figure.png"],
            &["format:csv", "modality:audio", "library:datasets"],
        ),
    ];
    for (name, card, builders, files, expected) in cases {
        let card = card.as_object().cloned();
        assert_eq!(tags(card.as_ref(), builders, files), expected, "{name}");
    }
}
