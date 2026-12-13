use std::error::Error as _;

use super::*;

#[test]
fn interrupted_wrapped_cancellation_reports_the_scope_reason() {
    for timed_out in [false, true] {
        for error in [
            Error::Cancelled,
            Error::Storage(crab_storage::StorageError::Cancelled),
            Error::Metadata(crab_metadata::error::MetadataError::Storage {
                source: crab_storage::StorageError::Cancelled,
            }),
            Error::Metadata(crab_metadata::error::MetadataError::Storage {
                source: crab_storage::StorageError::ReadRejected {
                    source: Box::new(Error::Cancelled),
                },
            }),
            Error::Metadata(crab_metadata::error::MetadataError::Io {
                source: std::io::Error::other(crab_storage::StorageError::Cancelled),
            }),
        ] {
            let error = error.after_interruption(timed_out);
            assert!(matches!(
                (timed_out, error),
                (true, Error::Timeout { .. }) | (false, Error::Cancelled)
            ));
        }
    }
}

#[test]
fn deadline_normalization_retains_close_and_non_cancellation_failures() {
    let error = Error::CloseAfterFailure {
        operation: Box::new(Error::Cancelled),
        close: crab_metadata::error::MetadataError::Io {
            source: std::io::Error::other("close failed"),
        },
    }
    .after_interruption(true);
    let Error::CloseAfterFailure { operation, close } = error else {
        panic!("close error lost")
    };
    assert!(matches!(*operation, Error::Timeout { .. }));
    assert_eq!(close.source().unwrap().to_string(), "close failed");
    let error = Error::LimitExceeded {
        limit: "bytes",
        actual: 2,
        maximum: 1,
    }
    .after_interruption(true);
    assert!(matches!(error, Error::LimitExceeded { .. }));
}

fn oid() -> gix_hash::ObjectId {
    gix_hash::ObjectId::from_hex(b"1111111111111111111111111111111111111111")
        .expect("valid test OID")
}

#[test]
fn gix_parse_source_survives_public_error_mapping() {
    let source = gix_object::CommitRef::from_bytes(b"invalid", gix_hash::Kind::Sha1)
        .expect_err("invalid commit");
    let error = Error::CommitParse { oid: oid(), source };
    assert!(error.source().is_some());
}

#[test]
fn storage_source_chain_survives_public_error_mapping() {
    let source = std::io::Error::other("test transport failure");
    let error = Error::Storage(crab_storage::StorageError::Io { source });
    let source = error.source().expect("storage source");
    assert_eq!(source.to_string(), "test transport failure");
}

#[test]
fn metadata_source_chain_survives_public_error_mapping() {
    let source = std::io::Error::other("test metadata failure");
    let error = Error::Metadata(crab_metadata::error::MetadataError::Io { source });
    let source = error.source().expect("metadata source");
    assert_eq!(source.to_string(), "test metadata failure");
}

#[tokio::test]
async fn decode_task_source_survives_public_error_mapping() {
    let source = tokio::spawn(async { panic!("test decode task failure") })
        .await
        .expect_err("task must fail");
    let error = Error::DecodeTask { source };
    assert!(
        matches!(error.source(), Some(source) if source.to_string().contains("test decode task failure"))
    );
}

#[test]
fn operation_source_and_typed_close_error_are_both_retained() {
    let operation = Error::Cancelled;
    let close = crab_metadata::error::MetadataError::Io {
        source: std::io::Error::other("test close failure"),
    };
    let error = Error::CloseAfterFailure {
        operation: Box::new(operation),
        close,
    };
    assert!(matches!(error.source(), Some(source) if source.to_string().contains("cancelled")));
    let Error::CloseAfterFailure { close, .. } = error else {
        panic!("wrong error variant");
    };
    assert!(matches!(
        close,
        crab_metadata::error::MetadataError::Io { ref source }
            if source.to_string() == "test close failure"
    ));
}
