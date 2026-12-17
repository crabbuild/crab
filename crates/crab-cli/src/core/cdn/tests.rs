use super::*;

#[test]
fn cdn_qualification_requires_the_exact_native_origin_and_prefix() {
    let prefix = "crab-cdn-qualification/approved";
    for origin in [
        "s3://qualification-bucket",
        "gs://qualification-bucket",
        "https://primaryacct.blob.core.windows.net/container",
    ] {
        let expected = QualificationTarget {
            origin: origin.into(),
            repository_prefix: prefix.into(),
            read: None,
        };
        assert!(expected.require_exact(Some(origin), prefix).is_ok());
        for (actual, path) in [
            (Some(origin), "crab-cdn-qualification/approved-neighbor"),
            (Some(origin), "crab-cdn-qualification/approved/view"),
            (
                Some("https://otheracct.blob.core.windows.net/container"),
                prefix,
            ),
            (None, prefix),
        ] {
            assert!(matches!(
                expected.require_exact(actual, path),
                Err(CrabError::AuthFailed { .. })
            ));
        }
    }
}

#[test]
fn cdn_qualification_read_checks_viewer_state_and_cache_root() {
    use std::{path::Path, sync::Arc};

    use object_store::memory::InMemory;

    let cache = Path::new("scratch-cache");
    let native = Store::new(Arc::new(InMemory::new())).with_target_identity([3; 32]);
    let origin = QualificationRead {
        binding_sha256: String::new(),
        cache_root_sha256: qualification_digest("scratch-cache"),
        public_export_sha256: String::new(),
        mount_global_prefix_sha256: None,
    };
    assert!(origin.verify(&native, cache).is_ok());
    let edge = native
        .clone()
        .with_cdn_route(CdnRoute::new(
            [3; 32],
            "crab-cdn-qualification/viewer".into(),
            None,
            CdnAccess::Public,
            CdnTransport::loopback_fixture(([127, 0, 0, 1], 9876).into()).unwrap(),
            Duration::from_secs(2),
        ))
        .unwrap();
    let expected = QualificationRead {
        binding_sha256: qualification_digest("public\nhttp://127.0.0.1:9876"),
        cache_root_sha256: origin.cache_root_sha256.clone(),
        public_export_sha256: String::new(),
        mount_global_prefix_sha256: None,
    };
    assert!(expected.verify(&edge, cache).is_ok());
    assert!(matches!(
        origin.verify(&edge, cache),
        Err(CrabError::AuthFailed { .. })
    ));
    assert!(matches!(
        expected.verify(&native, cache),
        Err(CrabError::AuthFailed { .. })
    ));
    assert!(matches!(
        expected.verify(&edge, Path::new("ambient-cache")),
        Err(CrabError::AuthFailed { .. })
    ));
    let approved = QualificationRead {
        public_export_sha256: qualification_digest("approved public export"),
        ..expected
    };
    assert!(matches!(
        approved.verify(&edge, cache),
        Err(CrabError::AuthFailed { .. })
    ));
}

#[test]
fn cdn_qualification_uses_the_effective_view_and_checks_for_routed_reads() {
    use std::sync::Arc;

    use object_store::memory::InMemory;

    let origin = "s3://qualification-bucket";
    let prefix = "crab-cdn-qualification/approved";
    let expected = QualificationTarget {
        origin: origin.into(),
        repository_prefix: prefix.into(),
        read: None,
    };
    let base = Store::new(Arc::new(InMemory::new()))
        .with_target_identity([1; 32])
        .with_native_cdn_origin(Some(origin.into()));
    assert!(expected.verify(&base, prefix).is_ok());

    let scoped = base.clone().with_storage_scope(crab_storage::StorageScope {
        repo_prefix: format!("{prefix}/view"),
        global_prefix: format!("{prefix}/view/.crab"),
        source_repo: prefix.into(),
        scope_hash: "a".repeat(64),
    });
    let routed = base.with_read_routes(vec![(format!("{prefix}/v2"), Arc::new(InMemory::new()))]);
    for store in [scoped, routed] {
        assert!(matches!(
            expected.verify(&store, prefix),
            Err(CrabError::AuthFailed { .. })
        ));
    }
}

