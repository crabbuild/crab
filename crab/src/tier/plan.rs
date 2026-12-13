//! Plan builder for lifecycle tiering rules.
//!
//! [`build`] is a **pure** function — it takes a [`TierConfig`] and a
//! [`BucketProbe`] (pre-fetched by the caller) and returns a
//! [`TierPlan`] without making any network calls. The caller is
//! responsible for probing the bucket and passing the results in.
//!
//! The only tier-eligible prefix in V1 is `.crab/xorbs/`. Rules are
//! deterministic: given the same config and probe, the output is
//! byte-identical.

use crate::core::config::TierConfig;
use crate::core::error::Result;

use super::classes::StorageClass;
use super::provider::{Provider, TierPlan, TierRule, Transition};

/// The only tier-eligible prefix in V1.
const XORBS_PREFIX: &str = ".crab/xorbs/";

/// Results of probing a bucket before plan generation.
///
/// The caller fetches this information via provider APIs and passes it
/// into [`build`]. Keeping the probe separate from the plan builder
/// means the builder is pure and trivially testable.
#[derive(Debug, Clone)]
pub struct BucketProbe {
    /// Cloud provider hosting the bucket.
    pub provider: Provider,
    /// Whether bucket versioning is enabled.
    pub versioning_enabled: bool,
    /// Whether object-lock is enabled on the bucket.
    pub object_lock_enabled: bool,
    /// IDs of existing lifecycle rules already on the bucket.
    pub existing_rule_ids: Vec<String>,
}

/// Build a [`TierPlan`] from configuration and a pre-fetched bucket probe.
///
/// This function is pure — no network calls. It:
///
/// 1. Uses the probe to determine provider, versioning, and object-lock state.
/// 2. Targets the `.crab/xorbs/` prefix (the only tier-eligible prefix in V1).
/// 3. Computes transition rules from `cfg.to_ia_days` and `cfg.to_deep_days`.
/// 4. Applies per-class `min_object_size_bytes` clamps via [`StorageClass::min_object_size_bytes`].
/// 5. Sets `noncurrent_expiration_days` when versioning is enabled.
/// 6. Returns a [`TierPlan`] with deterministic `crab-`-prefixed rule IDs.
pub fn build(cfg: &TierConfig, probe: &BucketProbe) -> Result<TierPlan> {
    let mut rules = Vec::new();

    // Determine the provider-appropriate storage classes for IA and deep-cold.
    let ia_class = default_ia_class(probe.provider);
    let deep_class = default_deep_class(probe.provider);

    // IA transition rule.
    if cfg.to_ia_days > 0 {
        let min_size = ia_class.min_object_size_bytes();
        let noncurrent_expiration_days = if probe.versioning_enabled {
            Some(cfg.noncurrent_days)
        } else {
            None
        };

        rules.push(TierRule {
            id: format!("crab-xorbs-to-{}", class_slug(ia_class)),
            prefix: XORBS_PREFIX.to_string(),
            transitions: vec![Transition {
                days: cfg.to_ia_days,
                to_class: ia_class,
            }],
            noncurrent_expiration_days,
            min_object_size_bytes: if min_size > 0 { Some(min_size) } else { None },
        });
    }

    // Deep-cold transition rule.
    if cfg.to_deep_days > 0 {
        let min_size = deep_class.min_object_size_bytes();
        let noncurrent_expiration_days = if probe.versioning_enabled {
            Some(cfg.noncurrent_days)
        } else {
            None
        };

        rules.push(TierRule {
            id: format!("crab-xorbs-to-{}", class_slug(deep_class)),
            prefix: XORBS_PREFIX.to_string(),
            transitions: vec![Transition {
                days: cfg.to_deep_days,
                to_class: deep_class,
            }],
            noncurrent_expiration_days,
            min_object_size_bytes: if min_size > 0 { Some(min_size) } else { None },
        });
    }

    Ok(TierPlan {
        provider: probe.provider,
        rules,
        versioning_enabled: probe.versioning_enabled,
        object_lock_enabled: probe.object_lock_enabled,
    })
}

/// Map a provider to its default warm-cold (IA-equivalent) storage class.
fn default_ia_class(provider: Provider) -> StorageClass {
    match provider {
        Provider::S3 => StorageClass::S3StandardIa,
        Provider::Gcs => StorageClass::GcsNearline,
        Provider::Azure => StorageClass::AzureCool,
    }
}

/// Map a provider to its default deep-cold storage class.
fn default_deep_class(provider: Provider) -> StorageClass {
    match provider {
        Provider::S3 => StorageClass::S3GlacierFlexibleRetrieval,
        Provider::Gcs => StorageClass::GcsArchive,
        Provider::Azure => StorageClass::AzureArchive,
    }
}

/// Short slug for a storage class, used in rule IDs.
///
/// Rule IDs follow the pattern `crab-xorbs-to-<slug>`.
fn class_slug(class: StorageClass) -> &'static str {
    match class {
        StorageClass::S3StandardIa => "ia",
        StorageClass::S3OneZoneIa => "onezone-ia",
        StorageClass::S3IntelligentTiering => "intelligent-tiering",
        StorageClass::S3GlacierInstantRetrieval => "glacier-ir",
        StorageClass::S3GlacierFlexibleRetrieval => "glacier",
        StorageClass::S3GlacierDeepArchive => "deep-archive",
        StorageClass::GcsNearline => "nearline",
        StorageClass::GcsColdline => "coldline",
        StorageClass::GcsArchive => "archive",
        StorageClass::AzureCool => "cool",
        StorageClass::AzureCold => "cold",
        StorageClass::AzureArchive => "archive",
        // Standard / hot / unknown classes shouldn't appear as
        // transition targets, but provide a slug defensively.
        StorageClass::S3Standard => "standard",
        StorageClass::GcsStandard => "standard",
        StorageClass::AzureHot => "hot",
        StorageClass::Unknown => "unknown",
    }
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod tests;
