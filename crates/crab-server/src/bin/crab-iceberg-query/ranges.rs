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
}

#[derive(Default)]
pub(super) struct File {
    size: u64,
    metadata: Option<ArrowReaderMetadata>,
    last: Option<usize>,
}

pub(super) struct Group {
    pub builder: ParquetRecordBatchReaderBuilder<Ranges>,
    pub rows: usize,
    pub deleted: Vec<usize>,
}

impl File {
    pub(super) fn group(&mut self, mut bytes: Bytes) -> Result<Group> {
        let size = bytes.try_get_u64_le()?;
        if size != 0 {
            let footer = frame(&mut bytes)?;
            let metadata = ParquetMetaDataReader::decode_metadata(&footer)?;
            // Only Iceberg field IDs establish logical column identity.
            let options = ArrowReaderOptions::new().with_skip_arrow_metadata(true);
            self.metadata = Some(ArrowReaderMetadata::try_new(Arc::new(metadata), options)?);
            self.size = size;
            self.last = None;
        }
        let metadata = self.metadata.as_ref().ok_or("missing file header")?;
        let index = bytes.try_get_u32_le()? as usize;
        if index >= metadata.metadata().num_row_groups()
            || self.last.is_some_and(|last| index <= last)
        {
            return Err("invalid row group selection".into());
        }
        self.last = Some(index);
        let rows = usize::try_from(metadata.metadata().row_group(index).num_rows())?;
        let count = bytes.try_get_u32_le()? as usize;
        if count > 100_000 || bytes.len() < count * 4 {
            return Err("invalid delete count".into());
        }
        let deleted: Vec<_> = (0..count).map(|_| bytes.get_u32_le() as usize).collect();
        if deleted.windows(2).any(|w| w[0] >= w[1]) || deleted.last().is_some_and(|i| *i >= rows) {
            return Err("invalid delete positions".into());
        }
        let mut chunks = BTreeMap::new();
        while !bytes.is_empty() {
            let offset = bytes.try_get_u64_le()?;
            let chunk = frame(&mut bytes)?;
            if offset > self.size
                || chunk.len() as u64 > self.size - offset
                || chunks.insert(offset, chunk).is_some()
            {
                return Err("invalid column chunk".into());
            }
        }
        let builder = ParquetRecordBatchReaderBuilder::new_with_metadata(
            Ranges {
                size: self.size,
                chunks,
            },
            metadata.clone(),
        )
        .with_row_groups(vec![index]);
        Ok(Group {
            builder,
            rows,
            deleted,
        })
    }
}
