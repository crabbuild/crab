use super::*;

// ── min_retention_days ──────────────────────────────────────────

#[test]
fn min_retention_days_s3_classes() {
    assert_eq!(StorageClass::S3Standard.min_retention_days(), 0);
    assert_eq!(StorageClass::S3IntelligentTiering.min_retention_days(), 0);
    assert_eq!(StorageClass::S3StandardIa.min_retention_days(), 30);
    assert_eq!(StorageClass::S3OneZoneIa.min_retention_days(), 30);
    assert_eq!(
        StorageClass::S3GlacierInstantRetrieval.min_retention_days(),
        90
    );
    assert_eq!(
        StorageClass::S3GlacierFlexibleRetrieval.min_retention_days(),
        90
    );
    assert_eq!(StorageClass::S3GlacierDeepArchive.min_retention_days(), 180);
}

#[test]
fn min_retention_days_gcs_classes() {
    assert_eq!(StorageClass::GcsStandard.min_retention_days(), 0);
    assert_eq!(StorageClass::GcsNearline.min_retention_days(), 30);
    assert_eq!(StorageClass::GcsColdline.min_retention_days(), 90);
    assert_eq!(StorageClass::GcsArchive.min_retention_days(), 365);
}

#[test]
fn min_retention_days_azure_classes() {
    assert_eq!(StorageClass::AzureHot.min_retention_days(), 0);
    assert_eq!(StorageClass::AzureCool.min_retention_days(), 30);
    assert_eq!(StorageClass::AzureCold.min_retention_days(), 90);
    assert_eq!(StorageClass::AzureArchive.min_retention_days(), 180);
}

#[test]
fn min_retention_days_unknown_is_zero() {
    assert_eq!(StorageClass::Unknown.min_retention_days(), 0);
}

// ── min_object_size_bytes ───────────────────────────────────────

#[test]
fn min_object_size_s3_glacier_classes() {
    assert_eq!(
        StorageClass::S3GlacierInstantRetrieval.min_object_size_bytes(),
        40_960
    );
    assert_eq!(
        StorageClass::S3GlacierFlexibleRetrieval.min_object_size_bytes(),
        40_960
    );
    assert_eq!(
        StorageClass::S3GlacierDeepArchive.min_object_size_bytes(),
        40_960
    );
}

#[test]
fn min_object_size_s3_ia_classes() {
    assert_eq!(StorageClass::S3StandardIa.min_object_size_bytes(), 128_000);
    assert_eq!(StorageClass::S3OneZoneIa.min_object_size_bytes(), 128_000);
}

#[test]
fn min_object_size_zero_for_standard_and_it() {
    assert_eq!(StorageClass::S3Standard.min_object_size_bytes(), 0);
    assert_eq!(
        StorageClass::S3IntelligentTiering.min_object_size_bytes(),
        0
    );
}

#[test]
fn min_object_size_zero_for_gcs() {
    assert_eq!(StorageClass::GcsStandard.min_object_size_bytes(), 0);
    assert_eq!(StorageClass::GcsNearline.min_object_size_bytes(), 0);
    assert_eq!(StorageClass::GcsColdline.min_object_size_bytes(), 0);
    assert_eq!(StorageClass::GcsArchive.min_object_size_bytes(), 0);
}

#[test]
fn min_object_size_zero_for_azure() {
    assert_eq!(StorageClass::AzureHot.min_object_size_bytes(), 0);
    assert_eq!(StorageClass::AzureCool.min_object_size_bytes(), 0);
    assert_eq!(StorageClass::AzureCold.min_object_size_bytes(), 0);
    assert_eq!(StorageClass::AzureArchive.min_object_size_bytes(), 0);
}

#[test]
fn min_object_size_unknown_is_zero() {
    assert_eq!(StorageClass::Unknown.min_object_size_bytes(), 0);
}

// ── is_archive_class ────────────────────────────────────────────

#[test]
fn archive_classes_require_restore() {
    assert!(StorageClass::S3GlacierFlexibleRetrieval.is_archive_class());
    assert!(StorageClass::S3GlacierDeepArchive.is_archive_class());
    assert!(StorageClass::AzureArchive.is_archive_class());
}

#[test]
fn glacier_instant_retrieval_is_not_archive() {
    assert!(!StorageClass::S3GlacierInstantRetrieval.is_archive_class());
}

#[test]
fn gcs_archive_is_not_archive_class() {
    assert!(!StorageClass::GcsArchive.is_archive_class());
}

