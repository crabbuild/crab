use super::*;
use std::str::FromStr;

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).expect("valid decimal")
}

fn make_schedule() -> ResolvedPriceSchedule {
    ResolvedPriceSchedule {
        gb_month_usd: dec("0.023"),
        put_per_k_ops_usd: dec("0.005"),
        get_per_k_ops_usd: dec("0.0004"),
        list_per_k_ops_usd: dec("0.005"),
        head_per_k_ops_usd: dec("0.0004"),
        retrieval_per_gb_usd: dec("0.0"),
        min_retention_days: 0,
        min_object_size_bytes: 0,
        egress_per_gb_usd: dec("0.09"),
    }
}

#[test]
fn override_replaces_specified_fields() {
    let mut schedule = make_schedule();
    let over = ClassOverride {
        gb_month_usd: Some(dec("0.015")),
        retrieval_per_gb_usd: Some(dec("0.01")),
        ..Default::default()
    };

    apply_override(&mut schedule, &over);

    assert_eq!(schedule.gb_month_usd, dec("0.015"));
    assert_eq!(schedule.retrieval_per_gb_usd, dec("0.01"));
    // Unspecified fields unchanged.
    assert_eq!(schedule.put_per_k_ops_usd, dec("0.005"));
    assert_eq!(schedule.egress_per_gb_usd, dec("0.09"));
}

#[test]
fn override_empty_changes_nothing() {
    let mut schedule = make_schedule();
    let original = schedule.clone();
    let over = ClassOverride::default();

    apply_override(&mut schedule, &over);

    assert_eq!(schedule.gb_month_usd, original.gb_month_usd);
    assert_eq!(schedule.put_per_k_ops_usd, original.put_per_k_ops_usd);
}

#[test]
fn merge_tables_applies_override() {
    let embedded = vec![(
        "aws".to_string(),
        "us-east-1".to_string(),
        "Standard".to_string(),
        make_schedule(),
    )];

    let yaml = r#"
version: "custom-2026"
providers:
  aws:
    regions:
      us-east-1:
        classes:
          Standard:
            gb_month_usd: "0.018"
"#;
    let override_file: OverrideFile = serde_yaml::from_str(yaml).expect("parse");
    let resolved = merge_tables(&embedded, &override_file);

    let entry = resolved
        .lookup("aws", "us-east-1", "Standard")
        .expect("lookup");
    assert_eq!(entry.gb_month_usd, dec("0.018"));
    // Unoverridden field preserved.
    assert_eq!(entry.put_per_k_ops_usd, dec("0.005"));
}

#[test]
fn merge_tables_missing_region_inherits() {
    let embedded = vec![(
        "aws".to_string(),
        "eu-west-1".to_string(),
        "Standard".to_string(),
        make_schedule(),
    )];

    let yaml = r#"
providers:
  aws:
    regions:
      us-east-1:
        classes:
          Standard:
            gb_month_usd: "0.018"
"#;
    let override_file: OverrideFile = serde_yaml::from_str(yaml).expect("parse");
    let resolved = merge_tables(&embedded, &override_file);

    // eu-west-1 not in override, so it inherits embedded values.
    let entry = resolved
        .lookup("aws", "eu-west-1", "Standard")
        .expect("lookup");
    assert_eq!(entry.gb_month_usd, dec("0.023"));
}

#[test]
fn from_embedded_only_preserves_all() {
    let embedded = vec![
        (
            "aws".to_string(),
            "us-east-1".to_string(),
            "Standard".to_string(),
            make_schedule(),
        ),
        (
            "gcs".to_string(),
            "us-central1".to_string(),
            "Standard".to_string(),
            make_schedule(),
        ),
    ];

    let resolved = from_embedded_only(&embedded, "2026-03-01");
    assert_eq!(resolved.embedded_version, "2026-03-01");
    assert_eq!(resolved.entries.len(), 2);
}

#[test]
fn resolved_table_lookup_missing_returns_none() {
    let resolved = from_embedded_only(&[], "2026-03-01");
    assert!(resolved.lookup("aws", "us-east-1", "Standard").is_none());
}

#[test]
fn decimal_math_no_drift() {
    // Verify that Decimal arithmetic doesn't introduce floating-point drift.
    let a = dec("0.023");
    let b = dec("100_000");
    let result = a * b;
    assert_eq!(result, dec("2300.000"));

    // Presentation rounding.
    let display_2 = format!("{:.2}", result);
    assert_eq!(display_2, "2300.00");

    let display_6 = format!("{:.6}", result);
    assert_eq!(display_6, "2300.000000");
}

#[test]
fn version_stamping_in_resolved_table() {
    let embedded = vec![(
        "aws".to_string(),
        "us-east-1".to_string(),
        "Standard".to_string(),
        make_schedule(),
    )];

    let yaml = r#"
version: "contract-2026-Q2"
providers: {}
"#;
    let override_file: OverrideFile = serde_yaml::from_str(yaml).expect("parse");
    let resolved = merge_tables(&embedded, &override_file);

    assert_eq!(
        resolved.override_version,
        Some("contract-2026-Q2".to_string())
    );
}
