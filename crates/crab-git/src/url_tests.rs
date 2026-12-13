use super::*;

#[test]
fn managed_repository_constructor_requires_exact_normalized_parts() {
    let repository = ManagedRepository::new("code.corp.example", "ml-team", "models").unwrap();
    assert_eq!(
        repository.canonical_url(),
        "crab://code.corp.example/ml-team/models"
    );
    assert!(ManagedRepository::new("code.corp.example", "ML-Team", "models").is_err());
    assert!(ManagedRepository::new("code/corp", "ml-team", "models").is_err());
}

// --- CrabUrl (existing tests, unchanged) ---

#[test]
fn parse_simple_url() {
    let url = CrabUrl::parse("crab://my-bucket/my-repo").unwrap();
    assert_eq!(url.bucket, "my-bucket");
    assert_eq!(url.repo_path, "my-repo");
}

#[test]
fn parse_nested_repo_path() {
    let url = CrabUrl::parse("crab://my-bucket/org/project/repo").unwrap();
    assert_eq!(url.bucket, "my-bucket");
    assert_eq!(url.repo_path, "org/project/repo");
}

#[test]
fn parse_strips_trailing_slash() {
    let url = CrabUrl::parse("crab://my-bucket/repo/").unwrap();
    assert_eq!(url.repo_path, "repo");
}

#[test]
fn object_prefix_matches_repo_path() {
    let url = CrabUrl::parse("crab://bucket/some/path").unwrap();
    assert_eq!(url.object_prefix(), "some/path");
}

#[test]
fn wrong_scheme_rejected() {
    let err = CrabUrl::parse("https://bucket/repo").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("expected crab:// scheme"), "got: {msg}");
}

#[test]
fn missing_bucket_rejected() {
    let err = CrabUrl::parse("crab:///repo").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("missing bucket"), "got: {msg}");
}

#[test]
fn missing_repo_path_rejected() {
    let err = CrabUrl::parse("crab://bucket/").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("missing repo path"), "got: {msg}");
}

#[test]
fn from_gix_url_works() {
    let gix = gix_url::Url::from_bytes(b"crab://bucket/repo".into()).unwrap();
    let url = CrabUrl::from_gix_url(&gix).unwrap();
    assert_eq!(url.bucket, "bucket");
    assert_eq!(url.repo_path, "repo");
}

#[test]
fn bucket_only_no_path_rejected() {
    let err = CrabUrl::parse("crab://bucket").unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("missing repo path") || msg.contains("missing bucket"),
        "got: {msg}"
    );
}

#[test]
fn repository_locator_classifies_hosted_and_direct_urls() {
    let cases = [
        (
            "crab://crab.build/acme/models",
            RepositoryLocator::Managed(ManagedRepository {
                authority: "crab.build".to_owned(),
                organization: "acme".to_owned(),
                repository: "models".to_owned(),
            }),
        ),
        (
            "crab://CRAB.BUILD/acme/models",
            RepositoryLocator::Managed(ManagedRepository {
                authority: "crab.build".to_owned(),
                organization: "acme".to_owned(),
                repository: "models".to_owned(),
            }),
        ),
        (
            "crab://team-bucket/ml/models",
            RepositoryLocator::Direct(DirectRepository {
                bucket: "team-bucket".to_owned(),
                repo_prefix: "ml/models".to_owned(),
            }),
        ),
        (
            "crab://team-bucket/org/project/repo",
            RepositoryLocator::Direct(DirectRepository {
                bucket: "team-bucket".to_owned(),
                repo_prefix: "org/project/repo".to_owned(),
            }),
        ),
    ];

    for (input, expected) in cases {
        assert_eq!(
            RepositoryLocator::parse(input, |_| false).unwrap(),
            expected
        );
    }
}

#[test]
fn repository_locator_rejects_every_ambiguous_managed_shape() {
    for input in [
        "crab://crab.build/acme",
        "crab://crab.build/acme/models/extra",
        "crab://crab.build//acme/models",
        "crab://crab.build/acme/models/",
        "crab://user@crab.build/acme/models",
        "crab://user:secret@crab.build/acme/models",
        "crab://crab.build:443/acme/models",
        "crab://crab.build/acme/models?view=latest",
        "crab://crab.build/acme/models#main",
        "crab://crab.build/Acme/models",
        "crab://crab.build/acme/Models",
        "crab://crab.build/acme%2Fmodels/repo",
    ] {
        assert!(
            matches!(
                RepositoryLocator::parse(input, |_| false),
                Err(UrlError::InvalidManagedRepository { .. })
            ),
            "expected {input} to be rejected as managed"
        );
    }
}

