//! Validate Parquet pages before a v3 publication can reuse the file's receipt.

use std::{
    io::{self, Read},
    ops::Range,
    sync::Arc,
};

use bytes::{Buf, Bytes};
use crab_metadata::iceberg_avro::ParseResult;
use crab_storage::Store;
use parquet::{
    column::reader::{ColumnReader::*, ColumnReaderImpl, get_column_reader},
    data_type::DataType,
    errors::{ParquetError, Result as ParquetResult},
    file::{
        metadata::ParquetMetaData,
        reader::{ChunkReader, Length},
        serialized_reader::SerializedPageReader,
    },
};
use parquet_format_safe::{PageHeader, PageType, thrift::protocol::TCompactInputProtocol};
use tokio::sync::{mpsc, oneshot};

use super::{CatalogError, LIMIT, Source, decode};

const WINDOW: u64 = 8 << 20;
const HEADER: usize = 1 << 20;

#[derive(Default)]
pub(super) struct Window {
    start: u64,
    bytes: Bytes,
}

impl Window {
    pub(super) fn get(&self, range: &Range<u64>) -> Option<Bytes> {
        let start = range.start.checked_sub(self.start)?;
        let end = range.end.checked_sub(self.start)?;
        (end <= self.bytes.len() as u64).then(|| self.bytes.slice(start as usize..end as usize))
    }
}

// Keep storage futures on the async caller. Cancelling publication drops
// the channel and stops the blocking decoder at its next range request.
type Fetch = (Range<u64>, oneshot::Sender<Bytes>);

pub(super) async fn verify(
    store: &Store,
    object: &Source,
    location: &str,
    metadata: ParquetMetaData,
    tail: Bytes,
) -> Result<Window, CatalogError> {
    let (tx, mut rx) = mpsc::channel::<Fetch>(1);
    let size = object.size;
    let scan = decode(location, move || {
        let input = Arc::new(Input { size, tx });
        for group in metadata.row_groups() {
            let rows = usize::try_from(group.num_rows())?;
            for column in group.columns() {
                let levels = usize::try_from(column.num_values())?;
                let desc = column.column_descr_ptr();
                // read_records must materialize a complete repeated record.
                if desc.max_rep_level() > 0 && levels > 4 << 20 {
                    return Err("Too many nested Parquet levels in one column chunk".into());
                }
                let pages = SerializedPageReader::new(input.clone(), column, rows, None)?;
                match get_column_reader(desc, Box::new(pages)) {
                    BoolColumnReader(r) => check(r, rows, levels),
                    Int32ColumnReader(r) => check(r, rows, levels),
                    Int64ColumnReader(r) => check(r, rows, levels),
                    Int96ColumnReader(r) => check(r, rows, levels),
                    FloatColumnReader(r) => check(r, rows, levels),
                    DoubleColumnReader(r) => check(r, rows, levels),
                    ByteArrayColumnReader(r) => check(r, rows, levels),
                    FixedLenByteArrayColumnReader(r) => check(r, rows, levels),
                }?;
            }
        }
        Ok(())
    });
    let serve = async {
        let mut window = Window {
            start: size - tail.len() as u64,
            bytes: tail,
        };
        while let Some((range, reply)) = rx.recv().await {
            if window.get(&range).is_none() {
                let end = range.end.max(range.start + WINDOW).min(size);
                window.start = range.start;
                window.bytes = object.read(store, location, range.start..end).await?;
            }
            let bytes = window
                .get(&range)
                .ok_or_else(|| super::invalid(location, "Truncated Parquet page"))?;
            let _ = reply.send(bytes);
        }
        Ok(window)
    };
    let ((), window) = tokio::try_join!(scan, serve)?;
    Ok(window)
}

fn check<T: DataType>(
    mut reader: ColumnReaderImpl<T>,
    mut rows: usize,
    mut levels: usize,
) -> ParseResult<()> {
    let (mut defs, mut reps, mut values) = (Vec::new(), Vec::new(), Vec::new());
    loop {
        let (count, _, decoded) =
            reader.read_records(4096, Some(&mut defs), Some(&mut reps), &mut values)?;
        if count == 0 {
            if rows != 0 || levels != 0 || decoded != 0 {
                return Err("Parquet pages end before declared row or value count".into());
            }
            return Ok(());
        }
        rows = rows.checked_sub(count).ok_or("Excess Parquet rows")?;
        levels = levels.checked_sub(decoded).ok_or("Excess Parquet values")?;
        defs.clear();
        reps.clear();
        values.clear();
    }
}

struct Input {
    size: u64,
    tx: mpsc::Sender<Fetch>,
}

impl Length for Input {
    fn len(&self) -> u64 {
        self.size
    }
}

impl ChunkReader for Input {
    type T = Header;

    fn get_read(&self, start: u64) -> ParquetResult<Header> {
        let length = self.size.saturating_sub(start).min(HEADER as u64);
        Ok(Header(self.get_bytes(start, length as usize)?, false))
    }

    fn get_bytes(&self, start: u64, length: usize) -> ParquetResult<Bytes> {
        let end = start
            .checked_add(length as u64)
            .filter(|end| *end <= self.size && length as u64 <= LIMIT)
            .ok_or_else(|| ParquetError::General("Invalid Parquet page range".into()))?;
        let (tx, rx) = oneshot::channel();
        let cancelled = || ParquetError::General("Parquet scan cancelled".into());
        self.tx
            .blocking_send((start..end, tx))
            .map_err(|_| cancelled())?;
        rx.blocking_recv().map_err(|_| cancelled())
    }
}

// parquet-rs allocates from the page header before exposing the decoded
// page. Check the compact Thrift fields first, including for nested lookahead.
struct Header(Bytes, bool);

impl Read for Header {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if !self.1 {
            let header = PageHeader::read_from_in_protocol(&mut TCompactInputProtocol::new(
                self.0.as_ref(),
                HEADER,
            ))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            let count = match header.type_ {
                PageType::DICTIONARY_PAGE => header.dictionary_page_header.map(|h| h.num_values),
                PageType::DATA_PAGE => header.data_page_header.map(|h| h.num_values),
                PageType::DATA_PAGE_V2 => header
                    .data_page_header_v2
                    .filter(|h| {
                        (0..=h.num_values).contains(&h.num_nulls)
                            && (0..=h.num_values).contains(&h.num_rows)
                    })
                    .map(|h| h.num_values),
                _ => None,
            };
            if !(0..=LIMIT as i32).contains(&header.uncompressed_page_size)
                || !(0..=LIMIT as i32).contains(&header.compressed_page_size)
                || !count.is_some_and(|n| (0..=4 << 20).contains(&n))
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Invalid or oversized Parquet page",
                ));
            }
            self.1 = true;
        }
        let n = self.0.len().min(out.len());
        self.0.copy_to_slice(&mut out[..n]);
        Ok(n)
    }
}
