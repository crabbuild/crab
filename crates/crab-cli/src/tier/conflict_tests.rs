use super::*;
use crate::tier::provider::Format;

// ── Helpers ─────────────────────────────────────────────────────

/// Build a `RenderedLifecycle` with the given rule IDs and body.
fn rendered(rule_ids: &[&str], body: &[u8]) -> RenderedLifecycle {
    RenderedLifecycle {
        format: Format::Json,
        body: body.to_vec(),
        rule_ids: rule_ids.iter().map(|s| s.to_string()).collect(),
    }
}

/// Build a `RenderedLifecycle` with rule IDs and a body derived
/// from the IDs (so different IDs produce different bodies).
fn rendered_from_ids(rule_ids: &[&str]) -> RenderedLifecycle {
    let body = rule_ids.join(",").into_bytes();
    rendered(rule_ids, &body)
}

fn xml_rendered(rule_ids: &[&str]) -> RenderedLifecycle {
    let mut body =
        String::from(r#"<?xml version="1.0" encoding="UTF-8"?><LifecycleConfiguration>"#);
    for id in rule_ids {
        body.push_str("<Rule><ID>");
        body.push_str(id);
        body.push_str("</ID><Status>Enabled</Status></Rule>");
    }
    body.push_str("</LifecycleConfiguration>");
    RenderedLifecycle {
        format: Format::Xml,
        body: body.into_bytes(),
        rule_ids: rule_ids.iter().map(|s| s.to_string()).collect(),
    }
}

// ── detect_conflicts: no existing rules → no conflicts ──────────

#[test]
fn no_existing_rules_produces_no_conflicts() {
    let new = rendered_from_ids(&["crab-xorbs-to-ia"]);
    let conflicts = detect_conflicts(None, &new);
    assert!(conflicts.is_empty());
}

// ── detect_conflicts: same crab rules → no conflicts ──────────

#[test]
fn existing_same_crab_rules_no_conflicts() {
    let body = b"identical-body";
    let existing = rendered(&["crab-xorbs-to-ia", "crab-xorbs-to-glacier"], body);
    let new = rendered(&["crab-xorbs-to-ia", "crab-xorbs-to-glacier"], body);

    let conflicts = detect_conflicts(Some(&existing), &new);
    assert!(
        conflicts.is_empty(),
        "idempotent re-apply should produce no conflicts"
    );
}

// ── detect_conflicts: different crab rules → conflict ─────────

#[test]
fn existing_different_crab_rules_produces_conflict() {
    let existing = rendered(&["crab-xorbs-to-ia"], b"old-body-30-days");
    let new = rendered(&["crab-xorbs-to-ia"], b"new-body-60-days");

    let conflicts = detect_conflicts(Some(&existing), &new);
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].existing_id, "crab-xorbs-to-ia");
    assert_eq!(conflicts[0].new_id, "crab-xorbs-to-ia");
    assert!(conflicts[0].reason.contains("different body"));
}

// ── detect_conflicts: user rules + new crab rules → no conflict

#[test]
fn existing_user_rules_with_new_crab_rules_no_conflict() {
    let existing = rendered(
        &["my-custom-cleanup", "team-archive-policy"],
        b"user-rules-body",
    );
    let new = rendered(
        &["crab-xorbs-to-ia", "crab-xorbs-to-glacier"],
        b"crab-rules-body",
    );

    let conflicts = detect_conflicts(Some(&existing), &new);
    assert!(
        conflicts.is_empty(),
        "disjoint IDs (user vs crab) should not conflict"
    );
}

// ── detect_conflicts: multiple overlapping IDs ──────────────────

#[test]
fn multiple_overlapping_ids_produce_multiple_conflicts() {
    let existing = rendered(
        &["crab-xorbs-to-ia", "crab-xorbs-to-glacier"],
        b"old-config",
    );
    let new = rendered(
        &["crab-xorbs-to-ia", "crab-xorbs-to-glacier"],
        b"new-config",
    );

    let conflicts = detect_conflicts(Some(&existing), &new);
    assert_eq!(conflicts.len(), 2);

    let ids: Vec<&str> = conflicts.iter().map(|c| c.existing_id.as_str()).collect();
    assert!(ids.contains(&"crab-xorbs-to-ia"));
    assert!(ids.contains(&"crab-xorbs-to-glacier"));
}

