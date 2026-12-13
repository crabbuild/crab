use super::*;
use crate::tier::provider::{Provider, TierPlan, TierRule, Transition};

/// Helper to render a plan and return the XML as a string.
fn render_xml(plan: &TierPlan) -> String {
    let rendered = render(plan).expect("render should succeed");
    assert_eq!(rendered.format, Format::Xml);
    String::from_utf8(rendered.body).expect("XML should be valid UTF-8")
}

fn ia_transition(days: u32) -> Transition {
    Transition {
        days,
        to_class: StorageClass::S3StandardIa,
    }
}

fn glacier_transition(days: u32) -> Transition {
    Transition {
        days,
        to_class: StorageClass::S3GlacierFlexibleRetrieval,
    }
}

// ── Snapshot: basic IA transition ───────────────────────────────

#[test]
fn snapshot_basic_ia_transition() {
    let plan = TierPlan {
        provider: Provider::S3,
        rules: vec![TierRule {
            id: "crab-xorbs-to-ia".into(),
            prefix: ".crab/xorbs/".into(),
            transitions: vec![ia_transition(30)],
            noncurrent_expiration_days: None,
            min_object_size_bytes: None,
        }],
        versioning_enabled: false,
        object_lock_enabled: false,
    };

    let xml = render_xml(&plan);
    insta::assert_snapshot!("s3_basic_ia_transition", xml);
}

// ── Snapshot: versioning enabled ────────────────────────────────

#[test]
fn snapshot_versioning_enabled() {
    let plan = TierPlan {
        provider: Provider::S3,
        rules: vec![TierRule {
            id: "crab-xorbs-to-ia".into(),
            prefix: ".crab/xorbs/".into(),
            transitions: vec![ia_transition(30)],
            noncurrent_expiration_days: Some(30),
            min_object_size_bytes: None,
        }],
        versioning_enabled: true,
        object_lock_enabled: false,
    };

    let xml = render_xml(&plan);
    insta::assert_snapshot!("s3_versioning_enabled", xml);
}

// ── Snapshot: Glacier transition with ObjectSizeGreaterThan ─────

#[test]
fn snapshot_glacier_with_size_filter() {
    let plan = TierPlan {
        provider: Provider::S3,
        rules: vec![TierRule {
            id: "crab-xorbs-to-glacier".into(),
            prefix: ".crab/xorbs/".into(),
            transitions: vec![glacier_transition(180)],
            noncurrent_expiration_days: None,
            min_object_size_bytes: Some(40_960),
        }],
        versioning_enabled: false,
        object_lock_enabled: false,
    };

    let xml = render_xml(&plan);
    insta::assert_snapshot!("s3_glacier_with_size_filter", xml);
}

// ── Snapshot: multiple transitions (IA + Glacier) ───────────────

#[test]
fn snapshot_multiple_transitions() {
    let plan = TierPlan {
        provider: Provider::S3,
        rules: vec![TierRule {
            id: "crab-xorbs-tiering".into(),
            prefix: ".crab/xorbs/".into(),
            transitions: vec![ia_transition(30), glacier_transition(180)],
            noncurrent_expiration_days: None,
            min_object_size_bytes: Some(40_960),
        }],
        versioning_enabled: false,
        object_lock_enabled: false,
    };

    let xml = render_xml(&plan);
    insta::assert_snapshot!("s3_multiple_transitions", xml);
}

// ── Rule IDs are sorted deterministically ───────────────────────

#[test]
fn rule_ids_sorted_deterministically() {
    let plan = TierPlan {
        provider: Provider::S3,
        rules: vec![
            TierRule {
                id: "crab-z-rule".into(),
                prefix: ".crab/xorbs/".into(),
                transitions: vec![ia_transition(30)],
                noncurrent_expiration_days: None,
                min_object_size_bytes: None,
            },
            TierRule {
                id: "crab-a-rule".into(),
                prefix: ".crab/xorbs/".into(),
                transitions: vec![glacier_transition(180)],
                noncurrent_expiration_days: None,
                min_object_size_bytes: Some(40_960),
            },
        ],
        versioning_enabled: false,
        object_lock_enabled: false,
    };

    let rendered = render(&plan).expect("render should succeed");
    assert_eq!(rendered.rule_ids, vec!["crab-a-rule", "crab-z-rule"]);
}

// ── Snapshot: full plan with versioning + multiple rules ────────

