//! An independent IPC stream per frame. Do not fetch more input while
//! the coordinator is persisting a full chunk.
use super::*;
use datafusion::arrow::{datatypes::Schema, record_batch::RecordBatch};
use scan_plan::{MAX_PAGES, PAGE, PAGE_ROWS};

fn encode(schema: &Schema, batch: Option<&RecordBatch>) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut writer = StreamWriter::try_new(ResultBuffer(&mut out), schema)?;
    if let Some(batch) = batch {
        writer.write(batch)?;
    }
    writer.finish()?;
    drop(writer);
    Ok(out)
}

fn page(schema: &Schema, batch: &RecordBatch, offset: usize) -> Result<(usize, Vec<u8>)> {
    let mut take = PAGE_ROWS.min(batch.num_rows() - offset);
    loop {
        let result = encode(schema, Some(&batch.slice(offset, take)));
        match result {
            Ok(bytes) if take == 1 || bytes.len() <= 1 << 20 => return Ok((take, bytes)),
            Err(e) if take == 1 || classify(e.as_ref()) != WorkerFailure::ResultLimit => {
                return Err(e);
            }
            _ => take /= 2,
        }
    }
}

pub(super) async fn send(query: Query) -> Result<Vec<u8>> {
    let (stream, lineage) = rows(query).await?;
    send_rows(stream, lineage).await
}

pub(super) async fn send_rows(
    mut stream: datafusion::physical_plan::SendableRecordBatchStream,
    lineage: Option<String>,
) -> Result<Vec<u8>> {
    let mut schema = stream.schema();
    if let Some(lineage) = lineage {
        Arc::make_mut(&mut schema)
            .metadata
            .insert("crab.lineage".into(), lineage);
    }
    let mut pages = 0u32;
    let mut rows = 0u32;
    let mut bytes = 0u64;
    let mut emit = |count: usize, frame: Vec<u8>| -> Result<()> {
        if pages as usize >= MAX_PAGES || frame.len() > scan_plan::FRAME_BYTES {
            return Err(WorkerFailure::ResultLimit.into());
        }
        {
            let mut out = std::io::stdout().lock();
            out.write_all(&[PAGE])?;
            out.write_all(&pages.to_le_bytes())?;
            out.write_all(&(count as u32).to_le_bytes())?;
            out.write_all(&(frame.len() as u32).to_le_bytes())?;
            out.write_all(&frame)?;
            out.flush()?;
        }
        receive(0)?;
        pages += 1;
        rows += count as u32;
        bytes += frame.len() as u64;
        Ok(())
    };
    let mut empty = true;
    while let Some(batch) = stream.try_next().await? {
        let mut offset = 0;
        while offset < batch.num_rows() {
            let (count, frame) = page(&schema, &batch, offset)?;
            emit(count, frame)?;
            offset += count;
            empty = false;
        }
    }
    if empty {
        emit(0, encode(&schema, None)?)?;
    }
    let mut footer = Vec::with_capacity(16);
    footer.extend(pages.to_le_bytes());
    footer.extend(rows.to_le_bytes());
    footer.extend(bytes.to_le_bytes());
    Ok(footer)
}