// ── detect_conflicts: partial overlap ───────────────────────────

#[test]
fn partial_overlap_only_conflicts_on_shared_ids() {
    let existing = rendered(&["crab-xorbs-to-ia", "user-cleanup"], b"existing-body");
    let new = rendered(&["crab-xorbs-to-ia", "crab-xorbs-to-glacier"], b"new-body");

    let conflicts = detect_conflicts(Some(&existing), &new);
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].existing_id, "crab-xorbs-to-ia");
}

// ── detect_conflicts: empty existing rule_ids ───────────────────

#[test]
fn empty_existing_rule_ids_no_conflicts() {
    let existing = rendered(&[], b"empty");
    let new = rendered_from_ids(&["crab-xorbs-to-ia"]);

    let conflicts = detect_conflicts(Some(&existing), &new);
    assert!(conflicts.is_empty());
}

// ── merge: user rules preserved, crab rules replaced ──────────

#[test]
fn merge_preserves_user_rules_replaces_crab() {
    let existing = xml_rendered(&["user-cleanup", "crab-xorbs-to-ia", "team-archive"]);
    let new = xml_rendered(&["crab-xorbs-to-ia", "crab-xorbs-to-glacier"]);

    let merged = merge(&existing, &new).unwrap();

    // User rules are preserved.
    assert!(
        merged.rule_ids.contains(&"user-cleanup".to_string()),
        "user-cleanup should be preserved"
    );
    assert!(
        merged.rule_ids.contains(&"team-archive".to_string()),
        "team-archive should be preserved"
    );

    // New crab rules are present.
    assert!(
        merged.rule_ids.contains(&"crab-xorbs-to-ia".to_string()),
        "crab-xorbs-to-ia should be in merged set"
    );
    assert!(
        merged
            .rule_ids
            .contains(&"crab-xorbs-to-glacier".to_string()),
        "crab-xorbs-to-glacier should be in merged set"
    );

    // Old crab-only rules are NOT separately preserved (they
    // come from the new set).
    let crab_count = merged
        .rule_ids
        .iter()
        .filter(|id| id.starts_with("crab-"))
        .count();
    assert_eq!(crab_count, 2, "should have exactly the 2 new crab rules");
}

// ── merge: user rules with overlapping prefix preserved ─────────

#[test]
fn merge_user_rules_with_overlapping_prefix_preserved() {
    // User has a rule targeting the same prefix as crab rules.
    // Merge must never drop it.
    let existing = xml_rendered(&["user-xorbs-expire-365d", "crab-xorbs-to-ia"]);
    let new = xml_rendered(&["crab-xorbs-to-ia", "crab-xorbs-to-glacier"]);

    let merged = merge(&existing, &new).unwrap();

    assert!(
        merged
            .rule_ids
            .contains(&"user-xorbs-expire-365d".to_string()),
        "user rule with overlapping prefix must be preserved"
    );
}

// ── merge: no existing crab rules ─────────────────────────────

#[test]
fn merge_no_existing_crab_rules() {
    let existing = xml_rendered(&["user-cleanup", "team-archive"]);
    let new = xml_rendered(&["crab-xorbs-to-ia"]);

    let merged = merge(&existing, &new).unwrap();

    assert_eq!(merged.rule_ids.len(), 3);
    assert!(merged.rule_ids.contains(&"user-cleanup".to_string()));
    assert!(merged.rule_ids.contains(&"team-archive".to_string()));
    assert!(merged.rule_ids.contains(&"crab-xorbs-to-ia".to_string()));
}

// ── merge: all existing rules are crab-managed ────────────────

#[test]
fn merge_all_existing_are_crab_managed() {
    let existing = xml_rendered(&["crab-xorbs-to-ia", "crab-xorbs-to-glacier"]);
    let new = xml_rendered(&["crab-xorbs-to-ia"]);

    let merged = merge(&existing, &new).unwrap();

    // Only the new crab rules should remain.
    assert_eq!(merged.rule_ids.len(), 1);
    assert_eq!(merged.rule_ids[0], "crab-xorbs-to-ia");
}

