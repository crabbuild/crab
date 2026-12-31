use std::sync::Arc;

use arrow_array::{
    ArrayRef, Float32Array, Float64Array, Int32Array, Int64Array, ListArray, RecordBatch,
    StringArray, UInt64Array, types::Int32Type,
};
use bytes::Bytes;
use parquet::{
    arrow::arrow_reader::ParquetRecordBatchReaderBuilder,
    file::reader::{FileReader, SerializedFileReader},
};

use super::super::Features;
use super::*;

fn convert(rows: &[&str], features: Option<&Features>) -> Result<Bytes, Error> {
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("source");
    std::fs::write(&path, rows.join("\n"))?;
    let options = Options {
        features: features.cloned(),
        ..Options::default()
    };
    super::super::db::build(
        scratch.path(),
        &[path],
        Format::JsonLines,
        Compression::None,
        &options,
        &CancellationToken::new(),
    )?;
    Ok(Bytes::from(std::fs::read(
        scratch.path().join("converted.parquet"),
    )?))
}

/// Returns the rows under the file's Arrow schema, including its metadata,
/// which record batches from the reader omit.
fn batch(parquet: Bytes) -> RecordBatch {
    let builder = ParquetRecordBatchReaderBuilder::try_new(parquet).unwrap();
    let schema = Arc::clone(builder.schema());
    let rows = builder.build().unwrap().next().unwrap().unwrap();
    RecordBatch::try_new(schema, rows.columns().to_vec()).unwrap()
}

fn features(yaml: &str) -> Features {
    Features::from_yaml(&serde_yaml::from_str(yaml).unwrap()).unwrap()
}