#[cfg(any(feature = "fuse", feature = "nfs"))]
#[test]
fn cdn_qualification_mount_requires_the_approved_projected_content_layout() {
    use std::{path::Path, sync::Arc};

    use object_store::memory::InMemory;

    let origin = "s3://qualification-bucket";
    let source = "crab-cdn-qualification/approved";
    let prefix = format!("{source}/view");
    let global = format!("{prefix}/.crab");
    let cache = Path::new("scratch-cache");
    let expected = QualificationTarget {
        origin: origin.into(),
        repository_prefix: prefix.clone(),
        read: Some(QualificationRead {
            binding_sha256: String::new(),
            cache_root_sha256: qualification_digest("scratch-cache"),
            public_export_sha256: String::new(),
            mount_global_prefix_sha256: Some(qualification_digest(&global)),
        }),
    };
    let base = Store::new(Arc::new(InMemory::new()))
        .with_target_identity([1; 32])
        .with_native_cdn_origin(Some(origin.into()));
    let scoped = base.clone().with_storage_scope(crab_storage::StorageScope {
        repo_prefix: prefix.clone(),
        global_prefix: global.clone(),
        source_repo: source.into(),
        scope_hash: "a".repeat(64),
    });
    let layout = |store, repo: &str, global: &str| {
        crate::storage::StoreLayout::with_global_prefix(
            crate::storage::Store::from_storage(store),
            repo.into(),
            global.into(),
        )
    };
    let approved = layout(scoped.clone(), &prefix, &global);
    assert!(expected.verify_mount(&approved, cache).is_ok());

    let routed = scoped
        .clone()
        .with_read_routes(vec![(format!("{global}/xorbs"), Arc::new(InMemory::new()))]);
    for invalid in [
        layout(scoped.clone(), source, &global),
        layout(scoped, &prefix, crab_storage::GLOBAL_PREFIX),
        layout(base, &prefix, &global),
        layout(routed, &prefix, &global),
    ] {
        assert!(matches!(
            expected.verify_mount(&invalid, cache),
            Err(CrabError::AuthFailed { .. })
        ));
    }
    assert!(matches!(
        expected.verify_mount(&approved, Path::new("ambient-cache")),
        Err(CrabError::AuthFailed { .. })
    ));
}

#[test]
fn private_mapping_needs_exact_source_prefix() {
    let mut entries = [toml::from_str::<CdnBinding>(
        r#"
            origin = "s3://models"
            repo_prefix = "org/demo"
            base_url = "https://downloads.example.com/"
        "#,
    )
    .unwrap()];
    CdnBinding::validate_all(&mut entries).unwrap();
    assert!(
        CdnBinding::private_request(&entries, "models", "org/demo2")
            .unwrap()
            .is_none()
    );
    assert!(
        CdnBinding::private_request(&entries, "other", "org/demo")
            .unwrap()
            .is_none()
    );
    assert!(CdnBinding::private_request(&entries, "models", "org/demo").is_err());
    let mut auth = AuthConfig {
        provider: AuthProvider::CrabAuth,
        auth_endpoint: Some("https://auth.example.com/v1/credentials".into()),
        ..AuthConfig::default()
    };
    CdnBinding::bind_trusted_issuer(&mut entries, &auth);
    auth.auth_endpoint = Some("https://repo-override.example.com/v1/credentials".into());
    let (request, issuer) = CdnBinding::private_request(&entries, "models", "org/demo")
        .unwrap()
        .unwrap();
    assert_eq!(request[0].base_url, "https://downloads.example.com");
    assert_eq!(
        issuer.auth_endpoint.as_deref(),
        Some("https://auth.example.com/v1/credentials")
    );
}

#[test]
fn private_mapping_keeps_native_origins_distinct_for_shared_container_names() {
    let origins = [
        "s3://models",
        "gs://models",
        "https://accountone.blob.core.windows.net/models",
        "https://accounttwo.blob.core.windows.net/models",
    ];
    let mut entries = origins.into_iter().enumerate().map(|(index, origin)| {
        toml::from_str::<CdnBinding>(&format!(
            "origin = {origin:?}\nrepo_prefix = \"org/demo\"\nbase_url = \"https://edge{index}.example.com\""
        ))
        .unwrap()
    }).collect::<Vec<_>>();
    CdnBinding::validate_all(&mut entries).unwrap();
    CdnBinding::bind_trusted_issuer(
        &mut entries,
        &AuthConfig {
            provider: AuthProvider::CrabAuth,
            ..AuthConfig::default()
        },
    );
    let (approved, _) = CdnBinding::private_request(&entries, "models", "org/demo")
        .unwrap()
        .unwrap();
    assert_eq!(
        approved
            .iter()
            .map(|item| item.origin.as_str())
            .collect::<Vec<_>>(),
        origins
    );
    for (cloud, origin) in [
        (StorageProviderKind::S3, origins[0]),
        (StorageProviderKind::Gcs, origins[1]),
        (StorageProviderKind::Azure, origins[2]),
        (StorageProviderKind::Azure, origins[3]),
    ] {
        let store = Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()))
            .with_bucket_identity(crab_storage::BucketIdentity::new(
                cloud, "fixture", "models",
            ))
            .with_native_cdn_origin(Some(origin.to_owned()));
        let (deployment, _) =
            CdnBinding::private_request_for_selected_origin(&entries, &store, "org/demo")
                .unwrap()
                .unwrap();
        assert_eq!(deployment.origin, origin);
        assert!(
            CdnBinding::private_request_for_selected_origin(&entries, &store, "org/demo2")
                .unwrap()
                .is_none()
        );
        assert!(
            CdnBinding::private_request_for_selected_origin(
                &entries,
                &store.with_native_cdn_origin(None),
                "org/demo",
            )
            .is_err()
        );
    }
}