// ── merge: empty existing ───────────────────────────────────────

#[test]
fn merge_empty_existing() {
    let existing = xml_rendered(&[]);
    let new = xml_rendered(&["crab-xorbs-to-ia"]);

    let merged = merge(&existing, &new).unwrap();

    assert_eq!(merged.rule_ids.len(), 1);
    assert_eq!(merged.rule_ids[0], "crab-xorbs-to-ia");
}

#[test]
fn merge_gcs_json_preserves_user_rules_and_replaces_xorb_rules() {
    let existing_body = serde_json::json!({
        "lifecycle": { "rule": [
            {
                "action": { "type": "Delete" },
                "condition": { "age": 7, "matchesPrefix": ["backups/"] }
            },
            {
                "action": { "type": "SetStorageClass", "storageClass": "NEARLINE" },
                "condition": { "age": 30, "matchesPrefix": [".crab/xorbs/"] }
            }
        ] }
    });
    let new_body = serde_json::json!({
        "lifecycle": { "rule": [
            {
                "action": { "type": "SetStorageClass", "storageClass": "ARCHIVE" },
                "condition": { "age": 365, "matchesPrefix": [".crab/xorbs/"] }
            }
        ] }
    });
    let existing = RenderedLifecycle {
        format: Format::Json,
        body: serde_json::to_vec(&existing_body).unwrap(),
        rule_ids: vec!["gcs-user-rule".into(), "crab-gcs-old".into()],
    };
    let new = RenderedLifecycle {
        format: Format::Json,
        body: serde_json::to_vec(&new_body).unwrap(),
        rule_ids: vec!["crab-xorbs-to-archive".into()],
    };

    let merged = merge(&existing, &new).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&merged.body).unwrap();
    let rules = value["lifecycle"]["rule"].as_array().unwrap();
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[0]["condition"]["matchesPrefix"][0], "backups/");
    assert_eq!(rules[1]["action"]["storageClass"], "ARCHIVE");
    assert_eq!(
        merged.rule_ids,
        vec!["gcs-user-rule", "crab-xorbs-to-archive"]
    );
}

#[test]
fn merge_azure_json_preserves_named_user_rules_and_replaces_crab_rules() {
    let existing = rendered(
        &["user-cleanup", "crab-xorbs-to-cool"],
        br#"{"rules":[
                {"enabled":true,"name":"user-cleanup","type":"Lifecycle","definition":{}},
                {"enabled":true,"name":"crab-xorbs-to-cool","type":"Lifecycle","definition":{}}
            ]}"#,
    );
    let new = rendered(
        &["crab-xorbs-to-archive"],
        br#"{"rules":[
                {"enabled":true,"name":"crab-xorbs-to-archive","type":"Lifecycle","definition":{}}
            ]}"#,
    );

    let merged = merge(&existing, &new).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&merged.body).unwrap();
    let rules = value["rules"].as_array().unwrap();
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[0]["name"], "user-cleanup");
    assert_eq!(rules[1]["name"], "crab-xorbs-to-archive");
    assert_eq!(
        merged.rule_ids,
        vec!["user-cleanup", "crab-xorbs-to-archive"]
    );
}

#[test]
fn merge_json_rejects_ambiguous_shape() {
    let existing = rendered(&["user"], br#"{"rules":{}}"#);
    let new = rendered(&["crab-rule"], br#"{"rules":[]}"#);
    let error = merge(&existing, &new).unwrap_err();
    assert!(matches!(error, CrabError::CorruptObject { .. }));
}

// ── is_crab_managed ───────────────────────────────────────────

#[test]
fn crab_prefixed_ids_are_managed() {
    assert!(is_crab_managed("crab-xorbs-to-ia"));
    assert!(is_crab_managed("crab-xorbs-to-glacier"));
    assert!(is_crab_managed("crab-"));
}

#[test]
fn non_crab_ids_are_not_managed() {
    assert!(!is_crab_managed("user-cleanup"));
    assert!(!is_crab_managed("team-archive-policy"));
    assert!(!is_crab_managed("my-crab-rule"));
    assert!(!is_crab_managed(""));
}
