//! A Parquet reader restricted to the column chunks captured by Crab.
use std::{collections::BTreeMap, sync::Arc};

use bytes::{Buf, Bytes};
use datafusion::parquet::{
    arrow::arrow_reader::{
        ArrowReaderMetadata, ArrowReaderOptions, ParquetRecordBatchReaderBuilder,
    },
    errors::{ParquetError, Result as ParquetResult},
    file::{
        metadata::ParquetMetaDataReader,
        reader::{ChunkReader, Length},
    },
};

use super::{Result, frame};

pub(super) struct Ranges {
    size: u64,
    chunks: BTreeMap<u64, Bytes>,
}

fn missing() -> ParquetError {
    ParquetError::General("uncaptured Parquet range".into())
}

impl Length for Ranges {
    fn len(&self) -> u64 {
        self.size
    }
}

impl ChunkReader for Ranges {
    type T = bytes::buf::Reader<Bytes>;

    fn get_read(&self, start: u64) -> ParquetResult<Self::T> {
        Ok(self.suffix(start)?.reader())
    }

    fn get_bytes(&self, start: u64, length: usize) -> ParquetResult<Bytes> {
        let chunk = self.suffix(start)?;
        if length > chunk.len() {
            return Err(missing());
        }
        Ok(chunk.slice(..length))
    }
}

impl Ranges {
    fn suffix(&self, start: u64) -> ParquetResult<Bytes> {
        let (&base, chunk) = self
            .chunks
            .range(..=start)
            .next_back()
            .ok_or_else(missing)?;
        let offset = usize::try_from(start - base).map_err(|_| missing())?;
        if offset >= chunk.len() {
            return Err(missing());
        }
        Ok(chunk.slice(offset..))
    }

    pub(super) fn reader(
        mut bytes: Bytes,
    ) -> Result<(ParquetRecordBatchReaderBuilder<Self>, usize)> {
        let size = bytes.try_get_u64_le()?;
        let footer = frame(&mut bytes)?;
        let metadata = ParquetMetaDataReader::decode_metadata(&footer)?;
        let count = bytes.try_get_u32_le()? as usize;
        if count > metadata.num_row_groups() {
            return Err("invalid row group count".into());
        }
        let mut groups = Vec::with_capacity(count);
        let mut rows = 0usize;
        for _ in 0..count {
            let index = bytes.try_get_u32_le()? as usize;
            if index >= metadata.num_row_groups()
                || groups.last().is_some_and(|&last| index <= last)
            {
                return Err("invalid row group selection".into());
            }
            rows = rows
                .checked_add(usize::try_from(metadata.row_group(index).num_rows())?)
                .ok_or("too many rows")?;
            groups.push(index);
        }
        let mut chunks = BTreeMap::new();
        while !bytes.is_empty() {
            let offset = bytes.try_get_u64_le()?;
            let chunk = frame(&mut bytes)?;
            if offset > size
                || chunk.len() as u64 > size - offset
                || chunks.insert(offset, chunk).is_some()
            {
                return Err("invalid column chunk".into());
            }
        }
        // Never use the writer's embedded Arrow schema for field identity.
        let options = ArrowReaderOptions::new().with_skip_arrow_metadata(true);
        let metadata = ArrowReaderMetadata::try_new(Arc::new(metadata), options)?;
        let builder =
            ParquetRecordBatchReaderBuilder::new_with_metadata(Self { size, chunks }, metadata);
        Ok((builder.with_row_groups(groups), rows))
    }
}
