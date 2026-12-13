use super::*;

#[test]
fn extract_prefix_crab_xorbs() {
    assert_eq!(extract_prefix(".crab/xorbs/abcdef1234"), ".crab/xorbs/");
}

#[test]
fn extract_prefix_crab_shards() {
    assert_eq!(extract_prefix(".crab/shards/abcdef1234"), ".crab/shards/");
}

#[test]
fn extract_prefix_repo_path() {
    assert_eq!(extract_prefix("org/refs/heads/main"), "org/");
}

#[test]
fn parse_s3_inventory_csv_basic() {
    let csv = "\
Bucket,Key,Size,LastModifiedDate,StorageClass,ETag
my-bucket,.crab/xorbs/abc123,1048576,2026-01-15T00:00:00Z,STANDARD,\"etag1\"
my-bucket,.crab/shards/def456,2048,2026-01-15T00:00:00Z,STANDARD_IA,\"etag2\"
";
    let inventory = parse_s3_inventory_csv(csv.as_bytes(), "2026-01-15T12:00:00Z").expect("parse");

    assert_eq!(inventory.total_objects, 2);
    assert_eq!(inventory.total_bytes, 1_048_576 + 2048);
    assert!(inventory.per_prefix.contains_key(".crab/xorbs/"));
    assert!(inventory.per_prefix.contains_key(".crab/shards/"));
}

#[test]
fn parse_s3_inventory_csv_empty() {
    let csv = "Bucket,Key,Size,LastModifiedDate,StorageClass,ETag\n";
    let inventory = parse_s3_inventory_csv(csv.as_bytes(), "2026-01-15T12:00:00Z").expect("parse");
    assert_eq!(inventory.total_objects, 0);
    assert_eq!(inventory.total_bytes, 0);
}
