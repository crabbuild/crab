use super::*;
use std::error::Error;

#[test]
fn destination_io_classification_excludes_read_failures() {
    let direct = ReadError::Io(std::io::Error::other("create failed"));
    let reconstruction = ReadError::Reconstruction {
        file_hash: "hash".to_owned(),
        source: ReconstructionError::from(FileReconstructionError::from(std::io::Error::other(
            "write failed",
        ))),
    };
    let read = ReadError::NotFound {
        path: "xorb".to_owned(),
    };

    assert!(direct.is_destination_io());
    assert!(reconstruction.is_destination_io());
    assert!(!read.is_destination_io());
}

#[test]
fn observed_read_retains_typed_cause_when_xet_reports_a_secondary_failure() {
    let failures = OperationFailures::default();
    let handed_to_xet = failures.read_error(ClientError::internal(ReadError::availability(
        StorageError::AuthExpired {
            path: "object".into(),
        },
    )));
    let returned = failures.finish(FileReconstructionError::InternalWriterError(
        "channel closed".into(),
    ));
    assert!(
        std::iter::successors(returned.source(), |error| (*error).source()).any(|error| matches!(
            error.downcast_ref::<StorageError>(),
            Some(StorageError::AuthExpired { .. })
        ))
    );
    assert!(matches!(
        returned.upstream,
        FileReconstructionError::InternalWriterError(_)
    ));
    assert!(matches!(handed_to_xet, ClientError::InternalError(_)));
}

#[test]
fn writer_failure_precedes_read_cancellation_in_either_observation_order() {
    for writer_first in [false, true] {
        let failures = OperationFailures::default();
        let record_writer = || {
            let _ =
                failures.writer_error(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        };
        if writer_first {
            record_writer();
        }
        let _ = failures.read_error(ClientError::internal(ReadError::Cancelled));
        if !writer_first {
            record_writer();
        }
        let returned = failures.finish(FileReconstructionError::InternalWriterError(
            "channel closed".into(),
        ));
        assert_eq!(
            returned
                .source()
                .unwrap()
                .downcast_ref::<std::io::Error>()
                .unwrap()
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert!(!returned.is_cancelled());
        assert!(returned.read.is_some());
    }
}

#[test]
fn interrupted_write_is_not_a_terminal_failure() {
    let failures = OperationFailures::default();
    let _ = failures.writer_error(std::io::Error::from(std::io::ErrorKind::Interrupted));
    let _ = failures.read_error(ClientError::internal(ReadError::Cancelled));
    let returned = failures.finish(FileReconstructionError::InternalWriterError(
        "channel closed".into(),
    ));
    assert!(returned.is_cancelled());
    assert!(!returned.has_writer_error());
}

#[test]
fn failure_snapshots_do_not_change_after_late_callbacks() {
    let failures = OperationFailures::default();
    let returned = failures.finish(FileReconstructionError::ConfigurationError(
        "invalid configuration".into(),
    ));
    let _ = failures.read_error(ClientError::internal(ReadError::Cancelled));
    assert!(!returned.is_cancelled());
    assert!(returned.read.is_none());
}

#[test]
fn reconstruction_recognizes_source_free_storage_cancellation() {
    use std::error::Error;

    let storage = crab_cache_store::CacheStoreError::from(StorageError::Cancelled);
    let client = xet_client::ClientError::internal(ReadError::from(storage));
    let reconstruction = ReconstructionError::from(FileReconstructionError::from(client));

    assert!(reconstruction.is_cancelled());
    assert!(
        std::iter::successors(reconstruction.source(), |source| (*source).source()).any(
            |source| matches!(
                source.downcast_ref::<StorageError>(),
                Some(StorageError::Cancelled)
            )
        )
    );
}

#[test]
fn remote_git_error_retains_its_safe_diagnostic() {
    let error = ReadError::from(crab_remote_git::Error::LimitExceeded {
        limit: "decoded object bytes",
        actual: 65,
        maximum: 64,
    });

    assert_eq!(
        error.to_string(),
        "remote Git error: remote Git read exceeded decoded object bytes: requested 65, maximum 64"
    );
}
