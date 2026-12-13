use axum::http::HeaderValue;
use crab_xet::hash::compute_data_hash;

use super::*;

fn meta(uncompressed_len: u32) -> ChunkMeta {
    ChunkMeta {
        hash: MerkleHash::default(),
        offset: 0,
        compressed_len: uncompressed_len,
        uncompressed_len,
        scheme: crab_xet::xorb::format::CompressionScheme::None,
    }
}

fn segment(xorb: MerkleHash, start: u32, end: u32, bytes: u32) -> FileDataSequenceEntry {
    FileDataSequenceEntry::new(xorb, bytes, start, end)
}

#[test]
fn a_range_keeps_only_the_chunks_it_overlaps() {
    let xorb = compute_data_hash(b"xorb");
    let chunks = HashMap::from([(xorb, Arc::from(vec![meta(10), meta(10), meta(10)]))]);
    let segments = [segment(xorb, 0, 3, 30)];
    let (offset, terms) = plan(&segments, &chunks, &(12..18)).unwrap();
    assert_eq!((offset, terms), (2, vec![(xorb, 1, 2, 10)]));
}

#[test]
fn touching_chunk_ranges_merge_into_one_fetch() {
    let xorb = compute_data_hash(b"xorb");
    let merged = merged(&[(xorb, 0, 2, 0), (xorb, 2, 3, 0), (xorb, 5, 6, 0)]);
    assert_eq!(merged[&xorb], vec![(0, 3), (5, 6)]);
}

#[tokio::test]
async fn v2_streams_disjoint_ranges_as_multipart_and_refuses_unspecified_bytes() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let path = ObjectPath::from("xorb");
    let data = b"abc";
    store.put(&path, Bytes::from_static(data)).await.unwrap();
    let metas: Arc<[ChunkMeta]> = data
        .iter()
        .enumerate()
        .map(|(i, byte)| ChunkMeta {
            hash: compute_data_hash(&[*byte]),
            offset: i as u32,
            ..meta(1)
        })
        .collect::<Vec<_>>()
        .into();
    let offsets = frame_offsets(&metas);
    let advertised = || {
        vec![
            (0..1, frame_range(&offsets, 0, 1)),
            (2..3, frame_range(&offsets, 2, 3)),
        ]
    };
    let mut headers = HeaderMap::new();
    headers.insert(header::RANGE, HeaderValue::from_static("bytes=0-26"));
    assert!(requested_frames(&headers, advertised()).is_none());
    headers.insert(header::RANGE, HeaderValue::from_static("bytes=18-26"));
    let single = requested_frames(&headers, advertised()).unwrap();
    assert_eq!(single[0].0, 2..3);
    headers.insert(header::RANGE, HeaderValue::from_static("bytes=0-8,18-26"));
    let selected = requested_frames(&headers, advertised()).unwrap();
    let response = multirange_response(store, path, Arc::clone(&metas), selected, offsets[3]);
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    let boundary = response.headers()[header::CONTENT_TYPE]
        .to_str()
        .unwrap()
        .strip_prefix("multipart/byteranges; boundary=")
        .unwrap()
        .to_owned();
    let body = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    let mut expected = Vec::new();
    for (i, byte) in [(0, b'a'), (2, b'c')] {
        let first = offsets[i];
        let last = offsets[i + 1] - 1;
        expected.extend(format!(
            "--{boundary}\r\nContent-Type: application/octet-stream\r\nContent-Range: bytes {first}-{last}/27\r\n\r\n"
        ).as_bytes());
        expected.extend(frames::frames(&metas[i..i + 1], &[byte]).unwrap());
        expected.extend(b"\r\n");
    }
    expected.extend(format!("--{boundary}--\r\n").as_bytes());
    assert_eq!(body.as_ref(), expected);
}
