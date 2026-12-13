use super::*;

fn boxed(msg: &'static str) -> Box<dyn std::error::Error + Send + Sync + 'static> {
    Box::<dyn std::error::Error + Send + Sync>::from(msg)
}

#[test]
fn throttling_retains_the_provider_cause() {
    use std::error::Error;

    let error = map_object_store_error(
        object_store::Error::Generic {
            store: "test provider",
            source: Box::new(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "service unavailable",
            )),
        },
        "repo/object",
    );
    assert!(matches!(error, StorageError::Throttled { .. }));
    let provider = error.source().expect("provider source");
    let cause = provider
        .source()
        .and_then(|source| source.downcast_ref::<std::io::Error>())
        .expect("typed transport cause");
    assert_eq!(cause.kind(), std::io::ErrorKind::WouldBlock);
}

#[test]
fn precondition_maps_to_state_conflict() {
    let err = object_store::Error::Precondition {
        path: "repo/refs/heads/main".into(),
        source: boxed("etag mismatch"),
    };
    match map_object_store_error(err, "ignored") {
        StorageError::StateConflict { path } => {
            assert_eq!(path, "repo/refs/heads/main");
        }
        other => panic!("expected StateConflict, got {other:?}"),
    }
}

#[test]
fn already_exists_maps_to_state_conflict() {
    let err = object_store::Error::AlreadyExists {
        path: "repo/objects/abc".into(),
        source: boxed("exists"),
    };
    assert!(matches!(
        map_object_store_error(err, "ignored"),
        StorageError::StateConflict { .. }
    ));
}

#[test]
fn not_found_maps_to_not_found() {
    let err = object_store::Error::NotFound {
        path: "repo/objects/missing".into(),
        source: boxed("404"),
    };
    match map_object_store_error(err, "ignored") {
        StorageError::NotFound { path } => assert_eq!(path, "repo/objects/missing"),
        other => panic!("expected NotFound, got {other:?}"),
    }
}

#[test]
fn permission_denied_maps_to_forbidden() {
    let err = object_store::Error::PermissionDenied {
        path: "repo/locks/main".into(),
        source: boxed("403"),
    };
    match map_object_store_error(err, "ignored") {
        StorageError::Forbidden { path } => assert_eq!(path, "repo/locks/main"),
        other => panic!("expected Forbidden, got {other:?}"),
    }
}

#[test]
fn unauthenticated_maps_to_no_credentials() {
    let err = object_store::Error::Unauthenticated {
        path: "repo/refs/main".into(),
        source: boxed("401"),
    };
    assert!(matches!(
        map_object_store_error(err, "ignored"),
        StorageError::NoCredentials
    ));
}

#[test]
fn generic_maps_to_network_transient() {
    let err = object_store::Error::Generic {
        store: "S3",
        source: boxed("connection reset"),
    };
    assert!(matches!(
        map_object_store_error(err, "repo/objects/x"),
        StorageError::NetworkTransient { .. }
    ));
}

#[test]
fn s3_expired_token_response_is_classified_without_preserving_its_body() {
    let failure = map_object_store_error(
        object_store::Error::Generic {
            store: "S3",
            source: boxed(
                "<Error><Code>ExpiredToken</Code><Token-0>fixture-token</Token-0></Error>",
            ),
        },
        "repo/v2/root",
    );
    assert!(matches!(&failure, StorageError::AuthExpired { path } if path == "repo/v2/root"));
    assert!(!format!("{failure:?}").contains("fixture-token"));
}

#[test]
fn throttled_generic_maps_to_throttled() {
    let err = object_store::Error::Generic {
        store: "S3",
        source: boxed("service unavailable: slow down"),
    };
    assert!(matches!(
        map_object_store_error(err, "repo/objects/x"),
        StorageError::Throttled {
            retry_after: None,
            ..
        }
    ));
}

#[test]
fn not_supported_maps_to_not_supported() {
    let err = object_store::Error::NotSupported {
        source: boxed("conditional copy"),
    };
    assert!(matches!(
        map_object_store_error(err, "ignored"),
        StorageError::NotSupported { .. }
    ));
}

#[test]
fn not_implemented_falls_through_to_object_store() {
    let err = object_store::Error::NotImplemented {
        operation: "copy_opts".to_owned(),
        implementer: "FixtureStore".to_owned(),
    };
    assert!(matches!(
        map_object_store_error(err, "ignored"),
        StorageError::ObjectStore { .. }
    ));
}

#[test]
fn source_is_preserved_through_network_transient() {
    let err = object_store::Error::Generic {
        store: "S3",
        source: boxed("timeout"),
    };
    let mapped = map_object_store_error(err, "repo/x");
    let src = std::error::Error::source(&mapped).expect("NetworkTransient carries source");
    assert!(src.to_string().contains("S3") || src.to_string().contains("timeout"));
}

#[test]
fn classify_permission_denied_as_auth_failed() {
    let err = object_store::Error::PermissionDenied {
        path: "repo/packs/abc".into(),
        source: boxed("403"),
    };
    match classify_auth_error(&err) {
        Some(StorageError::AuthFailed { path }) => {
            assert_eq!(path, "repo/packs/abc");
        }
        other => panic!("expected AuthFailed, got {other:?}"),
    }
}

#[test]
fn classify_unauthenticated_as_no_credentials() {
    let err = object_store::Error::Unauthenticated {
        path: "repo/refs/main".into(),
        source: boxed("401"),
    };
    assert!(matches!(
        classify_auth_error(&err),
        Some(StorageError::NoCredentials)
    ));
}

#[test]
fn classify_expired_token_as_auth_expired() {
    let err = object_store::Error::Generic {
        store: "S3",
        source: boxed("The security token included in the request is expired"),
    };
    assert!(matches!(
        classify_auth_error(&err),
        Some(StorageError::AuthExpired { .. })
    ));
}

#[test]
fn classify_non_auth_generic_returns_none() {
    let err = object_store::Error::Generic {
        store: "S3",
        source: boxed("connection reset"),
    };
    assert!(classify_auth_error(&err).is_none());
}

#[test]
fn classify_not_found_returns_none() {
    let err = object_store::Error::NotFound {
        path: "repo/objects/missing".into(),
        source: boxed("404"),
    };
    assert!(classify_auth_error(&err).is_none());
}
