use super::*;

#[test]
fn bucket_identity_normalizes_case_and_trailing_slashes() {
    let canonical = BucketIdentity::new(StorageProviderKind::S3, "my-bucket", "my-bucket");
    assert_eq!(
        canonical,
        BucketIdentity::new(StorageProviderKind::S3, "My-Bucket", "my-bucket")
    );
    assert_eq!(
        canonical,
        BucketIdentity::new(StorageProviderKind::S3, "my-bucket/", "MY-BUCKET/")
    );
}

#[test]
fn bucket_identity_distinguishes_clouds() {
    let s3 = BucketIdentity::new(StorageProviderKind::S3, "foo", "foo");
    let gcs = BucketIdentity::new(StorageProviderKind::Gcs, "foo", "foo");
    let azure = BucketIdentity::new(StorageProviderKind::Azure, "foo", "foo");
    let local = BucketIdentity::new(StorageProviderKind::Local, "foo", "foo");

    assert_ne!(s3, gcs);
    assert_ne!(s3, azure);
    assert_ne!(s3, local);
}

#[test]
fn local_unset_is_empty_local_identity() {
    assert_eq!(
        BucketIdentity::local_unset(),
        BucketIdentity {
            cloud: StorageProviderKind::Local,
            host: String::new(),
            container: String::new(),
        }
    );
}

#[test]
fn storage_provider_kind_parses_cloud_aliases() {
    for alias in ["aws", "s3"] {
        assert_eq!(
            StorageProviderKind::parse_cloud_alias(alias),
            Some(StorageProviderKind::S3)
        );
    }
    for alias in ["gcp", "gcs", "gs", "google"] {
        assert_eq!(
            StorageProviderKind::parse_cloud_alias(alias),
            Some(StorageProviderKind::Gcs)
        );
    }
    for alias in ["azure", "az", "abs"] {
        assert_eq!(
            StorageProviderKind::parse_cloud_alias(alias),
            Some(StorageProviderKind::Azure)
        );
    }
}

#[test]
fn storage_provider_kind_rejects_local_aliases_for_cloud_parse() {
    assert_eq!(StorageProviderKind::parse_cloud_alias("local"), None);
    assert_eq!(StorageProviderKind::parse_cloud_alias("file"), None);
}
