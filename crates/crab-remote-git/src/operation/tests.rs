use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use crab_metadata::git_object_locator::GitObjectCatalogIdentity;
use crab_storage::{Store, StoreLayout};
use crab_xet::hash::MerkleHash;
use object_store::memory::InMemory;
use tracing::Subscriber;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing_subscriber::Layer;
use tracing_subscriber::prelude::*;

use super::*;

#[tokio::test]
async fn finish_normalizes_admission_cancellation_after_read_returns() {
    let store = Store::new(Arc::new(InMemory::new()));
    let runtime = Arc::new(crate::RemoteGitRuntime::default());
    let state = Arc::new(crate::state::RepositoryState {
        pointer_catalog: None,
        pointer_intent_unavailable: false,
        store: store.clone(),
        layout: StoreLayout::new(store, "cancel-finish".to_owned()),
        runtime: runtime.clone(),
        pack_space: None,
        identity: crate::RepositoryIdentity::new("memory", "cancel-finish", 1).unwrap(),
        options: crate::RepositoryOptions::default(),
        generation: 1,
        manifest: Default::default(),
        manifest_etag: "etag".to_owned(),
        catalog_identity: None,
        lookup_catalog_identity: None,
        inventory: Arc::default(),
        refs: crate::RepositoryRefs::default(),
        reader: None,
        commit_graph: None,
        path_state_hash: None,
        path_state: tokio::sync::OnceCell::new(),
        shallow_closure: None,
    });
    let cancel = CancellationToken::new();
    let operation =
        OperationContext::open_pack_transfer(state, &cancel, crate::OperationLimits::default())
            .await
            .unwrap();
    let returned: Result<()> = Err(Error::Metadata(
        crab_metadata::error::MetadataError::Storage {
            source: crab_storage::StorageError::ReadRejected {
                source: Box::new(Error::Cancelled),
            },
        },
    ));
    cancel.cancel();
    assert!(matches!(
        operation.finish(returned).await,
        Err(Error::Cancelled)
    ));
    runtime.shutdown().await;
}

#[tokio::test]
async fn pack_transfer_operation_does_not_open_the_catalog() {
    let object_store: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(object_store);
    let state = Arc::new(crate::state::RepositoryState {
        pointer_catalog: None,
        pointer_intent_unavailable: false,
        store: store.clone(),
        layout: StoreLayout::new(store, "org/repo".to_owned()),
        runtime: Arc::new(crate::RemoteGitRuntime::default()),
        pack_space: None,
        identity: crate::RepositoryIdentity::new("memory", "org/repo", 1)
            .expect("repository identity"),
        options: crate::RepositoryOptions::default(),
        generation: 1,
        manifest: Default::default(),
        manifest_etag: "etag".to_owned(),
        catalog_identity: Some(GitObjectCatalogIdentity {
            generation: 1,
            pack_index_hash: MerkleHash::from([1; 32]),
            object_count: 1,
            catalog_digest: MerkleHash::from([2; 32]),
        }),
        lookup_catalog_identity: Some(GitObjectCatalogIdentity {
            generation: 1,
            pack_index_hash: MerkleHash::from([1; 32]),
            object_count: 1,
            catalog_digest: MerkleHash::from([2; 32]),
        }),
        inventory: Arc::default(),
        refs: crate::RepositoryRefs::default(),
        reader: None,
        commit_graph: None,
        path_state_hash: None,
        path_state: tokio::sync::OnceCell::new(),
        shallow_closure: None,
    });
    let cancellation = CancellationToken::new();

    let regular = OperationContext::open(
        Arc::clone(&state),
        OperationKind::UploadPack,
        &cancellation,
        crate::OperationLimits::default(),
    )
    .await;
    assert!(regular.is_err());

    let mut raw = (*state).clone();
    raw.pointer_intent_unavailable = true;
    let raw = OperationContext::open_pack_transfer(
        Arc::new(raw),
        &cancellation,
        crate::OperationLimits::default(),
    )
    .await
    .unwrap();
    let pointer = format!(
        "version https://crab.build/spec/v1\nfile-hash {}\nsize 100\n",
        "07".repeat(32)
    )
    .into_bytes();
    let oid = crab_git::pointer_intent::blob_id(&pointer).unwrap();
    let native = raw
        .parse_blob(
            GitObject {
                oid,
                kind: gix_object::Kind::Blob,
                data: pointer.into(),
                chain: None,
            },
            crate::EntryMode::Regular,
        )
        .await;
    assert!(matches!(
        native,
        Err(Error::RepositoryState {
            reason: crate::RepositoryStateError::IncompletePointerCatalog
        })
    ));
    let bytes = b"ordinary Git bytes";
    let oid = crab_git::pointer_intent::blob_id(bytes).unwrap();
    let ordinary = raw
        .parse_blob(
            GitObject {
                oid,
                kind: gix_object::Kind::Blob,
                data: bytes::Bytes::from_static(bytes),
                chain: None,
            },
            crate::EntryMode::Regular,
        )
        .await
        .unwrap();
    assert_eq!(
        ordinary.metadata.classification,
        crate::ContentClassification::OrdinaryGit
    );
    raw.finish(Ok(())).await.unwrap();
    let concurrent_cancellation = cancellation.child_token();
    let transfer = OperationContext::open_pack_transfer(
        state,
        &concurrent_cancellation,
        crate::OperationLimits::default(),
    )
    .await
    .expect("pack transfer operation");
    concurrent_cancellation.cancel();
    assert!(transfer.cancellation().is_cancelled());
    assert!(matches!(
        transfer.finish::<()>(Err(Error::Cancelled)).await,
        Err(Error::Cancelled)
    ));
}