#[test]
fn repository_locator_uses_only_explicit_custom_authority_profiles() {
    let input = "crab://code.corp.example/ml/models";
    let managed =
        RepositoryLocator::parse(input, |authority| authority == "code.corp.example").unwrap();
    let direct = RepositoryLocator::parse(input, |_| false).unwrap();

    assert_eq!(
        managed,
        RepositoryLocator::Managed(ManagedRepository {
            authority: "code.corp.example".to_owned(),
            organization: "ml".to_owned(),
            repository: "models".to_owned(),
        })
    );
    assert_eq!(
        direct,
        RepositoryLocator::Direct(DirectRepository {
            bucket: "code.corp.example".to_owned(),
            repo_prefix: "ml/models".to_owned(),
        })
    );
}

#[test]
fn configured_custom_authority_never_falls_back_after_validation_failure() {
    let result =
        RepositoryLocator::parse("crab://code.corp.example/ml/models/extra", |authority| {
            authority == "code.corp.example"
        });

    assert!(matches!(
        result,
        Err(UrlError::InvalidManagedRepository { .. })
    ));
}

#[test]
fn managed_repository_renders_canonical_url() {
    let repository = ManagedRepository {
        authority: "crab.build".to_owned(),
        organization: "acme".to_owned(),
        repository: "models".to_owned(),
    };

    assert_eq!(repository.canonical_url(), "crab://crab.build/acme/models");
}

#[test]
fn repository_locator_renders_canonical_managed_and_direct_urls() {
    let cases = [
        (
            RepositoryLocator::Managed(
                ManagedRepository::new("crab.build", "acme", "models").unwrap(),
            ),
            "crab://crab.build/acme/models",
        ),
        (
            RepositoryLocator::Direct(DirectRepository {
                bucket: "team-bucket".to_owned(),
                repo_prefix: "ml/models".to_owned(),
            }),
            "crab://team-bucket/ml/models",
        ),
    ];

    for (locator, expected) in cases {
        assert_eq!(locator.canonical_url(), expected);
    }
}

#[test]
fn managed_repository_cannot_be_required_as_direct() {
    let error = RepositoryLocator::parse("crab://crab.build/acme/models", |_| false)
        .unwrap()
        .require_direct()
        .unwrap_err();

    assert_eq!(
        error,
        UrlError::ManagedServiceNotEnabled {
            authority: "crab.build".to_owned(),
            organization: "acme".to_owned(),
            repository: "models".to_owned(),
        }
    );
}

#[test]
fn object_url_never_reinterprets_hosted_managed_url_as_s3() {
    assert!(matches!(
        ObjectUrl::parse("crab://crab.build/acme/models"),
        Err(UrlError::ManagedServiceNotEnabled { .. })
    ));
}

#[test]
fn repository_url_accepts_supported_repo_schemes() {
    for (input, bucket) in [
        ("crab://bucket/org/repo", "bucket"),
        ("s3://bucket/org/repo", "bucket"),
        ("gs://bucket/org/repo", "bucket"),
        ("gcs://bucket/org/repo", "bucket"),
        ("az://container/org/repo", "container"),
        ("azure://container/org/repo", "container"),
    ] {
        let url = RepositoryUrl::parse(input).unwrap();
        assert_eq!(url.bucket, bucket);
        assert_eq!(url.repo_prefix, "org/repo");
    }
}

#[test]
fn repository_url_rejects_non_repo_schemes() {
    let err = RepositoryUrl::parse("file:///tmp/repo").unwrap_err();
    assert!(matches!(err, UrlError::UnsupportedRepositoryScheme { .. }));
}

#[test]
fn repository_url_rejects_unsafe_bucket_and_prefix_shapes() {
    for input in [
        "bucket/org/repo",
        "https://bucket/org/repo",
        "crab://bucket",
        "crab://bucket/org/*",
        "crab://bucket/org/../repo",
        "crab://bucket/org//repo",
        "crab://./org/repo",
    ] {
        assert!(
            RepositoryUrl::parse(input).is_err(),
            "expected {input} to be rejected"
        );
    }
}

#[test]
fn repository_prefix_normalizes_scope_values() {
    assert_eq!(
        normalize_repository_prefix(" /org/repo/ ").unwrap(),
        "org/repo"
    );
    assert!(normalize_repository_prefix("org/../repo").is_err());
    assert!(normalize_repository_prefix("org//repo").is_err());
}

// --- ObjectUrl ---

#[test]
fn object_url_parses_s3_nested_prefix() {
    let url = ObjectUrl::parse("s3://my-bucket/a/b/c").unwrap();
    assert_eq!(url.form, UrlForm::Raw);
    assert_eq!(url.cloud, Cloud::S3);
    assert_eq!(url.bucket, "my-bucket");
    assert_eq!(url.prefix, "a/b/c");
}

#[test]
fn object_url_parses_gs() {
    let url = ObjectUrl::parse("gs://data/raw").unwrap();
    assert_eq!(url.cloud, Cloud::Gcs);
    assert_eq!(url.bucket, "data");
    assert_eq!(url.prefix, "raw");
}

