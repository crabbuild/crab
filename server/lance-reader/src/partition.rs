//! One sealed, self-describing Lance file per bounded search partition.
use arrow_ipc::{reader::StreamReader, writer::StreamWriter};
use lance_core::datatypes::Schema;
use lance_encoding::{
    decoder::{DecoderPlugins, EncodedBatchLayout, FilterExpression, decode_batch},
    encoder::{EncodedBatch, EncodingOptions, encode_batch},
};
use lance_file::{reader::EncodedBatchReaderExt, versions::v2_0};
use std::{
    io::{self, Read, Write},
    sync::Arc,
};

use super::Result;

pub(super) async fn process(seal: bool) -> Result<()> {
    let mut size = [0; 4];
    io::stdin().read_exact(&mut size)?;
    let length = u32::from_le_bytes(size) as usize;
    if !(1..=8 << 20).contains(&length) {
        return Err("invalid partition size".into());
    }
    let mut body = vec![0; length];
    io::stdin().read_exact(&mut body)?;
    let (file, original) = if seal {
        let mut input = StreamReader::try_new(&body[..], None)?;
        let batch = input.next().ok_or("empty partition")??;
        if input.next().is_some() || batch.num_rows() == 0 || batch.num_rows() > 16384 {
            return Err("invalid partition".into());
        }
        let schema = Arc::new(Schema::try_from(batch.schema().as_ref())?);
        let options = EncodingOptions {
            cache_bytes_per_column: 8 << 20,
            max_page_bytes: 8 << 20,
            keep_original_array: true,
            buffer_alignment: 64,
        };
        let encoded =
            encode_batch(&batch, schema, v2_0::encoding_strategy().as_ref(), &options).await?;
        (v2_0::encode_self_described_batch(&encoded)?, Some(batch))
    } else {
        (body.into(), None)
    };
    let encoded = EncodedBatch::try_from_self_described_lance(file.clone())?;
    let batch = decode_batch(
        &encoded,
        &FilterExpression::no_filter(),
        Arc::<DecoderPlugins>::default(),
        false,
        EncodedBatchLayout::Array,
        None,
    )
    .await?;
    let mut bytes = Vec::new();
    let (kind, payload) = if let Some(original) = original {
        if original.columns() != batch.columns() || original.num_rows() != batch.num_rows() {
            return Err("incomplete search partition".into());
        }
        ("lance", file.as_ref())
    } else {
        let mut writer = StreamWriter::try_new(&mut bytes, &batch.schema())?;
        writer.write(&batch)?;
        writer.finish()?;
        drop(writer);
        ("ipc", bytes.as_slice())
    };
    let mut output = io::stdout().lock();
    writeln!(
        output,
        "{}",
        serde_json::json!([kind, payload.len(), batch.num_rows()])
    )?;
    output.write_all(payload)?;
    Ok(())
}

pub(super) fn parquet() -> Result<arrow_array::RecordBatch> {
    use parquet::arrow::{ProjectionMask, arrow_reader::ParquetRecordBatchReaderBuilder};
    let read = |max| -> Result<Vec<u8>> {
        let mut size = [0; 4];
        io::stdin().read_exact(&mut size)?;
        let length = u32::from_le_bytes(size) as usize;
        if !(1..=max).contains(&length) {
            return Err("invalid input size".into());
        }
        let mut data = vec![0; length];
        io::stdin().read_exact(&mut data)?;
        Ok(data)
    };
    let columns: Vec<String> = serde_json::from_slice(&read(16 << 10)?)?;
    let builder = ParquetRecordBatchReaderBuilder::try_new(bytes::Bytes::from(read(8 << 20)?))?;
    let rows = builder.metadata().file_metadata().num_rows();
    if !(1..=16384).contains(&rows) || !(1..=9).contains(&columns.len()) {
        return Err("invalid Parquet partition".into());
    }
    let fields = columns
        .iter()
        .map(|name| builder.schema().index_of(name))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mask = ProjectionMask::roots(builder.parquet_schema(), fields);
    let mut reader = builder
        .with_projection(mask)
        .with_batch_size(rows as usize)
        .build()?;
    let batch = reader.next().ok_or("empty partition")??;
    if reader.next().is_some() || batch.num_rows() as i64 != rows {
        return Err("incomplete Parquet partition".into());
    }
    Ok(batch)
}

// Consume client-controlled IPC only after confinement, before the server
// sees any column buffers. The write API accepts one bounded record batch.
pub(super) fn normalize() -> Result<()> {
    use arrow_ipc::reader::FileReader;
    use arrow_schema::DataType;
    let body = super::read_input(1 << 20)?;
    let batch = if body.starts_with(b"ARROW1") {
        let mut file = FileReader::try_new(io::Cursor::new(body), None)?;
        if file.num_batches() != 1 {
            return Err("expected one batch".into());
        }
        file.next().ok_or("missing batch")??
    } else {
        let mut input = StreamReader::try_new(&body[..], None)?;
        let batch = input.next().ok_or("missing batch")??;
        if input.next().is_some() || !input.get_ref().is_empty() {
            return Err("unexpected IPC data".into());
        }
        batch
    };
    let mut seen = std::collections::HashSet::new();
    let schema = batch.schema();
    if !(1..=64).contains(&batch.num_columns())
        || batch.num_rows() > 16384
        || !schema.metadata().is_empty()
        || schema.fields().iter().any(|field| {
            let name = field.name();
            name.is_empty()
                || name.len() > 128
                || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || !seen.insert(name)
                || !field.metadata().is_empty()
                || !match field.data_type() {
                    DataType::Boolean
                    | DataType::Utf8
                    | DataType::Int32
                    | DataType::Int64
                    | DataType::Float32
                    | DataType::Float64 => true,
                    DataType::FixedSizeList(child, n) => {
                        *child.data_type() == DataType::Float32 && (1..=4096).contains(n)
                    }
                    _ => false,
                }
        })
    {
        return Err("unsupported managed schema".into());
    }
    super::emit(&batch, batch.num_rows())
}
