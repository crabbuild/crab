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
