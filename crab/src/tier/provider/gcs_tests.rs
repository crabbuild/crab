use super::*;
use crate::tier::provider::{Provider, TierPlan, TierRule, Transition};

/// Helper to render a plan and return the JSON as a string.
fn render_json(plan: &TierPlan) -> String {
    let rendered = render(plan).expect("render should succeed");
    assert_eq!(rendered.format, Format::Json);
    String::from_utf8(rendered.body).expect("JSON should be valid UTF-8")
}

fn nearline_transition(days: u32) -> Transition {
    Transition {
        days,
        to_class: StorageClass::GcsNearline,
    }
}

fn archive_transition(days: u32) -> Transition {
    Transition {
        days,
        to_class: StorageClass::GcsArchive,
    }
}

// ── Snapshot: basic Nearline transition ──────────────────────────

#[test]
fn snapshot_basic_nearline_transition() {
    let plan = TierPlan {
        provider: Provider::Gcs,
        rules: vec![TierRule {
            id: "crab-xorbs-to-nearline".into(),
            prefix: ".crab/xorbs/".into(),
            transitions: vec![nearline_transition(30)],
            noncurrent_expiration_days: None,
            min_object_size_bytes: None,
        }],
        versioning_enabled: false,
        object_lock_enabled: false,
    };

    let json = render_json(&plan);
    insta::assert_snapshot!("gcs_basic_nearline_transition", json);
}

// ── Snapshot: multiple transitions (Nearline + Archive) ─────────

#[test]
fn snapshot_multiple_transitions() {
    let plan = TierPlan {
        provider: Provider::Gcs,
        rules: vec![TierRule {
            id: "crab-xorbs-tiering".into(),
            prefix: ".crab/xorbs/".into(),
            transitions: vec![nearline_transition(30), archive_transition(365)],
            noncurrent_expiration_days: None,
            min_object_size_bytes: None,
        }],
        versioning_enabled: false,
        object_lock_enabled: false,
    };

    let json = render_json(&plan);
    insta::assert_snapshot!("gcs_multiple_transitions", json);
}

// ── JSON validity ───────────────────────────────────────────────

#[test]
fn output_is_valid_json_with_expected_fields() {
    let plan = TierPlan {
        provider: Provider::Gcs,
        rules: vec![TierRule {
            id: "crab-xorbs-to-nearline".into(),
            prefix: ".crab/xorbs/".into(),
            transitions: vec![nearline_transition(30)],
            noncurrent_expiration_days: None,
            min_object_size_bytes: None,
        }],
        versioning_enabled: false,
        object_lock_enabled: false,
    };

    let rendered = render(&plan).expect("render should succeed");
    let parsed: serde_json::Value =
        serde_json::from_slice(&rendered.body).expect("should be valid JSON");

    // Verify top-level structure.
    let lifecycle = parsed.get("lifecycle").expect("should have lifecycle key");
    let rules = lifecycle
        .get("rule")
        .expect("should have rule key")
        .as_array()
        .expect("rule should be an array");
    assert_eq!(rules.len(), 1);

    // Verify rule structure.
    let rule = &rules[0];
    let action = rule.get("action").expect("should have action");
    assert_eq!(
        action.get("type").and_then(|v| v.as_str()),
        Some("SetStorageClass")
    );
    assert_eq!(
        action.get("storageClass").and_then(|v| v.as_str()),
        Some("NEARLINE")
    );

    let condition = rule.get("condition").expect("should have condition");
    assert_eq!(condition.get("age").and_then(|v| v.as_u64()), Some(30));
    let prefixes = condition
        .get("matchesPrefix")
        .and_then(|v| v.as_array())
        .expect("matchesPrefix should be an array");
    assert_eq!(prefixes.len(), 1);
    assert_eq!(prefixes[0].as_str(), Some(".crab/xorbs/"));
}

// ── Rendered format is Json ─────────────────────────────────────

#[test]
fn rendered_format_is_json() {
    let plan = TierPlan {
        provider: Provider::Gcs,
        rules: vec![TierRule {
            id: "crab-test".into(),
            prefix: ".crab/xorbs/".into(),
            transitions: vec![nearline_transition(30)],
            noncurrent_expiration_days: None,
            min_object_size_bytes: None,
        }],
        versioning_enabled: false,
        object_lock_enabled: false,
    };

    let rendered = render(&plan).expect("render should succeed");
    assert_eq!(rendered.format, Format::Json);
    assert!(!rendered.body.is_empty());
}

// ── Rule IDs are sorted deterministically ───────────────────────

#[test]
fn rule_ids_sorted_deterministically() {
    let plan = TierPlan {
        provider: Provider::Gcs,
        rules: vec![
            TierRule {
                id: "crab-z-rule".into(),
                prefix: ".crab/xorbs/".into(),
                transitions: vec![nearline_transition(30)],
                noncurrent_expiration_days: None,
                min_object_size_bytes: None,
            },
            TierRule {
                id: "crab-a-rule".into(),
                prefix: ".crab/xorbs/".into(),
                transitions: vec![archive_transition(365)],
                noncurrent_expiration_days: None,
                min_object_size_bytes: None,
            },
        ],
        versioning_enabled: false,
        object_lock_enabled: false,
    };

    let rendered = render(&plan).expect("render should succeed");
    assert_eq!(rendered.rule_ids, vec!["crab-a-rule", "crab-z-rule"]);
}

// ── GCS class string mapping ────────────────────────────────────

