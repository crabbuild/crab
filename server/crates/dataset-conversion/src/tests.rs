use super::*;

fn read_with(
    input: &[u8],
    format: Format,
    options: &str,
) -> Result<Vec<Value>, Error<std::convert::Infallible>> {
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
fn text_rows_follow_python_splitlines() {
    let text = rows(b"a\r\nb\n\nc\rd\x0be\xe2\x80\xa8f\n", Format::Text)
        .into_iter()
        .map(|row| row["text"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(text, ["a", "b", "", "c", "d", "e", "f"]);
}

#[test]
fn decompression_stops_once_the_budget_is_exceeded() {
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("bomb.zst");
    std::fs::write(
        &path,
        zstd::encode_all(&vec![b'a'; 1 << 20][..], 1).unwrap(),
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
    assert!(read.is_err() && delivered.len() <= 4096 && budget.check() == Err(SOURCE_LIMIT));
}

#[test]
fn rejected_json_row_stops_before_invalid_tail() {
    let result = read(
        &b"[1, invalid]"[..],
        Format::Json,
        &Options::default(),
        |_| Err(42),
    );
    assert!(matches!(result, Err(Error::Sink(42))));
}
