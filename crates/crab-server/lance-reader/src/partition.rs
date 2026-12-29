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