#[tokio::test]
async fn snapshot_accelerator_falls_back_when_its_catalog_cannot_open() {
    let object_store: Arc<dyn object_store::ObjectStore> = Arc::new(InMemory::new());
    let store = Store::new(object_store);
    let runtime = Arc::new(crate::RemoteGitRuntime::default());
    let state = Arc::new(crate::state::RepositoryState {
        pointer_catalog: None,
        pointer_intent_unavailable: false,
        store: store.clone(),
        layout: StoreLayout::new(store, "org/repo".to_owned()),
        runtime: Arc::clone(&runtime),
        pack_space: None,
        identity: crate::RepositoryIdentity::new("memory", "org/repo", 1)
            .expect("repository identity"),
        options: crate::RepositoryOptions::default(),
        generation: 1,
        manifest: Default::default(),
        manifest_etag: "etag".to_owned(),
        catalog_identity: None,
        lookup_catalog_identity: Some(GitObjectCatalogIdentity {
            generation: 1,
            pack_index_hash: MerkleHash::from([1; 32]),
            object_count: 1,
            catalog_digest: MerkleHash::from([2; 32]),
        }),
        inventory: Arc::default(),
        refs: crate::RepositoryRefs::default(),
        reader: None,
        commit_graph: None,
        path_state_hash: None,
        path_state: tokio::sync::OnceCell::new(),
        shallow_closure: None,
    });

    let cancellation = CancellationToken::new();
    let operation = OperationContext::open(
        state,
        OperationKind::Snapshot,
        &cancellation,
        crate::OperationLimits::default(),
    )
    .await
    .expect("canonical pack-index fallback");

    operation.finish(Ok(())).await.expect("close operation");
    runtime.shutdown().await;
}

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<String>>);

impl Capture {
    fn output(&self) -> String {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl<S> Layer<S> for Capture
where
    S: Subscriber,
{
    fn on_new_span(
        &self,
        attributes: &Attributes<'_>,
        _id: &Id,
        _context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        attributes.record(&mut CaptureVisitor(&self.0));
    }

    fn on_record(
        &self,
        _id: &Id,
        values: &Record<'_>,
        _context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        values.record(&mut CaptureVisitor(&self.0));
    }

    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        event.record(&mut CaptureVisitor(&self.0));
    }
}

struct CaptureVisitor<'a>(&'a Arc<Mutex<String>>);