#[test]
fn snapshot_full_plan_versioning_multiple_rules() {
    let plan = TierPlan {
        provider: Provider::S3,
        rules: vec![
            TierRule {
                id: "crab-xorbs-to-ia".into(),
                prefix: ".crab/xorbs/".into(),
                transitions: vec![ia_transition(30)],
                noncurrent_expiration_days: Some(60),
                min_object_size_bytes: None,
            },
            TierRule {
                id: "crab-xorbs-to-glacier".into(),
                prefix: ".crab/xorbs/".into(),
                transitions: vec![glacier_transition(180)],
                noncurrent_expiration_days: Some(180),
                min_object_size_bytes: Some(40_960),
            },
        ],
        versioning_enabled: true,
        object_lock_enabled: false,
    };

    let xml = render_xml(&plan);
    insta::assert_snapshot!("s3_full_plan_versioning_multiple_rules", xml);
}

// ── Rendered format is Xml ──────────────────────────────────────

#[test]
fn rendered_format_is_xml() {
    let plan = TierPlan {
        provider: Provider::S3,
        rules: vec![TierRule {
            id: "crab-test".into(),
            prefix: ".crab/xorbs/".into(),
            transitions: vec![ia_transition(30)],
            noncurrent_expiration_days: None,
            min_object_size_bytes: None,
        }],
        versioning_enabled: false,
        object_lock_enabled: false,
    };

    let rendered = render(&plan).expect("render should succeed");
    assert_eq!(rendered.format, Format::Xml);
    assert!(!rendered.body.is_empty());
}

// ── XML round-trip: render → parse → re-render ──────────────────

#[test]
fn xml_round_trip_basic() {
    let plan = TierPlan {
        provider: Provider::S3,
        rules: vec![TierRule {
            id: "crab-xorbs-to-ia".into(),
            prefix: ".crab/xorbs/".into(),
            transitions: vec![ia_transition(30)],
            noncurrent_expiration_days: None,
            min_object_size_bytes: None,
        }],
        versioning_enabled: false,
        object_lock_enabled: false,
    };

    let rendered = render(&plan).expect("render should succeed");
    let sdk_rules = parse_xml_to_sdk_rules(&rendered.body).expect("parse should succeed");
    assert_eq!(sdk_rules.len(), 1);
    assert_eq!(sdk_rules[0].id(), Some("crab-xorbs-to-ia"));
    assert_eq!(sdk_rules[0].transitions().len(), 1);
    assert_eq!(sdk_rules[0].transitions()[0].days(), Some(30));
}

#[test]
fn xml_round_trip_with_size_filter() {
    let plan = TierPlan {
        provider: Provider::S3,
        rules: vec![TierRule {
            id: "crab-xorbs-to-glacier".into(),
            prefix: ".crab/xorbs/".into(),
            transitions: vec![glacier_transition(180)],
            noncurrent_expiration_days: None,
            min_object_size_bytes: Some(40_960),
        }],
        versioning_enabled: false,
        object_lock_enabled: false,
    };

    let rendered = render(&plan).expect("render should succeed");
    let sdk_rules = parse_xml_to_sdk_rules(&rendered.body).expect("parse should succeed");
    assert_eq!(sdk_rules.len(), 1);

    // Verify the And filter was parsed correctly.
    let filter = sdk_rules[0].filter().expect("filter should be present");
    let and_op = filter.and().expect("should be And filter");
    assert_eq!(and_op.prefix(), Some(".crab/xorbs/"));
    assert_eq!(and_op.object_size_greater_than(), Some(40_960));
}

#[test]
fn xml_round_trip_versioning_with_noncurrent() {
    let plan = TierPlan {
        provider: Provider::S3,
        rules: vec![TierRule {
            id: "crab-xorbs-to-ia".into(),
            prefix: ".crab/xorbs/".into(),
            transitions: vec![ia_transition(30)],
            noncurrent_expiration_days: Some(60),
            min_object_size_bytes: None,
        }],
        versioning_enabled: true,
        object_lock_enabled: false,
    };

    let rendered = render(&plan).expect("render should succeed");
    let sdk_rules = parse_xml_to_sdk_rules(&rendered.body).expect("parse should succeed");
    assert_eq!(sdk_rules.len(), 1);
    assert_eq!(sdk_rules[0].noncurrent_version_transitions().len(), 1);
    assert!(sdk_rules[0].noncurrent_version_expiration().is_some());
    assert_eq!(
        sdk_rules[0]
            .noncurrent_version_expiration()
            .and_then(|nve| nve.noncurrent_days()),
        Some(60)
    );
}

// ── parse_restore_header ────────────────────────────────────────

