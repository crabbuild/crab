use super::*;

#[test]
fn detect_safetensors() {
    assert!(detect_format_hint("model.safetensors").is_some());
    assert_eq!(
        detect_format_hint("model.safetensors")
            .as_ref()
            .map(|h| h.format_name()),
        Some("safetensors"),
    );
}

#[test]
fn detect_parquet() {
    assert!(detect_format_hint("data.parquet").is_some());
    assert_eq!(
        detect_format_hint("data.parquet")
            .as_ref()
            .map(|h| h.format_name()),
        Some("parquet"),
    );
}

#[test]
fn detect_unknown_returns_none() {
    assert!(detect_format_hint("readme.md").is_none());
    assert!(detect_format_hint("model.bin").is_none());
    assert!(detect_format_hint("data.csv").is_none());
}

#[test]
fn safetensors_required_chunks_requests_first_segment() {
    let hint = SafetensorsHint;
    let chunks = hint.required_chunks(1_000_000, 10);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].version, FileVersion::Old);
    assert_eq!(chunks[0].segment_index, 0);
    assert_eq!(chunks[1].version, FileVersion::New);
    assert_eq!(chunks[1].segment_index, 0);
}

#[test]
fn safetensors_required_chunks_empty_for_zero_segments() {
    let hint = SafetensorsHint;
    assert!(hint.required_chunks(1_000_000, 0).is_empty());
}

#[test]
fn parquet_required_chunks_requests_last_segment() {
    let hint = ParquetHint;
    let chunks = hint.required_chunks(1_000_000, 10);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].version, FileVersion::Old);
    assert_eq!(chunks[0].segment_index, 9);
    assert_eq!(chunks[1].version, FileVersion::New);
    assert_eq!(chunks[1].segment_index, 9);
}

#[test]
fn parquet_required_chunks_empty_for_zero_segments() {
    let hint = ParquetHint;
    assert!(hint.required_chunks(1_000_000, 0).is_empty());
}

#[test]
fn safetensors_annotate_empty_on_no_data() {
    let hint = SafetensorsHint;
    assert!(hint.annotate(&[], &[(0, 100)]).is_empty());
}

#[test]
fn safetensors_annotate_empty_on_no_changes() {
    let hint = SafetensorsHint;
    let header = build_safetensors_header(&[("weight", 0, 1024)]);
    assert!(hint.annotate(&[header], &[]).is_empty());
}

#[test]
fn safetensors_annotate_with_overlapping_tensor() {
    let hint = SafetensorsHint;
    // Build a header with one tensor at data offsets [0, 1024].
    let header = build_safetensors_header(&[("layer.weight", 0, 1024)]);
    let header_len = {
        let hl = u64::from_le_bytes(header[..8].try_into().unwrap()) as u64;
        8 + hl
    };
    // Changed range overlaps with the tensor data region.
    let annotations = hint.annotate(&[header], &[(header_len, 512)]);
    assert_eq!(annotations.len(), 1);
    assert!(annotations[0].contains("layer.weight"));
    assert!(annotations[0].contains("modified"));
}

#[test]
fn safetensors_annotate_uses_available_side_for_deleted_file() {
    let hint = SafetensorsHint;
    let header = build_safetensors_header(&[("layer.weight", 0, 1024)]);
    let header_len = {
        let hl = u64::from_le_bytes(header[..8].try_into().unwrap()) as u64;
        8 + hl
    };
    let annotations = hint.annotate(&[header, Bytes::new()], &[(header_len, 512)]);
    assert_eq!(annotations.len(), 1);
    assert!(annotations[0].contains("layer.weight"));
}

#[test]
fn safetensors_annotate_no_overlap() {
    let hint = SafetensorsHint;
    let header = build_safetensors_header(&[("layer.weight", 0, 1024)]);
    let header_len = {
        let hl = u64::from_le_bytes(header[..8].try_into().unwrap()) as u64;
        8 + hl
    };
    // Changed range is entirely after the tensor data.
    let annotations = hint.annotate(&[header], &[(header_len + 2048, 100)]);
    assert!(annotations.is_empty());
}

#[test]
fn safetensors_graceful_on_malformed_data() {
    let hint = SafetensorsHint;
    let garbage = Bytes::from(vec![0u8; 4]);
    assert!(hint.annotate(&[garbage], &[(0, 100)]).is_empty());
}

#[test]
fn format_name_values() {
    assert_eq!(SafetensorsHint.format_name(), "safetensors");
    assert_eq!(ParquetHint.format_name(), "parquet");
}

/// Helper: build a minimal safetensors header blob.
fn build_safetensors_header(tensors: &[(&str, u64, u64)]) -> Bytes {
    let mut map = serde_json::Map::new();
    for &(name, start, end) in tensors {
        let mut tensor = serde_json::Map::new();
        tensor.insert("dtype".into(), serde_json::Value::String("F32".into()));
        tensor.insert(
            "shape".into(),
            serde_json::Value::Array(vec![serde_json::json!(256)]),
        );
        tensor.insert(
            "data_offsets".into(),
            serde_json::Value::Array(vec![serde_json::json!(start), serde_json::json!(end)]),
        );
        map.insert(name.to_string(), serde_json::Value::Object(tensor));
    }
    let json_bytes = serde_json::to_vec(&serde_json::Value::Object(map)).unwrap();
    let header_len = json_bytes.len() as u64;
    let mut buf = Vec::with_capacity(8 + json_bytes.len());
    buf.extend_from_slice(&header_len.to_le_bytes());
    buf.extend_from_slice(&json_bytes);
    Bytes::from(buf)
}
