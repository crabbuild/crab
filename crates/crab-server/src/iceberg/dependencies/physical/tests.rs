use super::*;
use object_store::{memory::InMemory, path::Path};
use parquet::{file::writer::SerializedFileWriter, schema::parser::parse_message_type};

#[tokio::test]
async fn avro_checks_both_lineage_fields_and_the_row_count() {
    let schema = Schema::parse_str(
        r#"{"type":"record","name":"row","fields":[
            {"name":"a","type":"long","field-id":2147483540},
            {"name":"b","type":"long","field-id":2147483539}
        ]}"#,
    )
    .unwrap();
    let mut writer = apache_avro::Writer::new(&schema, Vec::new());
    writer
        .append(Value::Record(vec![
            ("a".into(), Value::Long(4)),
            ("b".into(), Value::Long(3)),
        ]))
        .unwrap();
    let bytes = writer.into_inner().unwrap();
    let store = Store::new(Arc::new(InMemory::new()));
    let path = Path::from("lineage.avro");
    let size = bytes.len() as u64;
    store.put(&path, bytes.into()).await.unwrap();
    for (upper, file_sequence, rows, valid) in [
        (5, 3, 1, true),
        (4, 3, 1, false),
        (5, 2, 1, false),
        (5, 3, 2, false),
    ] {
        let claim = Claim {
            format: Format::Avro,
            rows,
            size,
            file_sequence,
            content: 0,
        };
        let result = verify(
            &store,
            &super::super::source::Source::new(&store, path.clone(), claim.size),
            path.as_ref(),
            claim,
            upper,
            Rows::default(),
            Default::default(),
        )
        .await;
        assert_eq!(
            result.is_ok(),
            valid,
            "{upper} {file_sequence} {rows}: {result:?}"
        );
    }
}

#[tokio::test]
async fn large_files_only_read_the_tail_header_and_lineage_chunk() {
    use crab_storage::StorageReadKind;
    use parquet::file::properties::WriterProperties;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let schema = parse_message_type(
        "message table { REQUIRED INT64 lineage = 2147483540; REQUIRED INT64 value = 1; }",
    )
    .unwrap();
    let props = WriterProperties::builder()
        .set_dictionary_enabled(false)
        .build();
    let mut writer =
        SerializedFileWriter::new(Vec::new(), Arc::new(schema), Arc::new(props)).unwrap();
    let mut group = writer.next_row_group().unwrap();
    let values: Vec<i64> = (0..20_000).collect();
    for _ in 0..2 {
        let mut column = group.next_column().unwrap().unwrap();
        column
            .typed::<Int64Type>()
            .write_batch(&values, None, None)
            .unwrap();
        column.close().unwrap();
    }
    group.close().unwrap();
    let bytes = writer.into_inner().unwrap();
    let claim = Claim {
        format: Format::Parquet,
        rows: values.len() as u64,
        size: bytes.len() as u64,
        file_sequence: 1,
        content: 0,
    };
    let store = Store::new(Arc::new(InMemory::new()));
    let path = Path::from("large.parquet");
    store.put(&path, bytes.into()).await.unwrap();
    let reads = Arc::new(AtomicUsize::new(0));
    let counted = reads.clone();
    let store = store.with_read_request_observer(Arc::new(move |kind| {
        assert!(matches!(kind, StorageReadKind::Range));
        counted.fetch_add(1, Ordering::Relaxed);
    }));
    verify(
        &store,
        &super::super::source::Source::new(&store, path.clone(), claim.size),
        path.as_ref(),
        claim,
        20_000,
        Rows::default(),
        Default::default(),
    )
    .await
    .unwrap();
    assert_eq!(reads.load(Ordering::Relaxed), 3);
}

#[tokio::test]
async fn stored_lineage_is_checked_by_field_id_and_nulls_inherit() {
    let store = Store::new(Arc::new(InMemory::new()));
    for (id, sequence, valid) in [
        (1, 7, true),
        (2, 7, false),
        (-1, 7, false),
        (1, 8, false),
        (1, -1, false),
    ] {
        let path = Path::from(format!("lineage-{id}-{sequence}.parquet"));
        let schema = parse_message_type(
            "message table { OPTIONAL INT64 a = 2147483540; OPTIONAL INT64 b = 2147483539; }",
        )
        .unwrap();
        let mut writer =
            SerializedFileWriter::new(Vec::new(), Arc::new(schema), Default::default()).unwrap();
        let mut group = writer.next_row_group().unwrap();
        for value in [id, sequence] {
            let mut column = group.next_column().unwrap().unwrap();
            column
                .typed::<Int64Type>()
                .write_batch(&[value], Some(&[0, 1]), None)
                .unwrap();
            column.close().unwrap();
        }
        group.close().unwrap();
        let bytes = writer.into_inner().unwrap();
        let claim = Claim {
            format: Format::Parquet,
            rows: 2,
            size: bytes.len() as u64,
            file_sequence: 7,
            content: 0,
        };
        store.put(&path, bytes.into()).await.unwrap();
        let result = verify(
            &store,
            &super::super::source::Source::new(&store, path.clone(), claim.size),
            path.as_ref(),
            claim,
            2,
            Rows::default(),
            Default::default(),
        )
        .await;
        assert_eq!(result.is_ok(), valid, "{id} {sequence}: {result:?}");
    }
}

#[tokio::test]
async fn parquet_rejects_ambiguous_ids_across_groups_and_unprojected_columns() {
    for (nested, leaf, valid) in [(2, 3, true), (1, 3, false), (2, 1, false), (2, 2, false)] {
        let schema = parse_message_type(&format!(
            "message table {{ REQUIRED INT64 id = 1; REQUIRED group nested = {nested} {{ REQUIRED INT64 key = {leaf}; }} }}"
        )).unwrap();
        let mut writer =
            SerializedFileWriter::new(Vec::new(), Arc::new(schema), Default::default()).unwrap();
        let mut group = writer.next_row_group().unwrap();
        while let Some(mut column) = group.next_column().unwrap() {
            column
                .typed::<Int64Type>()
                .write_batch(&[7], None, None)
                .unwrap();
            column.close().unwrap();
        }
        group.close().unwrap();
        let bytes = writer.into_inner().unwrap();
        let store = Store::new(Arc::new(InMemory::new()));
        let path = Path::from("nested.parquet");
        let claim = Claim {
            format: Format::Parquet,
            rows: 1,
            size: bytes.len() as u64,
            file_sequence: 1,
            content: 0,
        };
        store.put(&path, bytes.into()).await.unwrap();
        let object = Source::new(&store, path.clone(), claim.size);
        let result = verify(
            &store,
            &object,
            path.as_ref(),
            claim,
            1,
            Rows::default(),
            Default::default(),
        )
        .await;
        assert_eq!(
            result.is_ok(),
            valid,
            "group {nested}, leaf {leaf}: {result:?}"
        );
    }
}
