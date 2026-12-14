use std::{cell::Cell, sync::Arc};

use axum::{extract::Request, middleware::Next, response::Response};

use crab_storage::{StorageObservation, StorageObserver, StorageOperation, Store};
use metrics::{Counter, Recorder};

use super::{METADATA, describe_counter, key};

// The handler directly awaits index and LFS reads. Keep these counts local to
// its future so concurrent queries and detached preparation cannot mix totals.
tokio::task_local! {
    static QUERY: QueryReads;
}

#[derive(Default)]
struct QueryReads {
    calls: [Cell<u64>; StorageOperation::ALL.len()],
    bytes: Cell<u64>,
}

pub(crate) struct DatasetMetrics {
    pub(crate) index: Arc<Operations>,
    pub(crate) prepare: Arc<Operations>,
    pub(crate) page: Arc<Operations>,
    pub(crate) blocks: Counter,
    pub(crate) block_bytes: Counter,
}

impl DatasetMetrics {
    pub(crate) async fn measure_query(request: Request, next: Next) -> Response {
        QUERY
            .scope(QueryReads::default(), async {
                let mut response = next.run(request).await;
                if response.status() == axum::http::StatusCode::OK {
                    let reads = QUERY.with(|query| {
                        let calls = |op: StorageOperation| query.calls[op.index()].get();
                        format!(
                            "get={}, head={}, range={}, bytes={}",
                            calls(StorageOperation::Get),
                            calls(StorageOperation::Head),
                            calls(StorageOperation::Range),
                            query.bytes.get()
                        )
                    });
                    if let Ok(value) = reads.parse() {
                        response.headers_mut().insert("crab-dataset-storage", value);
                    }
                }
                response
            })
            .await
    }

    pub(super) fn new(recorder: &impl Recorder) -> Self {
        for (name, help) in [
            (
                "crab_dataset_storage_requests_total",
                "Backend calls for derived objects and sharded Git LFS sources, including retries.",
            ),
            (
                "crab_dataset_storage_bytes_total",
                "Bytes read or written for derived objects and sharded Git LFS sources.",
            ),
            (
                "crab_dataset_blocks_read_total",
                "Columnar blocks read by pages, including cache hits.",
            ),
            (
                "crab_dataset_block_bytes_total",
                "Compressed bytes read by columnar pages, including cache hits.",
            ),
        ] {
            describe_counter(recorder, name, help);
        }
        let operations = |stage| {
            Arc::new(Operations {
                requests: StorageOperation::ALL.map(|method| {
                    recorder.register_counter(
                        &key(
                            "crab_dataset_storage_requests_total",
                            &[("stage", stage), ("method", method.label())],
                        ),
                        &METADATA,
                    )
                }),
                bytes: ["read", "write"].map(|direction| {
                    recorder.register_counter(
                        &key(
                            "crab_dataset_storage_bytes_total",
                            &[("stage", stage), ("direction", direction)],
                        ),
                        &METADATA,
                    )
                }),
            })
        };
        Self {
            index: operations("index"),
            prepare: operations("prepare"),
            page: operations("page"),
            blocks: recorder
                .register_counter(&key("crab_dataset_blocks_read_total", &[]), &METADATA),
            block_bytes: recorder
                .register_counter(&key("crab_dataset_block_bytes_total", &[]), &METADATA),
        }
    }
}

pub(crate) struct Operations {
    requests: [Counter; StorageOperation::ALL.len()],
    bytes: [Counter; 2],
}

impl Operations {
    pub(crate) fn observe(self: &Arc<Self>, store: &Store) -> Store {
        store.clone().with_storage_observer(self.clone())
    }
}

impl StorageObserver for Operations {
    fn started(&self, operation: StorageOperation) {
        self.requests[operation.index()].increment(1);
        let _ = QUERY.try_with(|query| {
            let calls = &query.calls[operation.index()];
            calls.set(calls.get() + 1);
        });
    }

    fn finished(&self, event: StorageObservation) {
        let _ = QUERY.try_with(|query| {
            query
                .bytes
                .set(query.bytes.get().saturating_add(event.bytes_read));
        });
        self.bytes[0].increment(event.bytes_read);
        self.bytes[1].increment(event.bytes_written);
    }
}