#[test]
fn object_url_parses_az_and_azure_alias() {
    let az = ObjectUrl::parse("az://container/path").unwrap();
    let azure = ObjectUrl::parse("azure://container/path").unwrap();
    assert_eq!(az.cloud, Cloud::Azure);
    assert_eq!(azure.cloud, Cloud::Azure);
    // Both normalize to the same ObjectUrl (scheme is not part of
    // the struct; the cloud is).
    assert_eq!(az, azure);
}

#[test]
fn azure_storage_target_extracts_account_container_and_prefix() {
    let target = ObjectUrl::parse("az://Account/Container/org/repo")
        .unwrap()
        .azure_storage_target()
        .unwrap();

    assert_eq!(
        target,
        AzureStorageTarget {
            account: "account".to_owned(),
            container: "container".to_owned(),
            object_prefix: "org/repo".to_owned(),
        }
    );
}

#[test]
fn azure_storage_target_allows_container_root() {
    let target = ObjectUrl::parse("az://account/container")
        .unwrap()
        .azure_storage_target()
        .unwrap();

    assert_eq!(target.account, "account");
    assert_eq!(target.container, "container");
    assert_eq!(target.object_prefix, "");
}

#[test]
fn azure_storage_target_rejects_non_azure_or_missing_container() {
    let s3 = ObjectUrl::parse("s3://bucket/repo")
        .unwrap()
        .azure_storage_target()
        .unwrap_err();
    assert!(matches!(s3, UrlError::ExpectedAzureObjectUrl { .. }));

    let missing = ObjectUrl::parse("az://account")
        .unwrap()
        .azure_storage_target()
        .unwrap_err();
    assert!(matches!(missing, UrlError::MissingAzureContainer { .. }));
}

#[test]
fn effective_repo_prefix_uses_raw_or_crab_prefix() {
    for input in ["s3://bucket/org/repo", "crab://bucket/org/repo"] {
        let prefix = ObjectUrl::parse(input)
            .unwrap()
            .effective_repo_prefix("primary/repo")
            .unwrap();
        assert_eq!(prefix, "org/repo");
    }
}

#[test]
fn effective_repo_prefix_uses_default_for_bucket_root() {
    let prefix = ObjectUrl::parse("s3://bucket")
        .unwrap()
        .effective_repo_prefix("primary/repo")
        .unwrap();

    assert_eq!(prefix, "primary/repo");
}

#[test]
fn effective_repo_prefix_strips_azure_container() {
    let nested = ObjectUrl::parse("az://account/container/org/repo")
        .unwrap()
        .effective_repo_prefix("primary/repo")
        .unwrap();
    let root = ObjectUrl::parse("az://account/container")
        .unwrap()
        .effective_repo_prefix("primary/repo")
        .unwrap();

    assert_eq!(nested, "org/repo");
    assert_eq!(root, "primary/repo");
}

#[test]
fn effective_repo_prefix_rejects_azure_without_container() {
    let err = ObjectUrl::parse("az://account")
        .unwrap()
        .effective_repo_prefix("primary/repo")
        .unwrap_err();

    assert!(matches!(err, UrlError::MissingAzureContainer { .. }));
}

#[test]
fn object_url_parses_file_absolute_path() {
    let url = ObjectUrl::parse("file:///tmp/path").unwrap();
    assert_eq!(url.cloud, Cloud::Local);
    assert_eq!(url.bucket, "");
    assert_eq!(url.prefix, "/tmp/path");
}

#[test]
fn object_url_file_paths_preserve_host_and_escape_policy() {
    for input in ["file:///tmp/a%20b/", "file://host/tmp/a%20b/"] {
        assert_eq!(ObjectUrl::parse(input).unwrap().prefix, "/tmp/a%20b");
    }
    for input in ["file:///", "file://host/"] {
        assert!(matches!(
            ObjectUrl::parse(input),
            Err(UrlError::FileMissingAbsolutePath { .. })
        ));
    }
}

#[cfg(windows)]
#[test]
fn object_url_file_drive_paths_are_native_absolute_paths() {
    for input in ["file:///C:/data/repository/", "file://C:/data/repository/"] {
        let parsed = ObjectUrl::parse(input).unwrap();
        assert_eq!(parsed.prefix, "C:/data/repository");
        assert!(std::path::Path::new(&parsed.prefix).is_absolute());
    }
    assert!(matches!(
        ObjectUrl::parse("file:///C:/"),
        Err(UrlError::FileMissingAbsolutePath { .. })
    ));
}