#[test]
fn parse_restore_header_in_progress() {
    let state = parse_restore_header(r#"ongoing-request="true""#);
    assert!(matches!(state, RestoreState::InProgress { .. }));
}

#[test]
fn parse_restore_header_complete() {
    let state = parse_restore_header(
        r#"ongoing-request="false", expiry-date="Fri, 23 Dec 2025 00:00:00 GMT""#,
    );
    assert!(matches!(state, RestoreState::Ready));
}

#[test]
fn parse_restore_header_unknown_format() {
    let state = parse_restore_header("something-unexpected");
    assert!(matches!(state, RestoreState::NotRequested));
}

// ── supported_tiers matrix ──────────────────────────────────────

#[test]
fn supported_tiers_glacier_flexible() {
    let provider = S3LifecycleProvider::new("test-bucket".into(), "us-east-1".into());
    let tiers = provider.supported_tiers(&StorageClass::S3GlacierFlexibleRetrieval);
    assert_eq!(tiers.len(), 3);
    assert!(tiers.contains(&RestoreTier::Expedited));
    assert!(tiers.contains(&RestoreTier::Standard));
    assert!(tiers.contains(&RestoreTier::Bulk));
}

#[test]
fn supported_tiers_deep_archive_no_expedited() {
    let provider = S3LifecycleProvider::new("test-bucket".into(), "us-east-1".into());
    let tiers = provider.supported_tiers(&StorageClass::S3GlacierDeepArchive);
    assert_eq!(tiers.len(), 2);
    assert!(!tiers.contains(&RestoreTier::Expedited));
    assert!(tiers.contains(&RestoreTier::Standard));
    assert!(tiers.contains(&RestoreTier::Bulk));
}

#[test]
fn supported_tiers_glacier_instant_retrieval_empty() {
    let provider = S3LifecycleProvider::new("test-bucket".into(), "us-east-1".into());
    let tiers = provider.supported_tiers(&StorageClass::S3GlacierInstantRetrieval);
    assert!(tiers.is_empty());
}

#[test]
fn supported_tiers_standard_empty() {
    let provider = S3LifecycleProvider::new("test-bucket".into(), "us-east-1".into());
    let tiers = provider.supported_tiers(&StorageClass::S3Standard);
    assert!(tiers.is_empty());
}

// ── restore_tier_to_s3 mapping ──────────────────────────────────

#[test]
fn restore_tier_mapping() {
    assert_eq!(
        restore_tier_to_s3(RestoreTier::Expedited).as_str(),
        "Expedited"
    );
    assert_eq!(
        restore_tier_to_s3(RestoreTier::Standard).as_str(),
        "Standard"
    );
    assert_eq!(restore_tier_to_s3(RestoreTier::Bulk).as_str(), "Bulk");
    // High is Azure-specific; maps to Standard defensively.
    assert_eq!(restore_tier_to_s3(RestoreTier::High).as_str(), "Standard");
}

// ── storage_class_to_sdk mapping ────────────────────────────────

#[test]
fn storage_class_sdk_mapping() {
    assert_eq!(
        storage_class_to_sdk(StorageClass::S3StandardIa).as_str(),
        "STANDARD_IA"
    );
    assert_eq!(
        storage_class_to_sdk(StorageClass::S3GlacierFlexibleRetrieval).as_str(),
        "GLACIER"
    );
    assert_eq!(
        storage_class_to_sdk(StorageClass::S3GlacierDeepArchive).as_str(),
        "DEEP_ARCHIVE"
    );
    assert_eq!(
        storage_class_to_sdk(StorageClass::S3IntelligentTiering).as_str(),
        "INTELLIGENT_TIERING"
    );
}

// ── build_sdk_filter ────────────────────────────────────────────

#[test]
fn build_sdk_filter_prefix_only() {
    let filter = build_sdk_filter(Some(".crab/xorbs/".into()), None);
    assert!(filter.is_some());
    let f = filter.unwrap();
    assert_eq!(f.prefix(), Some(".crab/xorbs/"));
    assert!(f.and().is_none());
}

#[test]
fn build_sdk_filter_prefix_and_size() {
    let filter = build_sdk_filter(Some(".crab/xorbs/".into()), Some(40_960));
    assert!(filter.is_some());
    let f = filter.unwrap();
    let and_op = f.and().expect("should have And operator");
    assert_eq!(and_op.prefix(), Some(".crab/xorbs/"));
    assert_eq!(and_op.object_size_greater_than(), Some(40_960));
}

#[test]
fn build_sdk_filter_none() {
    let filter = build_sdk_filter(None, None);
    assert!(filter.is_none());
}
