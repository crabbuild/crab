//! Storage-class metadata for all supported cloud providers.
//!
//! Each variant of [`StorageClass`] maps to a provider-native tier and
//! carries the minimum-retention, minimum-object-size, and
//! archive/warm classification needed by the tiering, GC, and hydrate
//! subsystems.

use serde::{Deserialize, Serialize};

use super::provider::Provider;

/// Provider-native storage class.
///
/// Covers S3, GCS, and Azure Blob classes that Crab interacts with.
/// Unrecognised class strings from provider APIs map to [`Unknown`].
///
/// [`Unknown`]: StorageClass::Unknown
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
pub enum StorageClass {
    // ── AWS S3 ──────────────────────────────────────────────────────
    S3Standard,
    S3IntelligentTiering,
    S3StandardIa,
    S3OneZoneIa,
    S3GlacierInstantRetrieval,
    S3GlacierFlexibleRetrieval,
    S3GlacierDeepArchive,

    // ── Google Cloud Storage ────────────────────────────────────────
    GcsStandard,
    GcsNearline,
    GcsColdline,
    GcsArchive,

    // ── Azure Blob Storage ──────────────────────────────────────────
    AzureHot,
    AzureCool,
    AzureCold,
    AzureArchive,

    // ── Fallback ────────────────────────────────────────────────────
    /// Returned when the provider reports a class string we don't
    /// recognise. Treated as warm with no retention minimum.
    Unknown,
}

impl StorageClass {
    /// Minimum retention period in days before deletion avoids an
    /// early-deletion penalty. Returns `0` for classes with no minimum.
    pub fn min_retention_days(&self) -> u32 {
        match self {
            // S3
            Self::S3Standard | Self::S3IntelligentTiering => 0,
            Self::S3StandardIa | Self::S3OneZoneIa => 30,
            Self::S3GlacierInstantRetrieval | Self::S3GlacierFlexibleRetrieval => 90,
            Self::S3GlacierDeepArchive => 180,

            // GCS
            Self::GcsStandard => 0,
            Self::GcsNearline => 30,
            Self::GcsColdline => 90,
            Self::GcsArchive => 365,

            // Azure
            Self::AzureHot => 0,
            Self::AzureCool => 30,
            Self::AzureCold => 90,
            Self::AzureArchive => 180,

            Self::Unknown => 0,
        }
    }

    /// Minimum billable object size in bytes. Objects smaller than this
    /// are billed as if they were this size.
    ///
    /// S3 Glacier classes: 40 KiB (40 960 bytes).
    /// S3 IA classes: 128 KB (128 000 bytes).
    /// All others: 0 (no minimum).
    pub fn min_object_size_bytes(&self) -> u64 {
        match self {
            Self::S3GlacierInstantRetrieval
            | Self::S3GlacierFlexibleRetrieval
            | Self::S3GlacierDeepArchive => 40_960,

            Self::S3StandardIa | Self::S3OneZoneIa => 128_000,

            _ => 0,
        }
    }

    /// Whether this class requires a `RestoreObject` call before the
    /// object can be read.
    ///
    /// Only classes that truly need a restore step return `true`:
    /// - S3 Glacier Flexible Retrieval
    /// - S3 Glacier Deep Archive
    /// - Azure Archive
    ///
    /// Glacier Instant Retrieval and GCS Archive are **not** archive
    /// classes — they are readable directly (at a retrieval fee).
    pub fn is_archive_class(&self) -> bool {
        matches!(
            self,
            Self::S3GlacierFlexibleRetrieval | Self::S3GlacierDeepArchive | Self::AzureArchive
        )
    }

    /// Whether this class can be read directly without a restore step.
    ///
    /// All non-archive classes are warm. `Unknown` is treated as warm
    /// for backward compatibility (the object is assumed readable).
    pub fn is_warm_class(&self) -> bool {
        !self.is_archive_class()
    }

    /// Map a provider-native class string to a [`StorageClass`].
    ///
    /// Matching is case-insensitive. Unrecognised strings map to
    /// [`StorageClass::Unknown`].
    pub fn from_provider_str(provider: &Provider, s: &str) -> Self {
        let lower = s.to_ascii_lowercase();
        match provider {
            Provider::S3 => Self::from_s3_str(&lower),
            Provider::Gcs => Self::from_gcs_str(&lower),
            Provider::Azure => Self::from_azure_str(&lower),
        }
    }

    fn from_s3_str(s: &str) -> Self {
        match s {
            "standard" => Self::S3Standard,
            "intelligent_tiering" | "intelligent-tiering" => Self::S3IntelligentTiering,
            "standard_ia" | "standard-ia" => Self::S3StandardIa,
            "onezone_ia" | "onezone-ia" => Self::S3OneZoneIa,
            "glacier_ir"
            | "glacier-ir"
            | "glacier_instant_retrieval"
            | "glacier-instant-retrieval" => Self::S3GlacierInstantRetrieval,
            "glacier" | "glacier_flexible_retrieval" | "glacier-flexible-retrieval" => {
                Self::S3GlacierFlexibleRetrieval
            }
            "deep_archive" | "deep-archive" | "glacier_deep_archive" | "glacier-deep-archive" => {
                Self::S3GlacierDeepArchive
            }
            _ => Self::Unknown,
        }
    }

    fn from_gcs_str(s: &str) -> Self {
        match s {
            "standard" => Self::GcsStandard,
            "nearline" => Self::GcsNearline,
            "coldline" => Self::GcsColdline,
            "archive" => Self::GcsArchive,
            _ => Self::Unknown,
        }
    }

    fn from_azure_str(s: &str) -> Self {
        match s {
            "hot" => Self::AzureHot,
            "cool" => Self::AzureCool,
            "cold" => Self::AzureCold,
            "archive" => Self::AzureArchive,
            _ => Self::Unknown,
        }
    }
}

impl std::fmt::Display for StorageClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::S3Standard => write!(f, "S3 Standard"),
            Self::S3IntelligentTiering => write!(f, "S3 Intelligent-Tiering"),
            Self::S3StandardIa => write!(f, "S3 Standard-IA"),
            Self::S3OneZoneIa => write!(f, "S3 One Zone-IA"),
            Self::S3GlacierInstantRetrieval => write!(f, "S3 Glacier Instant Retrieval"),
            Self::S3GlacierFlexibleRetrieval => write!(f, "S3 Glacier Flexible Retrieval"),
            Self::S3GlacierDeepArchive => write!(f, "S3 Glacier Deep Archive"),
            Self::GcsStandard => write!(f, "GCS Standard"),
            Self::GcsNearline => write!(f, "GCS Nearline"),
            Self::GcsColdline => write!(f, "GCS Coldline"),
            Self::GcsArchive => write!(f, "GCS Archive"),
            Self::AzureHot => write!(f, "Azure Hot"),
            Self::AzureCool => write!(f, "Azure Cool"),
            Self::AzureCold => write!(f, "Azure Cold"),
            Self::AzureArchive => write!(f, "Azure Archive"),
            Self::Unknown => write!(f, "Unknown"),
        }
    }
}

#[cfg(test)]
#[path = "classes_tests.rs"]
mod tests;