#[test]
fn object_url_parses_crab_url() {
    let url = ObjectUrl::parse("crab://my-bucket/repos/v2").unwrap();
    assert_eq!(url.form, UrlForm::Crab);
    // V1 default: crab:// resolves to S3 until the config-driven
    // provider resolver lands.
    assert_eq!(url.cloud, Cloud::S3);
    assert_eq!(url.bucket, "my-bucket");
    assert_eq!(url.prefix, "repos/v2");
}

#[test]
fn object_url_bucket_root_has_empty_prefix() {
    // `s3://b/` and `s3://b` should both produce an empty prefix
    // and an equal ObjectUrl value.
    let with_slash = ObjectUrl::parse("s3://b/").unwrap();
    let no_slash = ObjectUrl::parse("s3://b").unwrap();
    assert_eq!(with_slash.bucket, "b");
    assert_eq!(with_slash.prefix, "");
    assert_eq!(with_slash, no_slash);
}

#[test]
fn object_url_trailing_slash_normalized() {
    // Trailing slash on a nested prefix must not produce a
    // different ObjectUrl than the un-slashed form.
    let a = ObjectUrl::parse("s3://b/x/").unwrap();
    let b = ObjectUrl::parse("s3://b/x").unwrap();
    assert_eq!(a, b);
    assert_eq!(a.prefix, "x");
}

#[test]
fn object_url_bucket_and_container_lowercased() {
    // S3/GCS/Azure bucket names are case-insensitive in practice;
    // normalization keeps same-bucket detection honest across
    // inputs that differ only in case.
    let a = ObjectUrl::parse("s3://My-Bucket/PATH").unwrap();
    let b = ObjectUrl::parse("s3://my-bucket/PATH").unwrap();
    assert_eq!(a.bucket, b.bucket);
    // Prefix case is preserved — object keys are case-sensitive.
    assert_eq!(a.prefix, "PATH");
}

#[test]
fn object_url_file_identity_uses_path() {
    // Two `file://` URLs at the same path share an identity; two
    // at different paths do not.
    let a = ObjectUrl::parse("file:///tmp/a").unwrap();
    let b = ObjectUrl::parse("file:///tmp/a/").unwrap();
    let c = ObjectUrl::parse("file:///tmp/b").unwrap();
    assert_eq!(a.bucket_identity(), b.bucket_identity());
    assert_ne!(a.bucket_identity(), c.bucket_identity());
}

#[test]
fn object_url_same_bucket_across_schemes() {
    // The whole point of BucketIdentity: s3:// and crab://
    // pointing at the same underlying bucket compare equal (when
    // crab:// resolves to S3 via the V1 default).
    let raw = ObjectUrl::parse("s3://shared-bucket/data").unwrap();
    let crab = ObjectUrl::parse("crab://shared-bucket/repos/v2").unwrap();
    assert_eq!(raw.bucket_identity(), crab.bucket_identity());
}

#[test]
fn object_url_rejects_https() {
    let err = ObjectUrl::parse("https://foo/bar").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("unsupported URL scheme"), "got: {msg}");
}

#[test]
fn object_url_rejects_bare_scheme_separator() {
    // `://` alone has no scheme to classify.
    let err = ObjectUrl::parse("://bucket/path").unwrap_err();
    let msg = err.to_string();
    // Empty scheme string routes through the unknown-scheme arm.
    assert!(
        msg.contains("unsupported URL scheme") || msg.contains("missing scheme"),
        "got: {msg}"
    );
}

#[test]
fn object_url_rejects_missing_separator() {
    let err = ObjectUrl::parse("s3:bucket").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("missing scheme separator"), "got: {msg}");
}

#[test]
fn object_url_rejects_missing_bucket() {
    let err = ObjectUrl::parse("s3:///path").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("missing bucket"), "got: {msg}");
}

#[test]
fn object_url_rejects_file_without_path() {
    // `file://` with no path, or `file://host` with nothing after
    // the host, both fail — we need an absolute path.
    let err = ObjectUrl::parse("file://").unwrap_err();
    assert!(err.to_string().contains("missing absolute path"));

    let err = ObjectUrl::parse("file://host").unwrap_err();
    assert!(err.to_string().contains("missing absolute path"));
}

#[test]
fn require_raw_rejects_crab_form() {
    let url = ObjectUrl::parse("crab://my-bucket/repo").unwrap();
    let err = url.require_raw().unwrap_err();
    assert!(
        matches!(err, UrlError::ImportSourceMustBeRaw { .. }),
        "expected ImportSourceMustBeRaw, got {err:?}"
    );
}

#[test]
fn require_raw_accepts_raw_form() {
    for raw in [
        "s3://bucket/path",
        "gs://bucket/path",
        "az://container/path",
        "azure://container/path",
        "file:///tmp/path",
    ] {
        let url = ObjectUrl::parse(raw).unwrap();
        url.require_raw()
            .unwrap_or_else(|e| panic!("require_raw rejected {raw:?}: {e}"));
    }
}