#[test]
fn inferred_schema_keeps_values_order_and_exact_64_bit_integers() {
    let parquet = convert(
        &[
            r#"{"id":1,"name":"a","big":18446744073709551615,"tags":[1,2],"mixed":1,"score":1.5}"#,
            r#"{"id":-9007199254740993,"name":null,"big":9223372036854775808,"mixed":"x","score":2.25}"#,
        ],
        None,
    )
    .unwrap();
    let columns: Vec<(&str, ArrayRef)> = vec![
        ("big", Arc::new(UInt64Array::from(vec![u64::MAX, 1 << 63]))),
        ("id", Arc::new(Int64Array::from(vec![1, -9007199254740993]))),
        ("mixed", Arc::new(StringArray::from(vec!["1", r#""x""#]))),
        ("name", Arc::new(StringArray::from(vec![Some("a"), None]))),
        ("score", Arc::new(Float64Array::from(vec![1.5, 2.25]))),
        (
            "tags",
            Arc::new(StringArray::from(vec![Some("[1,2]"), None])),
        ),
    ];
    let expected = RecordBatch::try_from_iter_with_nullable(
        columns
            .into_iter()
            .map(|(name, column)| (name, column, true)),
    )
    .unwrap();
    assert_eq!(batch(parquet), expected);
}

#[test]
fn inferred_nested_and_mixed_columns_keep_json_logical_type() {
    let parquet = convert(&[r#"{"mixed":1,"tags":[1]}"#, r#"{"mixed":"x"}"#], None).unwrap();
    let reader = SerializedFileReader::new(parquet).unwrap();
    let schema = reader.metadata().file_metadata().schema_descr();
    let logical = (0..schema.num_columns())
        .map(|index| schema.column(index).logical_type_ref().cloned())
        .collect::<Vec<_>>();
    assert_eq!(logical, vec![Some(LogicalType::Json); 2]);
}

#[test]
fn declared_features_fix_the_arrow_schema() {
    let declared = features(
        r#"
- name: label
  dtype:
    class_label:
      names:
        '0': neg
        '1': pos
- name: score
  dtype: float32
- name: tokens
  list: int32
- name: id
  dtype: int32
"#,
    );
    let parquet = convert(
        &[
            r#"{"id":7,"score":0.5,"tokens":[1,2],"label":1}"#,
            r#"{"id":"8","label":0}"#,
        ],
        Some(&declared),
    )
    .unwrap();
    let expected = RecordBatch::try_new(
        Arc::new(declared.to_arrow()),
        vec![
            Arc::new(Int64Array::from(vec![1, 0])),
            Arc::new(Float32Array::from(vec![Some(0.5), None])),
            Arc::new(ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
                Some(vec![Some(1), Some(2)]),
                None,
            ])),
            Arc::new(Int32Array::from(vec![7, 8])),
        ],
    )
    .unwrap();
    assert_eq!(batch(parquet), expected);
}

#[test]
fn native_parquet_profiles_require_matching_class_names_across_shards() {
    let dir = tempfile::tempdir().unwrap();
    let paths = ["first", "second"].map(|name| dir.path().join(name));
    let parquet = |names: &str| {
        let yaml = format!("- name: label\n  dtype: {{class_label: {{names: [{names}]}}}}");
        convert(&[r#"{"label":1}"#], Some(&features(&yaml))).unwrap()
    };
    std::fs::write(&paths[0], parquet("neg, pos")).unwrap();
    for (names, expected) in [
        ("neg, pos", serde_json::json!({"label":["neg","pos"]})),
        ("pos, neg", serde_json::json!({})),
    ] {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(&paths[1], parquet(names)).unwrap();
        super::super::db::build(
            root.path(),
            &paths,
            Format::Parquet,
            Compression::None,
            &Options::default(),
            &CancellationToken::new(),
        )
        .unwrap();
        let profile: Value =
            serde_json::from_slice(&std::fs::read(root.path().join("profile.json")).unwrap())
                .unwrap();
        assert_eq!(
            profile
                .get("class_names")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({})),
            expected
        );
    }
}

#[test]
fn nested_labels_use_names_before_ids_and_preserve_nulls() {
    let declared = features(
        r#"
- name: annotations
  list:
  - name: label
    dtype:
      class_label:
        names: ["1", pos]
- name: answers
  sequence:
  - name: label
    dtype:
      class_label:
        names: [neg, pos]
"#,
    );
    let parquet = convert(
        &[r#"{"annotations":[{"label":"1"},{"label":" pos "},{"label":null}],"answers":{"label":["neg","1",-1]}}"#],
        Some(&declared),
    ).unwrap();
    assert_eq!(
        json_rows(&batch(parquet)).unwrap(),
        [serde_json::json!({
            "annotations": [{"label":0},{"label":1},{"label":null}],
            "answers":{"label":[0,1,-1]}
        })]
    );
}

#[test]
fn undeclared_class_names_and_out_of_range_ids_fail_preparation() {
    let declared = features(
        "- name: label
  dtype: {class_label: {names: [neg, pos]}}
",
    );
    for label in [r#""other""#, "2", "-2"] {
        let row = format!(r#"{{"label":{label}}}"#);
        assert!(
            matches!(convert(&[&row], Some(&declared)), Err(Error::Input(_))),
            "{row}"
        );
    }
}

#[test]
fn declared_features_are_written_to_file_metadata() {
    let declared = features("- name: id\n  dtype: int32\n");
    let parquet = convert(&[r#"{"id":1}"#], Some(&declared)).unwrap();
    let reader = SerializedFileReader::new(parquet).unwrap();
    let metadata = reader
        .metadata()
        .file_metadata()
        .key_value_metadata()
        .unwrap()
        .iter()
        .find(|entry| entry.key == "huggingface")
        .and_then(|entry| entry.value.clone());
    assert_eq!(
        metadata.as_ref(),
        declared.to_arrow().metadata().get("huggingface")
    );
}

fn files(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn read_with(input: &[u8], format: Format, options: &str) -> Result<Vec<Value>, Error> {
    let options = Options::parse(&serde_yaml::from_str(options).unwrap()).unwrap();
    let mut rows = Vec::new();
    read(input, format, &options, |row| {
        rows.push(row);
        Ok(())
    })?;
    Ok(rows)
}

fn rows(input: &[u8], format: Format) -> Vec<Value> {
    read_with(input, format, "{}").unwrap()
}

fn rows_with(input: &[u8], format: Format, options: &str) -> Vec<Value> {
    read_with(input, format, options).unwrap()
}

#[test]
fn sep_and_delimiter_replace_the_extension_separator() {
    let expected = [serde_json::json!({"a": "1", "b": "2"})];
    assert_eq!(
        rows_with(b"a;b\n1;2\n", Format::Delimited(b','), "sep: ';'"),
        expected
    );
    assert_eq!(
        rows_with(b"a|b\n1|2\n", Format::Delimited(b'\t'), "delimiter: '|'"),
        expected
    );
}

#[test]
fn header_line_discards_earlier_lines() {
    assert_eq!(
        rows_with(b"title\na,b\n1,2\n", Format::Delimited(b','), "header: 1"),
        [serde_json::json!({"a": "1", "b": "2"})]
    );
}

#[test]
fn null_header_numbers_columns_and_keeps_the_first_line() {
    assert_eq!(
        rows_with(b"a,b\n1,2\n", Format::Delimited(b','), "header: null"),
        [
            serde_json::json!({"0": "a", "1": "b"}),
            serde_json::json!({"0": "1", "1": "2"}),
        ]
    );
}

#[test]
fn column_names_without_header_read_every_line_as_data() {
    assert_eq!(
        rows_with(b"1,2\n3\n", Format::Delimited(b','), "column_names: [x, y]"),
        [
            serde_json::json!({"x": "1", "y": "2"}),
            serde_json::json!({"x": "3", "y": null}),
        ]
    );
}

#[test]
fn column_names_replace_a_declared_header_line() {
    assert_eq!(
        rows_with(
            b"a,b\n1,2\n",
            Format::Delimited(b','),
            "column_names: [x, y]\nheader: 0"
        ),
        [serde_json::json!({"x": "1", "y": "2"})]
    );
}

#[test]
fn csv_rows_longer_than_the_columns_fail() {
    let result = read_with(b"a,b\n1,2,3\n", Format::Delimited(b','), "{}");
    assert!(matches!(result, Err(Error::Input(_))));
}

#[test]
fn quotechar_quotes_cells() {
    assert_eq!(
        rows_with(
            b"a,b\n'1,5',2\n",
            Format::Delimited(b','),
            "quotechar: \"'\""
        ),
        [serde_json::json!({"a": "1,5", "b": "2"})]
    );
}

#[test]
fn latin1_encoding_decodes_every_byte() {
    assert_eq!(
        rows_with(
            b"name\ncaf\xe9\n",
            Format::Delimited(b','),
            "encoding: latin-1"
        ),
        [serde_json::json!({"name": "caf\u{e9}"})]
    );
}

#[test]
fn utf16_encoding_follows_the_byte_order_mark() {
    let text = "[{\"name\": \"caf\u{e9} \u{1F980}\"}]";
    let little = text.encode_utf16().flat_map(u16::to_le_bytes);
    let big = text.encode_utf16().flat_map(u16::to_be_bytes);
    let inputs = [
        [0xFF, 0xFE]
            .into_iter()
            .chain(little.clone())
            .collect::<Vec<_>>(),
        [0xFE, 0xFF].into_iter().chain(big).collect(),
        little.collect(),
    ];
    for input in inputs {
        assert_eq!(
            rows_with(&input, Format::Json, "encoding: utf-16"),
            [serde_json::json!({"name": "caf\u{e9} \u{1F980}"})]
        );
    }
}

#[test]
fn utf16_encoding_rejects_unpaired_surrogates() {
    let result = read_with(&[0x00, 0xD8, b'a', 0x00], Format::Text, "encoding: utf-16");
    assert!(matches!(result, Err(Error::Io(_))), "{result:?}");
}

#[test]
fn json_field_streams_the_record_list_and_skips_other_keys() {
    let input = br#"{"version": {"n": [1]}, "data": [{"id": 1}, {"id": 2}], "after": 3}"#;
    assert_eq!(
        rows_with(input, Format::Json, "field: data"),
        [serde_json::json!({"id": 1}), serde_json::json!({"id": 2})]
    );
}

#[test]
fn json_field_must_be_present_once() {
    for input in [&br#"{"other": []}"#[..], br#"{"data": [], "data": []}"#] {
        let result = read_with(input, Format::JsonLines, "field: data");
        assert!(matches!(result, Err(Error::Input(_))), "{result:?}");
    }
}

#[test]
fn options_of_other_builders_are_ignored() {
    assert_eq!(
        rows_with(b"a;b\n1;2\n", Format::Delimited(b';'), "field: data"),
        [serde_json::json!({"a": "1", "b": "2"})]
    );
    assert_eq!(
        rows_with(
            b"{\"a\": 1}\n",
            Format::JsonLines,
            "sep: ';'\nheader: null\ncolumn_names: [x]\nquotechar: \"'\""
        ),
        [serde_json::json!({"a": 1})]
    );
}

#[test]
fn format_accepts_up_to_128_files_of_one_format_and_compression() {
    use super::super::Compression::{Bzip2, Gzip, None as Plain, Zstd};
    let shards = (0..128).map(|n| format!("{n}.txt")).collect::<Vec<_>>();
    let cases = [
        (
            files(&["a.csv", "b.CSV"]),
            Some((Format::Delimited(b','), Plain)),
        ),
        (files(&["a.arrow", "b.arrow"]), Some((Format::Arrow, Plain))),
        (
            files(&["a.parquet", "b.parquet"]),
            Some((Format::Parquet, Plain)),
        ),
        (shards.clone(), Some((Format::Text, Plain))),
        (
            files(&["a.csv.gz", "b.CSV.GZ"]),
            Some((Format::Delimited(b','), Gzip)),
        ),
        (files(&["a.jsonl.zst"]), Some((Format::JsonLines, Zstd))),
        (files(&["a.txt.bz2"]), Some((Format::Text, Bzip2))),
        ([shards, files(&["x.txt"])].concat(), None),
        (files(&["a.csv", "b.tsv"]), None),
        (files(&["a.parquet", "b.jsonl"]), None),
        (files(&["a.jsonl", "b.xml"]), None),
        (files(&["a.csv.gz", "b.csv"]), None),
        (files(&["a.csv.gz", "b.csv.zst"]), None),
        (files(&["a.parquet.gz"]), None),
        (files(&["a.gz", "b.xml.gz"]), None),
        (Vec::new(), None),
    ];
    for (names, expected) in cases {
        assert_eq!(super::super::format(&names).ok(), expected, "{names:?}");
    }
}

#[test]
fn mixed_format_split_stays_listed_without_the_viewer() {
    let manifest = crate::api::datasets::Manifest::parse(
        r#"{"version":1,"configurations":[{"name":"default","splits":[
            {"name":"train","files":["a.csv","b.jsonl"]},
            {"name":"test","files":["a.txt","b.txt"]}
        ]}]}"#,
    )
    .unwrap();
    let listed = manifest
        .splits()
        .map(|split| (split.split, split.viewer))
        .collect::<Vec<_>>();
    assert_eq!(listed, vec![("train", false), ("test", true)]);
}

#[test]
fn multi_file_conversion_concatenates_rows_in_file_order() {
    let scratch = tempfile::tempdir().unwrap();
    let paths = [("b.csv", "id\n2\n3\n"), ("a.csv", "id\n1\n")].map(|(name, body)| {
        let path = scratch.path().join(name);
        std::fs::write(&path, body).unwrap();
        path
    });
    let built = super::super::db::build(
        scratch.path(),
        &paths,
        Format::Delimited(b','),
        Compression::None,
        &super::super::Options::default(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(built, 3);
    let parquet = Bytes::from(std::fs::read(scratch.path().join("converted.parquet")).unwrap());
    let expected = RecordBatch::try_from_iter_with_nullable([(
        "id",
        Arc::new(StringArray::from(vec!["2", "3", "1"])) as ArrayRef,
        true,
    )])
    .unwrap();
    assert_eq!(batch(parquet), expected);
}

#[test]
fn text_rows_follow_python_splitlines() {
    let text = rows(b"a\r\nb\n\nc\rd\x0be\xe2\x80\xa8f\n", Format::Text)
        .into_iter()
        .map(|row| row["text"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(text, ["a", "b", "", "c", "d", "e", "f"]);
}

#[test]
fn arrow_stream_rows_keep_values_nulls_and_order() {
    let source = RecordBatch::try_from_iter_with_nullable([
        (
            "id",
            Arc::new(Int64Array::from(vec![1, 2])) as ArrayRef,
            false,
        ),
        (
            "name",
            Arc::new(StringArray::from(vec![Some("a"), None])) as ArrayRef,
            true,
        ),
    ])
    .unwrap();
    let mut stream = Vec::new();
    let mut writer =
        arrow_ipc::writer::StreamWriter::try_new(&mut stream, &source.schema()).unwrap();
    writer.write(&source).unwrap();
    writer.write(&source.slice(0, 1)).unwrap();
    writer.finish().unwrap();
    drop(writer);
    assert_eq!(
        rows(&stream, Format::Arrow),
        [
            serde_json::json!({"id": 1, "name": "a"}),
            serde_json::json!({"id": 2, "name": null}),
            serde_json::json!({"id": 1, "name": "a"}),
        ]
    );
}

#[test]
fn declared_features_reject_undeclared_columns() {
    let declared = features("- name: id\n  dtype: int32\n");
    let result = convert(&[r#"{"id":1,"extra":2}"#], Some(&declared));
    assert!(matches!(result, Err(Error::Arrow(_))));
}

/// Concatenated streams of `parts` in `compression`, as `cat a.gz b.gz` makes.
fn compressed(compression: Compression, parts: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for part in parts {
        match compression {
            Compression::None => out.extend_from_slice(part),
            Compression::Gzip => {
                let mut encoder =
                    flate2::write::GzEncoder::new(&mut out, flate2::Compression::default());
                encoder.write_all(part).unwrap();
                encoder.finish().unwrap();
            }
            Compression::Zstd => out.extend(zstd::encode_all(*part, 0).unwrap()),
            Compression::Bzip2 => {
                let mut encoder =
                    bzip2::write::BzEncoder::new(&mut out, bzip2::Compression::default());
                encoder.write_all(part).unwrap();
                encoder.finish().unwrap();
            }
        }
    }
    out
}

#[test]
fn compressed_sources_convert_every_stream_like_the_plain_file() {
    for compression in [Compression::Gzip, Compression::Zstd, Compression::Bzip2] {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("source-0");
        std::fs::write(&path, compressed(compression, &[b"id\n2\n", b"3\n"])).unwrap();
        super::super::db::build(
            scratch.path(),
            &[path],
            Format::Delimited(b','),
            compression,
            &super::super::Options::default(),
            &CancellationToken::new(),
        )
        .unwrap();
        let parquet = Bytes::from(std::fs::read(scratch.path().join("converted.parquet")).unwrap());
        let expected = RecordBatch::try_from_iter_with_nullable([(
            "id",
            Arc::new(StringArray::from(vec!["2", "3"])) as ArrayRef,
            true,
        )])
        .unwrap();
        assert_eq!(batch(parquet), expected, "{compression:?}");
    }
}

#[test]
fn decompression_stops_once_the_budget_is_exceeded() {
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("bomb.zst");
    std::fs::write(
        &path,
        compressed(Compression::Zstd, &[&vec![b'a'; 1 << 20]]),
    )
    .unwrap();
    let mut budget = Budget::new(4096);
    let mut delivered = Vec::new();
    let read = open(
        std::fs::File::open(&path).unwrap(),
        Compression::Zstd,
        &mut budget,
    )
    .unwrap()
    .read_to_end(&mut delivered);
    assert!(
        read.is_err()
            && delivered.len() <= 4096
            && matches!(budget.check(), Err(Error::Input(SOURCE_LIMIT)))
    );
}

#[test]
fn ipc_and_native_parquet_index_the_same_binary_values_and_preserve_features() {
    use arrow_array::BinaryArray;
    let schema = Arc::new(features("- name: payload\n  dtype: binary\n").to_arrow());
    let bytes = BinaryArray::from(vec![&[0xff, 0, 0x42][..]]);
    let source = RecordBatch::try_new(schema, vec![Arc::new(bytes)]).unwrap();
    let mut data = Vec::new();
    {
        let mut writer =
            arrow_ipc::writer::StreamWriter::try_new(&mut data, &source.schema()).unwrap();
        writer.write(&source).unwrap();
        writer.finish().unwrap();
    }
    for format in [Format::Arrow, Format::Parquet] {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("source");
        std::fs::write(&path, &data).unwrap();
        super::super::db::build(
            scratch.path(),
            &[path],
            format,
            Compression::None,
            &Options::default(),
            &CancellationToken::new(),
        )
        .unwrap();
        let db = Connection::open(scratch.path().join("rows.sqlite")).unwrap();
        let row: String = db
            .query_row("SELECT json FROM rows", [], |row| row.get(0))
            .unwrap();
        assert_eq!(row, r#"{"payload":"ff0042"}"#, "{format:?}");
        if format == Format::Arrow {
            data = std::fs::read(scratch.path().join("converted.parquet")).unwrap();
            assert_eq!(batch(Bytes::copy_from_slice(&data)), source);
        }
    }
}

#[test]
fn declared_csv_integers_use_numeric_index_keys_and_profile() {
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("source");
    std::fs::write(&path, "id\n8\n21\n").unwrap();
    let options = Options {
        features: Some(features("- name: id\n  dtype: int32\n")),
        ..Options::default()
    };
    super::super::db::build(
        scratch.path(),
        &[path],
        Format::Delimited(b','),
        Compression::None,
        &options,
        &CancellationToken::new(),
    )
    .unwrap();
    let db = Connection::open(scratch.path().join("rows.sqlite")).unwrap();
    let (kind, key) = super::super::scalar(&Value::from(8)).unwrap();
    let row: String = db
        .query_row(
            "SELECT json FROM rows JOIN scalar USING(ordinal) WHERE kind=?1 AND value=?2",
            rusqlite::params![kind, key],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(row, r#"{"id":8}"#);
    let profile: Value =
        serde_json::from_slice(&std::fs::read(scratch.path().join("profile.json")).unwrap())
            .unwrap();
    assert_eq!(profile["columns"][0]["types"]["number"], 2);
}

#[test]
fn selection_writers_reject_empty_and_over_budget_outputs() {
    let cancel = CancellationToken::new();
    for write in [super::export_csv, super::export_parquet] {
        assert!(write("", 1024, &cancel, None).is_err());
        assert!(write(r#"{"id":9007199254740993}"#, 4, &cancel, None).is_err());
    }
}

#[test]
fn pinned_parquet_types_survive_null_only_parts_and_exact_browser_integers() {
    let schema = ExportSchema::from([("id".into(), Column::Int), ("label".into(), Column::Text)]);
    for row in [
        r#"{"id":"9007199254740993"}"#,
        r#"{"id":null,"label":"next"}"#,
    ] {
        let data = export_parquet(row, 1 << 20, &CancellationToken::new(), Some(&schema)).unwrap();
        let reader = ParquetRecordBatchReaderBuilder::try_new(Bytes::from(data)).unwrap();
        assert_eq!(reader.schema().field(0).data_type(), &DataType::Int64);
        assert_eq!(reader.schema().field(1).data_type(), &DataType::Utf8);
        let batch = reader.build().unwrap().next().unwrap().unwrap();
        let ids = batch
            .column(0)
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap();
        assert_eq!(
            ids.iter().next().unwrap(),
            if row.contains("null") {
                None
            } else {
                Some(9_007_199_254_740_993)
            }
        );
    }
}
