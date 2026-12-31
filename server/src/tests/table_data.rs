//! Parquet inputs shared by Iceberg preview and maintenance tests.
use std::sync::Arc;

pub(crate) fn parquet_rows(ids: &[i64]) -> Vec<u8> {
    parquet_columns("message table { REQUIRED INT64 id = 1; }", &[ids])
}

pub(crate) fn parquet_columns(schema: &str, columns: &[&[i64]]) -> Vec<u8> {
    parquet_groups(schema, &[columns])
}

pub(crate) fn parquet_groups(schema: &str, groups: &[&[&[i64]]]) -> Vec<u8> {
    use parquet::{
        data_type::Int64Type, file::writer::SerializedFileWriter,
        schema::parser::parse_message_type,
    };
    let schema = parse_message_type(schema).unwrap();
    let mut writer =
        SerializedFileWriter::new(Vec::new(), Arc::new(schema), Default::default()).unwrap();
    for &columns in groups {
        let mut group = writer.next_row_group().unwrap();
        for values in columns {
            let mut column = group.next_column().unwrap().unwrap();
            column
                .typed::<Int64Type>()
                .write_batch(values, None, None)
                .unwrap();
            column.close().unwrap();
        }
        group.close().unwrap();
    }
    writer.into_inner().unwrap()
}