#[test]
fn gcs_class_str_mapping() {
    assert_eq!(gcs_class_str(StorageClass::GcsStandard), "STANDARD");
    assert_eq!(gcs_class_str(StorageClass::GcsNearline), "NEARLINE");
    assert_eq!(gcs_class_str(StorageClass::GcsColdline), "COLDLINE");
    assert_eq!(gcs_class_str(StorageClass::GcsArchive), "ARCHIVE");
}

#[test]
fn gcs_class_str_non_gcs_falls_back_to_standard() {
    assert_eq!(gcs_class_str(StorageClass::S3Standard), "STANDARD");
    assert_eq!(gcs_class_str(StorageClass::AzureHot), "STANDARD");
    assert_eq!(gcs_class_str(StorageClass::Unknown), "STANDARD");
}

#[test]
fn metageneration_accepts_gcs_string_encoding() {
    let value = serde_json::json!("17");
    assert_eq!(
        parse_metageneration(Some(&value), "gcs://bucket").unwrap(),
        17
    );
}

#[test]
fn metageneration_rejects_zero_or_malformed_values() {
    for value in [serde_json::json!(0), serde_json::json!("nope")] {
        assert!(parse_metageneration(Some(&value), "gcs://bucket").is_err());
    }
}

#[test]
fn synthetic_rule_ids_keep_user_rules_managed() {
    let rules = vec![
        serde_json::json!({
            "action": {"type": "SetStorageClass", "storageClass": "NEARLINE"},
            "condition": {"age": 30, "matchesPrefix": [".crab/xorbs/"]}
        }),
        serde_json::json!({
            "action": {"type": "Delete"},
            "condition": {"age": 365, "matchesPrefix": ["backups/"]}
        }),
    ];

    let ids = gcs_rule_ids(&rules);

    assert!(ids[0].starts_with("crab-gcs-"));
    assert!(ids[1].starts_with("gcs-user-"));
}

// ── GcsLifecycleProvider: kind ──────────────────────────────────

#[tokio::test]
async fn provider_kind_is_gcs() {
    let config = google_cloud_storage::client::ClientConfig::default().anonymous();
    let client = google_cloud_storage::client::Client::new(config);
    let provider = GcsLifecycleProvider::from_client(client, "test-bucket".into());
    assert_eq!(provider.kind(), Provider::Gcs);
}

// ── GcsLifecycleProvider: render delegates ──────────────────────

#[tokio::test]
async fn provider_render_delegates_to_module_render() {
    let config = google_cloud_storage::client::ClientConfig::default().anonymous();
    let client = google_cloud_storage::client::Client::new(config);
    let provider = GcsLifecycleProvider::from_client(client, "test-bucket".into());

    let plan = TierPlan {
        provider: Provider::Gcs,
        rules: vec![TierRule {
            id: "crab-test".into(),
            prefix: ".crab/xorbs/".into(),
            transitions: vec![nearline_transition(30)],
            noncurrent_expiration_days: None,
            min_object_size_bytes: None,
        }],
        versioning_enabled: false,
        object_lock_enabled: false,
    };

    let rendered = provider.render(&plan).expect("render should succeed");
    assert_eq!(rendered.format, Format::Json);
    assert!(!rendered.body.is_empty());
    assert_eq!(rendered.rule_ids, vec!["crab-test"]);
}

// ── GcsLifecycleProvider: bucket accessor ───────────────────────

#[test]
fn provider_bucket_accessor() {
    let config = google_cloud_storage::client::ClientConfig::default().anonymous();
    let client = google_cloud_storage::client::Client::new(config);
    let provider = GcsLifecycleProvider::from_client(client, "my-bucket".into());
    assert_eq!(provider.bucket(), "my-bucket");
}

// ── RestoreBackend: state always Ready ──────────────────────────

#[tokio::test]
async fn restore_state_always_ready() {
    let config = google_cloud_storage::client::ClientConfig::default().anonymous();
    let client = google_cloud_storage::client::Client::new(config);
    let provider = GcsLifecycleProvider::from_client(client, "test-bucket".into());

    let state = provider
        .state(&"some/object/path".to_string())
        .await
        .expect("state should succeed");
    assert_eq!(state, RestoreState::Ready);
}

// ── RestoreBackend: restore returns handle immediately ──────────

#[tokio::test]
async fn restore_returns_handle_immediately() {
    let config = google_cloud_storage::client::ClientConfig::default().anonymous();
    let client = google_cloud_storage::client::Client::new(config);
    let provider = GcsLifecycleProvider::from_client(client, "test-bucket".into());

    let handle = provider
        .restore(
            &"some/object/path".to_string(),
            RestoreTier::Standard,
            Duration::from_secs(86_400 * 7),
        )
        .await
        .expect("restore should succeed");
    assert!(handle.id.contains("gcs-noop-"));
}

// ── RestoreBackend: supported_tiers always empty ────────────────

#[test]
fn supported_tiers_always_empty() {
    let config = google_cloud_storage::client::ClientConfig::default().anonymous();
    let client = google_cloud_storage::client::Client::new(config);
    let provider = GcsLifecycleProvider::from_client(client, "test-bucket".into());

    assert!(
        provider
            .supported_tiers(&StorageClass::GcsArchive)
            .is_empty()
    );
    assert!(
        provider
            .supported_tiers(&StorageClass::GcsStandard)
            .is_empty()
    );
    assert!(
        provider
            .supported_tiers(&StorageClass::GcsNearline)
            .is_empty()
    );
    assert!(
        provider
            .supported_tiers(&StorageClass::GcsColdline)
            .is_empty()
    );
}