impl Visit for CaptureVisitor<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let mut output = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = writeln!(output, "{}={value:?}", field.name());
    }
}

#[test]
fn operation_traces_emit_only_bounded_fields_and_redacted_failures() {
    const OID: &str = "1111111111111111111111111111111111111111";
    const PATH: &str = "private/source.rs";
    const CONTENT: &str = "CRAB_PRIVATE_OBJECT_CONTENT_CANARY";
    const PREFIX: &str = "tenant/acme/repositories/private";
    const ENDPOINT: &str = "https://storage.internal.example.invalid";
    const CREDENTIAL: &str = "AKIAIOSFODNN7EXAMPLE";

    let source = format!("{OID} {PATH} {CONTENT} {PREFIX} {ENDPOINT} {CREDENTIAL}");
    let error = Error::Storage(crab_storage::StorageError::Internal(source));
    let capture = Capture::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    tracing::subscriber::with_default(subscriber, || {
        let span = operation_span(73, OperationKind::Content);
        record_completion(&span, 73, MetricOutcome::Error, Some(&error));
    });
    let output = capture.output();

    assert!(output.contains("correlation_id=73"));
    assert!(output.contains("operation=\"content\""));
    assert!(output.contains("outcome=\"error\""));
    assert!(output.contains("error_category=\"storage\""));
    for forbidden in [OID, PATH, CONTENT, PREFIX, ENDPOINT, CREDENTIAL] {
        assert!(!output.contains(forbidden));
    }
    for forbidden_field in [
        "oid=",
        "path=",
        "content=",
        "prefix=",
        "endpoint=",
        "credential=",
    ] {
        assert!(!output.contains(forbidden_field));
    }
}

#[test]
fn integrity_trace_uses_safe_category_and_correlation_id() {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    tracing::subscriber::with_default(subscriber, || {
        let span = operation_span(91, OperationKind::Tree);
        let error = Error::Corrupt {
            stage: crate::CorruptionStage::Tree,
        };
        record_completion(&span, 91, MetricOutcome::Error, Some(&error));
    });
    let output = capture.output();

    assert!(output.contains("correlation_id=91"));
    assert!(output.contains("operation=\"tree\""));
    assert!(output.contains("error_category=\"integrity\""));
}

#[test]
fn batch_concurrency_is_derived_from_aggregate_byte_and_object_limits() {
    let runtime = crate::RuntimeOptions {
        max_origin_concurrency: 64,
        max_decode_concurrency: 16,
        max_object_flights: 256,
        ..crate::RuntimeOptions::default()
    };
    let object = crate::ObjectLimits::default();
    let operation = crate::OperationLimits {
        max_logical_objects: 100,
        max_storage_requests: 100,
        max_fetched_bytes: object.max_packed_entry_bytes * 2,
        max_inflated_bytes: object.max_inflated_entry_bytes * 4,
        ..crate::OperationLimits::default()
    };

    assert_eq!(batch_concurrency(runtime, object, operation), 2);
}

#[test]
fn a_batch_reads_several_ranges_at_once_on_a_host_with_one_processor() {
    let runtime = crate::RuntimeOptions {
        max_decode_concurrency: 1,
        ..crate::RuntimeOptions::default()
    };
    let lanes = batch_concurrency(
        runtime,
        crate::ObjectLimits::default(),
        crate::OperationLimits::default(),
    );
    assert!(lanes > 1, "{lanes} lanes");
}

#[test]
fn batch_concurrency_keeps_one_lane_for_a_smaller_aggregate_limit() {
    let object = crate::ObjectLimits::default();
    let operation = crate::OperationLimits {
        max_fetched_bytes: 1,
        max_inflated_bytes: 1,
        ..crate::OperationLimits::default()
    };

    assert_eq!(
        batch_concurrency(crate::RuntimeOptions::default(), object, operation),
        1
    );
}
