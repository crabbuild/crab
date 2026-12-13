use super::*;

#[test]
fn cloudflare_qualification_is_bounded_and_independent_of_cloudfront() {
    let policy = CdnPolicy {
        edge: CdnEdge::Cloudflare,
        visibility: CdnVisibility::Private,
        consumer: CdnConsumer::Cli,
        profile: CdnProfile::Direct,
    };
    let cloudfront = "cloudfront/private/cli/git/direct 8 64 8 100";
    assert!(policy.select_limits(cloudfront, false).is_empty());
    let limits = policy.select_limits(cloudfront, true);
    assert_eq!(limits.len(), CdnReadFamily::ALL.len());
    for (family, limit) in limits {
        assert!(limit.admits(16 * 1024 * 1024, Some(8 * 1024 * 1024)));
        assert!(!limit.admits(16 * 1024 * 1024, None));
        let expected_seconds = match family {
            CdnReadFamily::Git
            | CdnReadFamily::Capsule
            | CdnReadFamily::Lfs
            | CdnReadFamily::Xorb => 30,
            CdnReadFamily::ChunkPage | CdnReadFamily::Shard => 5,
        };
        assert_eq!(
            limit.timeout,
            Duration::from_secs(expected_seconds),
            "{family:?}"
        );
    }
    assert!(
        CdnPolicy {
            visibility: CdnVisibility::Public,
            ..policy
        }
        .select_limits("", true)
        .is_empty()
    );
}

#[test]
fn release_row_is_exact_in_every_dimension() {
    let approved = CdnPolicy {
        edge: StorageProviderKind::S3.into(),
        visibility: CdnVisibility::Private,
        consumer: CdnConsumer::Cli,
        profile: CdnProfile::Direct,
    };
    let scopes = "cloudfront/private/cli/git/direct 10 64 8 100\ncloudfront/private/cli/xorb/direct/extra 10 64 8 100";
    let limits = approved.select_limits(scopes, false);
    let [(CdnReadFamily::Git, limits)] = limits.as_slice() else {
        panic!("expected one exact release row")
    };
    assert!(limits.admits(10, None));
    assert!(!limits.admits(11, None));
    assert!(limits.admits(64, Some(8)));
    assert!(!limits.admits(65, Some(8)));
    assert!(!limits.admits(64, Some(9)));
    assert_eq!(limits.timeout, Duration::from_millis(100));
    for unrelated in [
        CdnPolicy {
            edge: StorageProviderKind::Gcs.into(),
            ..approved
        },
        CdnPolicy {
            visibility: CdnVisibility::Public,
            ..approved
        },
        CdnPolicy {
            consumer: CdnConsumer::Mount,
            ..approved
        },
        CdnPolicy {
            profile: CdnProfile::Managed,
            ..approved
        },
    ] {
        assert!(unrelated.select_limits(scopes, false).is_empty());
    }
}

#[test]
fn fixture_build_preserves_public_scope_limits() {
    let public = CdnPolicy {
        edge: StorageProviderKind::Azure.into(),
        visibility: CdnVisibility::Public,
        consumer: CdnConsumer::Desktop,
        profile: CdnProfile::Direct,
    };
    assert_eq!(
        public.select_limits("", true),
        [
            (CdnReadFamily::Git, ReadLimits::FIXTURE),
            (CdnReadFamily::Capsule, ReadLimits::FIXTURE),
            (CdnReadFamily::Lfs, ReadLimits::FIXTURE),
        ]
    );
    assert!(
        CdnPolicy {
            profile: CdnProfile::Managed,
            ..public
        }
        .select_limits("", true)
        .is_empty()
    );
}

#[test]
fn malformed_or_duplicate_release_rows_are_disabled() {
    let policy = CdnPolicy {
        edge: StorageProviderKind::S3.into(),
        visibility: CdnVisibility::Private,
        consumer: CdnConsumer::Cli,
        profile: CdnProfile::Direct,
    };
    let scope = "cloudfront/private/cli/git/direct";
    for limits in [
        "",
        "0 0 0 100",
        "0 64 0 100",
        "0 8 64 100",
        "6 0 0 0",
        "06 0 0 100",
        "6 0 0 4294967296",
        "6 0 0 +100",
        "6 0 0 100 extra",
    ] {
        assert!(
            policy
                .select_limits(&format!("{scope} {limits}"), false)
                .is_empty(),
            "{limits}"
        );
    }
    let duplicate = format!("{scope} 6 0 0 100\n{scope}");
    assert!(policy.select_limits(&duplicate, false).is_empty());
}