#[test]
fn non_archive_classes() {
    let non_archive = [
        StorageClass::S3Standard,
        StorageClass::S3IntelligentTiering,
        StorageClass::S3StandardIa,
        StorageClass::S3OneZoneIa,
        StorageClass::S3GlacierInstantRetrieval,
        StorageClass::GcsStandard,
        StorageClass::GcsNearline,
        StorageClass::GcsColdline,
        StorageClass::GcsArchive,
        StorageClass::AzureHot,
        StorageClass::AzureCool,
        StorageClass::AzureCold,
        StorageClass::Unknown,
    ];
    for class in non_archive {
        assert!(
            !class.is_archive_class(),
            "{class:?} should not be an archive class"
        );
    }
}

// ── is_warm_class ───────────────────────────────────────────────

#[test]
fn warm_classes_readable_directly() {
    let warm = [
        StorageClass::S3Standard,
        StorageClass::S3IntelligentTiering,
        StorageClass::S3StandardIa,
        StorageClass::S3OneZoneIa,
        StorageClass::S3GlacierInstantRetrieval,
        StorageClass::GcsStandard,
        StorageClass::GcsNearline,
        StorageClass::GcsColdline,
        StorageClass::GcsArchive,
        StorageClass::AzureHot,
        StorageClass::AzureCool,
        StorageClass::AzureCold,
        StorageClass::Unknown,
    ];
    for class in warm {
        assert!(class.is_warm_class(), "{class:?} should be a warm class");
    }
}

#[test]
fn archive_classes_are_not_warm() {
    assert!(!StorageClass::S3GlacierFlexibleRetrieval.is_warm_class());
    assert!(!StorageClass::S3GlacierDeepArchive.is_warm_class());
    assert!(!StorageClass::AzureArchive.is_warm_class());
}

// ── from_provider_str: S3 ───────────────────────────────────────

#[test]
fn from_provider_str_s3_standard() {
    assert_eq!(
        StorageClass::from_provider_str(&Provider::S3, "STANDARD"),
        StorageClass::S3Standard
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::S3, "standard"),
        StorageClass::S3Standard
    );
}

#[test]
fn from_provider_str_s3_intelligent_tiering() {
    assert_eq!(
        StorageClass::from_provider_str(&Provider::S3, "INTELLIGENT_TIERING"),
        StorageClass::S3IntelligentTiering
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::S3, "intelligent-tiering"),
        StorageClass::S3IntelligentTiering
    );
}

#[test]
fn from_provider_str_s3_standard_ia() {
    assert_eq!(
        StorageClass::from_provider_str(&Provider::S3, "STANDARD_IA"),
        StorageClass::S3StandardIa
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::S3, "standard-ia"),
        StorageClass::S3StandardIa
    );
}

#[test]
fn from_provider_str_s3_onezone_ia() {
    assert_eq!(
        StorageClass::from_provider_str(&Provider::S3, "ONEZONE_IA"),
        StorageClass::S3OneZoneIa
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::S3, "onezone-ia"),
        StorageClass::S3OneZoneIa
    );
}

#[test]
fn from_provider_str_s3_glacier_instant_retrieval() {
    assert_eq!(
        StorageClass::from_provider_str(&Provider::S3, "GLACIER_IR"),
        StorageClass::S3GlacierInstantRetrieval
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::S3, "glacier-ir"),
        StorageClass::S3GlacierInstantRetrieval
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::S3, "GLACIER_INSTANT_RETRIEVAL"),
        StorageClass::S3GlacierInstantRetrieval
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::S3, "glacier-instant-retrieval"),
        StorageClass::S3GlacierInstantRetrieval
    );
}

#[test]
fn from_provider_str_s3_glacier_flexible_retrieval() {
    assert_eq!(
        StorageClass::from_provider_str(&Provider::S3, "GLACIER"),
        StorageClass::S3GlacierFlexibleRetrieval
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::S3, "GLACIER_FLEXIBLE_RETRIEVAL"),
        StorageClass::S3GlacierFlexibleRetrieval
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::S3, "glacier-flexible-retrieval"),
        StorageClass::S3GlacierFlexibleRetrieval
    );
}

#[test]
fn from_provider_str_s3_glacier_deep_archive() {
    assert_eq!(
        StorageClass::from_provider_str(&Provider::S3, "DEEP_ARCHIVE"),
        StorageClass::S3GlacierDeepArchive
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::S3, "deep-archive"),
        StorageClass::S3GlacierDeepArchive
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::S3, "GLACIER_DEEP_ARCHIVE"),
        StorageClass::S3GlacierDeepArchive
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::S3, "glacier-deep-archive"),
        StorageClass::S3GlacierDeepArchive
    );
}

