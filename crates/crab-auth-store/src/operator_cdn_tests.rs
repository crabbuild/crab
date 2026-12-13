use super::*;
use object_store::{memory::InMemory, path::Path};

#[tokio::test]
async fn service_cdn_matches_the_resolved_native_origin_and_repository() {
    use crab_storage::{BucketIdentity, StorageProviderKind};
    for (provider, origin, export) in [
        (
            StorageProviderKind::S3,
            "s3://team-models",
            "s3://approved-export",
        ),
        (
            StorageProviderKind::Gcs,
            "gs://team-models",
            "gs://approved-export",
        ),
        (
            StorageProviderKind::Azure,
            "https://teamaccount.blob.core.windows.net/team-models",
            "https://exportaccount.blob.core.windows.net/team-models",
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let hash = "a".repeat(64);
        let relative = format!("v2/history/aa/{hash}");
        let publication = crab_storage::cdn::write_publication_fixture(
            directory.path().join("receipt.json"),
            origin,
            export,
            "org/repo",
            "https://downloads.example.com",
            &relative,
            6,
        )
        .unwrap();
        let store = Store::new(Arc::new(InMemory::new()))
            .with_target_identity([4; 32])
            .with_bucket_identity(BucketIdentity::new(provider, "team-models", "team-models"))
            .with_native_cdn_origin(Some(origin.into()));
        let mut settings = OperatorCdn {
            origin: origin.into(),
            export_origin: Some(export.into()),
            publication: Some(publication),
            approval_sha256: None,
            base_url: "https://downloads.example.com/".into(),
            access: Access::Public,
            issuer: None,
        };
        assert_eq!(
            settings.validate("org/repo").unwrap(),
            "https://downloads.example.com/org/repo"
        );
        let reader = settings
            .read_store(
                &store,
                "org/repo",
                "test",
                Duration::from_secs(30),
                CdnConsumer::Server,
            )
            .await
            .unwrap();
        let key = |prefix| Path::from(format!("{prefix}/{relative}"));
        assert_eq!(
            reader.cdn_attempt(&key("org/repo")).is_some(),
            crab_storage::cdn::qualification_enabled()
        );
        assert!(reader.cdn_attempt(&key("org/repository")).is_none());
        assert!(store.cdn_attempt(&key("org/repo")).is_none());

        settings.origin = match origin {
            "s3://team-models" => "gs://team-models",
            "gs://team-models" => "s3://team-models",
            _ => "https://otheraccount.blob.core.windows.net/team-models",
        }
        .into();
        if provider != StorageProviderKind::Azure {
            settings.export_origin =
                Some(settings.origin.replace("team-models", "approved-export"));
        }
        assert!(matches!(
            settings
                .read_store(
                    &store,
                    "org/repo",
                    "test",
                    Duration::from_secs(30),
                    CdnConsumer::Server
                )
                .await,
            Err(OperatorCdnError::Binding(_)),
        ));
    }
}