#[test]
fn different_origins_cannot_share_the_same_resulting_viewer_path() {
    let first = r#"
            origin = "s3://models"
            repo_prefix = "org/demo"
            base_url = "https://edge.example.com/"
        "#;
    let second = r#"
            origin = "gs://models"
            repo_prefix = "demo"
            base_url = "https://edge.example.com/org"
        "#;
    let mut entries = [first, second].map(|text| toml::from_str::<CdnBinding>(text).unwrap());
    let error = CdnBinding::validate_all(&mut entries).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("viewer path is bound more than once")
    );
}

#[tokio::test]
async fn public_mapping_rejects_custom_endpoint_on_matching_bucket() {
    let mut entries = [toml::from_str::<CdnBinding>(
        r#"
            origin = "s3://models"
            export_origin = "s3://approved-export"
            repo_prefix = "org/demo"
            base_url = "https://downloads.example.com"
            access = "public"
        "#,
    )
    .unwrap()];
    CdnBinding::validate_all(&mut entries).unwrap();
    let store = Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()))
        .with_bucket_identity(crab_storage::BucketIdentity::new(
            StorageProviderKind::S3,
            "models",
            "models",
        ))
        .with_target_identity([1; 32]);
    assert!(
        CdnBinding::attach_direct(
            &entries,
            store,
            "org/demo",
            Duration::from_secs(10),
            CdnConsumer::Cli
        )
        .await
        .is_err()
    );
}

#[cfg(feature = "provider-cdn-qualification")]
#[tokio::test]
async fn public_binding_loads_the_operator_receipt_before_routing() {
    use object_store::{memory::InMemory, path::Path};

    let directory = tempfile::tempdir().unwrap();
    let origin = "s3://models";
    let prefix = "org/demo";
    let export = "s3://approved-export";
    let viewer = "https://downloads.example.com";
    let relative = format!("v2/pack-layers/aa/{}", "a".repeat(64));
    let approval = crab_storage::cdn::write_publication_fixture(
        directory.path().join("receipt.json"),
        origin,
        export,
        prefix,
        viewer,
        &relative,
        6,
    )
    .unwrap();
    let mut entries = [toml::from_str::<CdnBinding>(&format!(
        r#"
            origin = "{origin}"
            export_origin = "{export}"
            repo_prefix = "{prefix}"
            base_url = "{viewer}"
            access = "public"
            publication = {{ path = {path:?}, sha256 = {digest:?} }}
            "#,
        path = approval.path,
        digest = approval.sha256,
    ))
    .unwrap()];
    CdnBinding::validate_all(&mut entries).unwrap();
    let store = Store::new(std::sync::Arc::new(InMemory::new()))
        .with_bucket_identity(crab_storage::BucketIdentity::new(
            StorageProviderKind::S3,
            "models",
            "models",
        ))
        .with_native_cdn_origin(Some(origin.into()))
        .with_target_identity([1; 32]);
    let routed = CdnBinding::attach_direct(
        &entries,
        store,
        prefix,
        Duration::from_secs(10),
        CdnConsumer::Cli,
    )
    .await
    .unwrap();
    assert!(
        routed
            .cdn_attempt(&Path::from(format!("{prefix}/{relative}")))
            .is_some()
    );
    let fresh = Path::from(format!("{prefix}/v2/pack-layers/bb/{}", "b".repeat(64)));
    assert!(routed.cdn_attempt(&fresh).is_none());
}

#[test]
fn direct_qualification_rejects_service_targets() {
    let target = serde_json::json!({
        "origin": "s3://qualification-bucket",
        "repository_prefix": "crab-cdn-qualification/approved",
        "managed_url": "crab://issuer.example/org/models"
    });
    assert!(serde_json::from_value::<super::QualificationTarget>(target).is_err());
}