// ── from_provider_str: GCS ──────────────────────────────────────

#[test]
fn from_provider_str_gcs_standard() {
    assert_eq!(
        StorageClass::from_provider_str(&Provider::Gcs, "STANDARD"),
        StorageClass::GcsStandard
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::Gcs, "standard"),
        StorageClass::GcsStandard
    );
}

#[test]
fn from_provider_str_gcs_nearline() {
    assert_eq!(
        StorageClass::from_provider_str(&Provider::Gcs, "NEARLINE"),
        StorageClass::GcsNearline
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::Gcs, "nearline"),
        StorageClass::GcsNearline
    );
}

#[test]
fn from_provider_str_gcs_coldline() {
    assert_eq!(
        StorageClass::from_provider_str(&Provider::Gcs, "COLDLINE"),
        StorageClass::GcsColdline
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::Gcs, "coldline"),
        StorageClass::GcsColdline
    );
}

#[test]
fn from_provider_str_gcs_archive() {
    assert_eq!(
        StorageClass::from_provider_str(&Provider::Gcs, "ARCHIVE"),
        StorageClass::GcsArchive
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::Gcs, "archive"),
        StorageClass::GcsArchive
    );
}

// ── from_provider_str: Azure ────────────────────────────────────

#[test]
fn from_provider_str_azure_hot() {
    assert_eq!(
        StorageClass::from_provider_str(&Provider::Azure, "HOT"),
        StorageClass::AzureHot
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::Azure, "hot"),
        StorageClass::AzureHot
    );
}

#[test]
fn from_provider_str_azure_cool() {
    assert_eq!(
        StorageClass::from_provider_str(&Provider::Azure, "COOL"),
        StorageClass::AzureCool
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::Azure, "cool"),
        StorageClass::AzureCool
    );
}

#[test]
fn from_provider_str_azure_cold() {
    assert_eq!(
        StorageClass::from_provider_str(&Provider::Azure, "COLD"),
        StorageClass::AzureCold
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::Azure, "cold"),
        StorageClass::AzureCold
    );
}

#[test]
fn from_provider_str_azure_archive() {
    assert_eq!(
        StorageClass::from_provider_str(&Provider::Azure, "ARCHIVE"),
        StorageClass::AzureArchive
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::Azure, "archive"),
        StorageClass::AzureArchive
    );
}

// ── from_provider_str: Unknown ──────────────────────────────────

#[test]
fn from_provider_str_unknown_s3() {
    assert_eq!(
        StorageClass::from_provider_str(&Provider::S3, "REDUCED_REDUNDANCY"),
        StorageClass::Unknown
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::S3, ""),
        StorageClass::Unknown
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::S3, "not-a-class"),
        StorageClass::Unknown
    );
}

#[test]
fn from_provider_str_unknown_gcs() {
    assert_eq!(
        StorageClass::from_provider_str(&Provider::Gcs, "DURABLE_REDUCED_AVAILABILITY"),
        StorageClass::Unknown
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::Gcs, ""),
        StorageClass::Unknown
    );
}

#[test]
fn from_provider_str_unknown_azure() {
    assert_eq!(
        StorageClass::from_provider_str(&Provider::Azure, "premium"),
        StorageClass::Unknown
    );
    assert_eq!(
        StorageClass::from_provider_str(&Provider::Azure, ""),
        StorageClass::Unknown
    );
}

// ── warm / archive are complementary ────────────────────────────

#[test]
fn warm_and_archive_are_complementary() {
    let all = [
        StorageClass::S3Standard,
        StorageClass::S3IntelligentTiering,
        StorageClass::S3StandardIa,
        StorageClass::S3OneZoneIa,
        StorageClass::S3GlacierInstantRetrieval,
        StorageClass::S3GlacierFlexibleRetrieval,
        StorageClass::S3GlacierDeepArchive,
        StorageClass::GcsStandard,
        StorageClass::GcsNearline,
        StorageClass::GcsColdline,
        StorageClass::GcsArchive,
        StorageClass::AzureHot,
        StorageClass::AzureCool,
        StorageClass::AzureCold,
        StorageClass::AzureArchive,
        StorageClass::Unknown,
    ];
    for class in all {
        assert_ne!(
            class.is_archive_class(),
            class.is_warm_class(),
            "{class:?} must be exactly one of archive or warm"
        );
    }
}
