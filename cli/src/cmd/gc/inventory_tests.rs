use super::*;

fn manifest() -> StrictInventoryManifest {
    StrictInventoryManifest {
        schema_version: INVENTORY_SCHEMA_VERSION,
        provider: "s3".to_owned(),
        bucket: "bucket".to_owned(),
        prefix: ".crab/xorbs/".to_owned(),
        report_id: "report-1".to_owned(),
        generated_at_unix_ms: 1_000,
        member_count: 1,
        row_count: 1,
        digest: "d".repeat(64),
        complete: true,
        schema: "strict-csv-v1".to_owned(),
    }
}

fn row() -> StrictInventoryRow {
    StrictInventoryRow {
        key: ".crab/xorbs/aa/hash".to_owned(),
        size: 10,
        last_modified_unix_ms: 900,
        etag: Some("etag".to_owned()),
        version: None,
        delete_marker: false,
    }
}

#[test]
fn strict_contract_accepts_matching_complete_report() {
    let contract = StrictInventoryContract::new(
        manifest(),
        "s3",
        "bucket",
        ".crab/xorbs/",
        Duration::from_secs(10),
        UNIX_EPOCH + Duration::from_millis(2_000),
    )
    .unwrap();
    contract.validate_row(&row()).unwrap();
}

#[test]
fn strict_contract_rejects_incomplete_or_stale_report() {
    let mut incomplete = manifest();
    incomplete.complete = false;
    assert!(
        StrictInventoryContract::new(
            incomplete,
            "s3",
            "bucket",
            ".crab/xorbs/",
            Duration::from_secs(10),
            UNIX_EPOCH + Duration::from_millis(2_000),
        )
        .is_err()
    );

    let stale = StrictInventoryContract::new(
        manifest(),
        "s3",
        "bucket",
        ".crab/xorbs/",
        Duration::from_millis(500),
        UNIX_EPOCH + Duration::from_millis(2_000),
    );
    assert!(stale.is_err());
}

#[test]
fn strict_contract_rejects_scope_identity_and_delete_markers() {
    let contract = StrictInventoryContract::new(
        manifest(),
        "s3",
        "bucket",
        ".crab/xorbs/",
        Duration::from_secs(10),
        UNIX_EPOCH + Duration::from_millis(2_000),
    )
    .unwrap();
    let mut outside = row();
    outside.key = ".crab/shards/aa/hash".to_owned();
    assert!(contract.validate_row(&outside).is_err());
    let mut marker = row();
    marker.delete_marker = true;
    assert!(contract.validate_row(&marker).is_err());
    let mut identity = row();
    identity.etag = None;
    assert!(contract.validate_row(&identity).is_err());
}

#[test]
fn strict_rows_reject_duplicate_identity() {
    let contract = StrictInventoryContract::new(
        manifest(),
        "s3",
        "bucket",
        ".crab/xorbs/",
        Duration::from_secs(10),
        UNIX_EPOCH + Duration::from_millis(2_000),
    )
    .unwrap();
    let mut rows = StrictInventoryRows::default();
    rows.push(&contract, row()).unwrap();
    assert!(rows.push(&contract, row()).is_err());
}

#[test]
fn cost_inventory_source_is_not_destructive() {
    assert!(require_destructive_provider_support("s3", "csv").is_err());
}
