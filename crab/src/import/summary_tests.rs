use super::*;

#[test]
fn extension_of_lowercases_and_tolerates_missing() {
    assert_eq!(extension_of("a/b/c.BIN").as_deref(), Some("bin"));
    assert_eq!(extension_of("noext").as_deref(), None);
    assert_eq!(extension_of("dot.").as_deref(), None);
    assert_eq!(extension_of(".hidden").as_deref(), Some("hidden"));
}

#[test]
fn extension_histogram_groups_by_extension_and_sums_bytes() {
    let entries = vec![
        ("a.bin", 100u64),
        ("b.bin", 200),
        ("c.txt", 50),
        ("no-ext", 25),
        ("d.Bin", 75),
    ];
    let hist = build_extension_histogram(entries.iter().map(|(p, s)| (*p, *s)));

    // BTreeMap is ordered: "" < "bin" < "txt".
    assert_eq!(hist.len(), 3);
    assert_eq!(hist[0].extension, "");
    assert_eq!(hist[0].count, 1);
    assert_eq!(hist[0].total_bytes, 25);
    assert_eq!(hist[1].extension, "bin");
    assert_eq!(hist[1].count, 3);
    assert_eq!(hist[1].total_bytes, 375);
    assert_eq!(hist[2].extension, "txt");
    assert_eq!(hist[2].count, 1);
    assert_eq!(hist[2].total_bytes, 50);
}

#[test]
fn import_summary_serializes_dry_run_with_plan() {
    let summary = ImportSummary {
        source_url: "s3://src/".into(),
        target_url: "s3://dst/".into(),
        versioning: SummaryVersioning::Flat,
        dry_run: true,
        plan: Some(ImportPlanSummary {
            files_total: 3,
            bytes_total: 1024,
            same_bucket: false,
            planned_commit_count: 1,
            versioning: SummaryVersioning::Flat,
            ..Default::default()
        }),
        branch: "main".into(),
        ..Default::default()
    };
    let json = serde_json::to_value(&summary).unwrap();
    assert_eq!(json["dry_run"], true);
    assert_eq!(json["plan"]["files_total"], 3);
    assert_eq!(json["plan"]["planned_commit_count"], 1);
    assert_eq!(json["versioning"], "flat");
}

#[test]
fn import_summary_omits_dry_run_when_false() {
    let summary = ImportSummary {
        source_url: "s3://src/".into(),
        target_url: "s3://dst/".into(),
        versioning: SummaryVersioning::Versioned,
        branch: "main".into(),
        ..Default::default()
    };
    let json = serde_json::to_value(&summary).unwrap();
    // skip_serializing_if = Not::not keeps the field out of
    // the JSON when false.
    assert!(json.get("dry_run").is_none());
    assert!(json.get("plan").is_none());
    assert!(json.get("lfs_resolved").is_none());
    assert!(json.get("lfs_skipped").is_none());
    assert!(json.get("lfs_failed").is_none());
}

#[test]
fn import_summary_serializes_nonzero_lfs_counts() {
    let summary = ImportSummary {
        source_url: "s3://src/".into(),
        target_url: "s3://dst/".into(),
        versioning: SummaryVersioning::Flat,
        branch: "main".into(),
        lfs_resolved: 2,
        lfs_skipped: 1,
        lfs_failed: 1,
        ..Default::default()
    };
    let json = serde_json::to_value(&summary).unwrap();
    assert_eq!(json["lfs_resolved"], 2);
    assert_eq!(json["lfs_skipped"], 1);
    assert_eq!(json["lfs_failed"], 1);
}
