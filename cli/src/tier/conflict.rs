//! Rule-conflict detection and `--merge` logic for lifecycle rules.
//!
//! [`detect_conflicts`] compares an existing lifecycle configuration
//! against a proposed new one and returns any conflicts. V1 operates
//! at the rule-ID level: two rules conflict when they share the same
//! ID but have different bodies.
//!
//! [`merge`] replaces Crab-managed rules while preserving every
//! user-managed rule. It never silently drops a rule it cannot classify.

use crate::core::error::{CrabError, Result};

use super::provider::{Format, RenderedLifecycle};

/// A conflict between an existing lifecycle rule and a proposed new one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// ID of the existing rule that conflicts.
    pub existing_id: String,
    /// ID of the new rule that conflicts.
    pub new_id: String,
    /// Human-readable description of why the rules conflict.
    pub reason: String,
}

/// Detect conflicts between an existing lifecycle configuration and a
/// proposed new one.
///
/// Returns an empty `Vec` when there is no existing configuration or
/// when the existing and new configurations are compatible.
///
/// V1 conflict detection operates at the rule-ID level:
/// - Same ID with different body → conflict.
/// - Disjoint IDs → no conflict.
///
/// This function is pure — no network calls.
pub fn detect_conflicts(
    existing: Option<&RenderedLifecycle>,
    new: &RenderedLifecycle,
) -> Vec<Conflict> {
    let Some(existing) = existing else {
        return Vec::new();
    };

    let mut conflicts = Vec::new();

    for new_id in &new.rule_ids {
        if existing.rule_ids.contains(new_id) {
            // Same ID exists in both — check whether the bodies differ.
            // In V1 we compare the full serialised bodies. If the
            // bodies are byte-identical the rules are the same
            // (idempotent re-apply), so no conflict.
            if existing.body != new.body {
                conflicts.push(Conflict {
                    existing_id: new_id.clone(),
                    new_id: new_id.clone(),
                    reason: format!("rule '{new_id}' exists with a different body"),
                });
            }
        }
    }

    conflicts
}

/// Merge a new lifecycle configuration into an existing one.
///
/// Replaces Crab-managed rules with the rules from `new` and preserves every
/// user-managed rule. S3 uses the XML rule ID namespace, Azure uses the rule
/// name namespace, and GCS uses the exact `.crab/xorbs/` prefix because its
/// wire format has no rule IDs. Never silently drops an unclassified rule.
///
/// The merged result uses the same format as `new`.
pub fn merge(existing: &RenderedLifecycle, new: &RenderedLifecycle) -> Result<RenderedLifecycle> {
    if existing.format != new.format {
        return Err(CrabError::Internal(format!(
            "cannot merge lifecycle documents with different formats: existing={:?}, new={:?}",
            existing.format, new.format
        )));
    }

    match new.format {
        Format::Xml => merge_s3_xml(existing, new),
        Format::Json => merge_json(existing, new),
    }
}

/// Merge the JSON lifecycle shapes used by GCS and Azure.
///
/// GCS has no wire-level rule ID, so its exact `.crab/xorbs/` prefix is the
/// managed namespace. Azure carries a rule name and reserves the `crab-`
/// prefix. Any malformed or ambiguous document fails closed before a write;
/// silently treating an unknown rule as managed could delete user policy.
fn merge_json(existing: &RenderedLifecycle, new: &RenderedLifecycle) -> Result<RenderedLifecycle> {
    let existing_value: serde_json::Value =
        serde_json::from_slice(&existing.body).map_err(|e| CrabError::CorruptObject {
            path: "tier/lifecycle/existing".to_owned(),
            reason: format!("existing lifecycle is not valid JSON: {e}"),
        })?;
    let new_value: serde_json::Value =
        serde_json::from_slice(&new.body).map_err(|e| CrabError::Configuration {
            key: "tier.lifecycle".to_owned(),
            origin: format!("intended lifecycle is not valid JSON: {e}"),
        })?;

    if let (Some(existing_lifecycle), Some(new_lifecycle)) =
        (existing_value.get("lifecycle"), new_value.get("lifecycle"))
    {
        let existing_rules = json_rule_array(existing_lifecycle, "lifecycle.rule", true)?;
        let new_rules = json_rule_array(new_lifecycle, "lifecycle.rule", false)?;
        let mut merged_rules = Vec::with_capacity(existing_rules.len() + new_rules.len());
        let mut user_ids = Vec::new();
        for (index, rule) in existing_rules.iter().enumerate() {
            if !gcs_rule_is_managed(rule)? {
                merged_rules.push(rule.clone());
                let id = existing
                    .rule_ids
                    .get(index)
                    .ok_or_else(|| CrabError::CorruptObject {
                        path: "tier/lifecycle/existing".to_owned(),
                        reason: "GCS lifecycle rule IDs do not match rule count".to_owned(),
                    })?;
                user_ids.push(id.clone());
            }
        }
        merged_rules.extend(new_rules.iter().cloned());

        let body = serde_json::to_vec_pretty(&serde_json::json!({
            "lifecycle": { "rule": merged_rules },
        }))
        .map_err(|e| {
            CrabError::Internal(format!("GCS lifecycle merge serialization failed: {e}"))
        })?;
        let mut rule_ids = user_ids;
        rule_ids.extend(new.rule_ids.iter().cloned());
        return Ok(RenderedLifecycle {
            format: Format::Json,
            body,
            rule_ids,
        });
    }

    if let (Some(existing_rules), Some(new_rules)) =
        (existing_value.get("rules"), new_value.get("rules"))
    {
        let existing_rules = existing_rules
            .as_array()
            .ok_or_else(|| CrabError::CorruptObject {
                path: "tier/lifecycle/existing".to_owned(),
                reason: "Azure lifecycle rules is not an array".to_owned(),
            })?;
        let new_rules = new_rules
            .as_array()
            .ok_or_else(|| CrabError::Configuration {
                key: "tier.lifecycle".to_owned(),
                origin: "Azure lifecycle rules is not an array".to_owned(),
            })?;
        let mut merged_rules = Vec::with_capacity(existing_rules.len() + new_rules.len());
        let mut user_ids = Vec::new();
        for rule in existing_rules {
            let name = rule
                .get("name")
                .and_then(serde_json::Value::as_str)
                .filter(|name| !name.is_empty())
                .ok_or_else(|| CrabError::CorruptObject {
                    path: "tier/lifecycle/existing".to_owned(),
                    reason: "Azure lifecycle rule has no non-empty name".to_owned(),
                })?;
            if !is_crab_managed(name) {
                merged_rules.push(rule.clone());
                user_ids.push(name.to_owned());
            }
        }
        for rule in new_rules {
            let name = rule
                .get("name")
                .and_then(serde_json::Value::as_str)
                .filter(|name| !name.is_empty())
                .ok_or_else(|| CrabError::Configuration {
                    key: "tier.lifecycle".to_owned(),
                    origin: "Azure lifecycle rule has no non-empty name".to_owned(),
                })?;
            if !is_crab_managed(name) {
                return Err(CrabError::Configuration {
                    key: "tier.lifecycle".to_owned(),
                    origin: format!(
                        "intended Azure lifecycle rule {name:?} is outside Crab's namespace"
                    ),
                });
            }
            merged_rules.push(rule.clone());
        }

        let body = serde_json::to_vec_pretty(&serde_json::json!({ "rules": merged_rules }))
            .map_err(|e| {
                CrabError::Internal(format!("Azure lifecycle merge serialization failed: {e}"))
            })?;
        let mut rule_ids = user_ids;
        rule_ids.extend(new.rule_ids.iter().cloned());
        return Ok(RenderedLifecycle {
            format: Format::Json,
            body,
            rule_ids,
        });
    }

    Err(CrabError::CorruptObject {
        path: "tier/lifecycle/existing".to_owned(),
        reason: "JSON lifecycle documents use neither GCS lifecycle.rule nor Azure rules"
            .to_owned(),
    })
}

