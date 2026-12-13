//! Bind live manifest ranges to the descriptors in their shared Puffin file.

use std::{collections::BTreeMap, io::Read};

use bytes::Bytes;
use crab_metadata::iceberg_avro::ParseResult;
use crab_storage::Store;
use lz4_flex::frame::FrameDecoder;
use serde::Deserialize;

use super::{CatalogError, Vector, invalid, physical, source::Source};

const MAGIC: &[u8] = b"PFA1";
const LIMIT: u64 = 4 << 20;

#[derive(Deserialize)]
struct Metadata {
    blobs: Vec<Blob>,
    #[serde(default, rename = "properties")]
    _properties: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Blob {
    #[serde(rename = "type")]
    kind: String,
    #[serde(rename = "fields")]
    _fields: Vec<i32>,
    snapshot_id: i64,
    sequence_number: i64,
    offset: u64,
    length: u64,
    #[serde(default, deserialize_with = "codec")]
    compression_codec: Option<String>,
    #[serde(default)]
    properties: Properties,
}

// A present compression-codec must be a string, even on a non-DV blob.
fn codec<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<String>, D::Error> {
    String::deserialize(de).map(Some)
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Properties {
    referenced_data_file: Option<String>,
    cardinality: Option<String>,
    #[serde(flatten)]
    other: BTreeMap<String, String>,
}

pub(super) struct File {
    start: u64,
    tail: Bytes,
    blobs: Vec<Blob>,
}

impl File {
    pub(super) async fn load(
        store: &Store,
        source: &Source,
        vector: &Vector,
    ) -> Result<Self, CatalogError> {
        let location = &vector.location;
        let size = vector.file_size;
        let bad = || invalid(location, "Invalid Puffin deletion vector file");
        if size < 20 {
            return Err(bad());
        }
        let read = |range| source.read(store, location, range);
        let start = size.saturating_sub(physical::TAIL);
        let tail = read(start..size).await?;
        let header = if start == 0 {
            tail.slice(..4)
        } else {
            read(0..4).await?
        };
        if header != MAGIC || !tail.ends_with(MAGIC) {
            return Err(bad());
        }
        let trailer = &tail[tail.len() - 12..];
        let len = u64::from(u32::from_le_bytes(
            trailer[..4].try_into().map_err(|_| bad())?,
        ));
        let flags = u32::from_le_bytes(trailer[4..8].try_into().map_err(|_| bad())?);
        if len > LIMIT || len > size - 20 || flags > 1 {
            return Err(bad());
        }
        let offset = size - len - 16;
        let footer = if offset < start {
            let mut bytes = Vec::with_capacity(len as usize + 4);
            bytes.extend_from_slice(&read(offset..start).await?);
            bytes.extend_from_slice(&tail[..tail.len() - 12]);
            Bytes::from(bytes)
        } else {
            tail.slice((offset - start) as usize..tail.len() - 12)
        };
        let blobs = physical::decode(location, move || decode(&footer, flags == 1, offset)).await?;
        Ok(Self { start, tail, blobs })
    }

    pub(super) async fn read(
        &self,
        store: &Store,
        source: &Source,
        target: &str,
        vector: &Vector,
    ) -> Result<Bytes, CatalogError> {
        let offset = vector.range.start;
        let index = self.blobs.binary_search_by_key(&offset, |b| b.offset);
        if !index.is_ok_and(|i| {
            let blob = &self.blobs[i];
            blob.kind == "deletion-vector-v1"
                && blob.length == vector.size()
                && blob.snapshot_id == -1
                && blob.sequence_number == -1
                && blob.compression_codec.is_none()
                && !blob.properties.other.contains_key("compression-codec")
                && blob.properties.referenced_data_file.as_deref() == Some(target)
                && blob
                    .properties
                    .cardinality
                    .as_ref()
                    .and_then(|s| s.parse::<u64>().ok())
                    == Some(vector.cardinality)
        }) {
            return Err(invalid(
                &vector.location,
                "Puffin deletion vector disagrees with manifest",
            ));
        }
        if offset >= self.start {
            return Ok(self
                .tail
                .slice((offset - self.start) as usize..(vector.range.end - self.start) as usize));
        }
        source
            .read(store, &vector.location, vector.range.clone())
            .await
    }
}

fn decode(footer: &[u8], compressed: bool, offset: u64) -> ParseResult<Vec<Blob>> {
    let payload = footer
        .strip_prefix(MAGIC)
        .ok_or("Missing Puffin footer magic")?;
    let mut bytes = Vec::new();
    let payload = if compressed {
        if payload.len() < 15 || !payload.starts_with(&[4, 34, 77, 24]) || payload[4] & 8 == 0 {
            return Err("Puffin requires LZ4 with content size".into());
        }
        let len = u64::from_le_bytes(payload[6..14].try_into()?);
        if len > LIMIT {
            return Err("Oversized Puffin footer".into());
        }
        let mut frame = FrameDecoder::new(ExactFrame(payload));
        let actual = frame.by_ref().take(len + 1).read_to_end(&mut bytes)?;
        if actual as u64 != len || !frame.into_inner().0.is_empty() {
            return Err("Invalid Puffin LZ4 frame length".into());
        }
        &bytes[..]
    } else {
        payload
    };
    let Metadata { mut blobs, .. } = serde_json::from_slice(payload)?;
    blobs.sort_unstable_by_key(|blob| blob.offset);
    let mut end = 4;
    for blob in &blobs {
        if blob.offset < end
            || blob.offset > offset
            || blob.length > offset - blob.offset
            || blob.length == 0
        {
            return Err("Invalid or overlapping Puffin blob range".into());
        }
        end = blob.offset + blob.length;
    }
    Ok(blobs)
}

// FrameDecoder treats EOF while reading a block header as clean EOF.
// Require an actual end marker even when all expected bytes were decoded.
struct ExactFrame<'a>(&'a [u8]);
impl Read for ExactFrame<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.0.is_empty() && !buf.is_empty() {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        self.0.read(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::super::key;
    use super::*;
    use crab_storage::StoreLayout;
    use lz4_flex::frame::{FrameEncoder, FrameInfo};
    use std::io::Write;
    use uuid::Uuid;

    #[test]
    fn compressed_footer_requires_exactly_one_complete_bounded_frame() {
        let payload = br#"{"blobs":[]}"#;
        let info = FrameInfo::new().content_size(Some(payload.len() as u64));
        let mut encoder = FrameEncoder::with_frame_info(info, MAGIC.to_vec());
        encoder.write_all(payload).unwrap();
        let mut footer = encoder.finish().unwrap();
        assert!(decode(&footer, true, 4).unwrap().is_empty());
        for end in 0..footer.len() {
            assert!(
                decode(&footer[..end], true, 4).is_err(),
                "truncated at {end}"
            );
        }
        footer.extend_from_within(4..);
        assert!(decode(&footer, true, 4).is_err());
    }

    #[tokio::test]
    async fn shared_file_reads_only_missing_ranges_and_checks_each_binding() {
        use crab_storage::StorageReadKind;
        use object_store::memory::InMemory;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let repository = Uuid::new_v4();
        let root = super::super::tree::table_location(repository, Uuid::new_v4());
        let location = format!("{root}/data/deletes.puffin");
        let target = format!("{root}/data/rows.parquet");
        for (padding, requests) in [(0, 1), (70_000, 4)] {
            let reads = Arc::new(AtomicUsize::new(0));
            let counter = reads.clone();
            let store = Store::new(Arc::new(InMemory::new())).with_read_request_observer(Arc::new(
                move |kind| {
                    assert_eq!(
                        kind,
                        if padding == 0 {
                            StorageReadKind::Get
                        } else {
                            StorageReadKind::Range
                        }
                    );
                    counter.fetch_add(1, Ordering::Relaxed);
                },
            ));
            let layout = StoreLayout::new(store, "tables".into());
            let path = key(repository, &layout, &root, &location).unwrap();
            let mut bytes = b"PFA1read".to_vec();
            bytes.extend_from_slice(MAGIC);
            let footer = serde_json::to_vec(&serde_json::json!({
                "properties":{"padding":"a".repeat(padding)},
                "blobs":[{"type":"deletion-vector-v1","fields":[2147483645],"snapshot-id":-1,
                    "sequence-number":-1,"offset":4,"length":4,
                    "properties":{"referenced-data-file":target,"cardinality":"2"}}]
            }))
            .unwrap();
            bytes.extend_from_slice(&footer);
            bytes.extend_from_slice(&(footer.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&[0; 4]);
            bytes.extend_from_slice(MAGIC);
            let mut v = Vector {
                location: location.clone(),
                file_size: bytes.len() as u64,
                range: 4..8,
                cardinality: 2,
            };
            layout.store().put(&path, bytes.into()).await.unwrap();
            let source = Source::new(layout.store(), path, v.file_size);
            let file = File::load(layout.store(), &source, &v).await.unwrap();
            let read =
                async |vector: &Vector| file.read(layout.store(), &source, &target, vector).await;
            assert_eq!(read(&v).await.unwrap(), b"read"[..]);
            v.cardinality = 1;
            assert!(read(&v).await.is_err());
            v.cardinality = 2;
            v.range.end -= 1;
            assert!(read(&v).await.is_err());
            assert_eq!(reads.load(Ordering::Relaxed), requests);
        }
    }

    #[test]
    fn shared_descriptors_can_be_reordered_but_must_fit_before_the_footer() {
        let blob = |offset| {
            serde_json::json!({"type":"deletion-vector-v1","fields":[2147483645],"snapshot-id":-1,
            "sequence-number":-1,"offset":offset,"length":31})
        };
        for (offset, valid) in [
            (3, false),
            (4, false),
            (34, false),
            (35, true),
            (36, false),
            (u64::MAX, false),
        ] {
            let mut footer = MAGIC.to_vec();
            serde_json::to_writer(
                &mut footer,
                &serde_json::json!({"blobs":[blob(offset),blob(4)]}),
            )
            .unwrap();
            assert_eq!(decode(&footer, false, 66).is_ok(), valid, "offset {offset}");
        }
    }
}