fn json_rule_array<'a>(
    lifecycle: &'a serde_json::Value,
    field: &str,
    existing: bool,
) -> Result<&'a [serde_json::Value]> {
    lifecycle
        .get("rule")
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| {
            let error = format!("GCS lifecycle {field} is not an array");
            if existing {
                CrabError::CorruptObject {
                    path: "tier/lifecycle/existing".to_owned(),
                    reason: error,
                }
            } else {
                CrabError::Configuration {
                    key: "tier.lifecycle".to_owned(),
                    origin: error,
                }
            }
        })
}

fn gcs_rule_is_managed(rule: &serde_json::Value) -> Result<bool> {
    let Some(prefixes) = rule
        .get("condition")
        .and_then(|condition| condition.get("matchesPrefix"))
        .and_then(serde_json::Value::as_array)
    else {
        return Ok(false);
    };
    if prefixes.is_empty() {
        return Ok(false);
    }
    if prefixes
        .iter()
        .all(|prefix| prefix.as_str() == Some(".crab/xorbs/"))
    {
        return Ok(true);
    }
    if prefixes.iter().any(|prefix| prefix.as_str().is_none()) {
        return Err(CrabError::CorruptObject {
            path: "tier/lifecycle/existing".to_owned(),
            reason: "GCS lifecycle matchesPrefix contains a non-string value".to_owned(),
        });
    }
    Ok(false)
}

/// Check whether a rule ID is managed by crab.
pub fn is_crab_managed(id: &str) -> bool {
    id.starts_with("crab-")
}

#[cfg(feature = "tier-s3")]
fn merge_s3_xml(
    existing: &RenderedLifecycle,
    new: &RenderedLifecycle,
) -> Result<RenderedLifecycle> {
    let existing_rules = crate::tier::provider::s3::parse_xml_to_sdk_rules(&existing.body)?;
    let mut merged_rules = Vec::new();
    let mut merged_ids = Vec::new();

    for rule in existing_rules {
        let id = rule.id().unwrap_or_default().to_owned();
        if !is_crab_managed(&id) {
            merged_ids.push(id);
            merged_rules.push(rule);
        }
    }

    let new_rules = crate::tier::provider::s3::parse_xml_to_sdk_rules(&new.body)?;
    for rule in new_rules {
        if let Some(id) = rule.id() {
            merged_ids.push(id.to_owned());
        }
        merged_rules.push(rule);
    }

    let body = crate::tier::provider::s3::serialize_lifecycle_rules_to_xml(&merged_rules)?;

    Ok(RenderedLifecycle {
        format: Format::Xml,
        body,
        rule_ids: merged_ids,
    })
}

#[cfg(not(feature = "tier-s3"))]
fn merge_s3_xml(
    _existing: &RenderedLifecycle,
    _new: &RenderedLifecycle,
) -> Result<RenderedLifecycle> {
    Err(CrabError::TierProviderUnsupported {
        provider: "s3 lifecycle merge requires the tier-s3 feature".into(),
    })
}

#[cfg(test)]
#[path = "conflict_tests.rs"]
mod tests;
