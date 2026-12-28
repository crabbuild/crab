use std::{
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::{Duration, Instant},
};

use axum::{
    body::Body,
    http::{Method, StatusCode},
};
use bytes::Bytes;
use http_body::{Body as _, Frame, SizeHint};
use metrics::{Counter, Gauge, Histogram, Key, KeyName, Label, Level, Metadata, Recorder, Unit};
use metrics_exporter_prometheus::{PrometheusBuilder, PrometheusHandle};

mod billing;
mod datasets;
pub(crate) use datasets::DatasetMetrics;
mod git;
mod webhooks;

pub(crate) use billing::{BillingMetrics, BillingSnapshot, CaptureSource};

pub(crate) use webhooks::{WebhookAttemptStatus, WebhookHttpClass};

const METHOD_COUNT: usize = 6;
const OUTCOME_COUNT: usize = 7;
const ADMISSION_COUNT: usize = 9;
const TRANSFER_REJECTION_COUNT: usize = 2;
const PROJECTION_PROBE_RESULT_COUNT: usize = 3;
const PROJECTION_PHASE_COUNT: usize = 1;
const PROJECTION_BUILD_RESULT_COUNT: usize = 3;
const PROJECTION_BATCH_KIND_COUNT: usize = 2;
const PROJECTION_ORIGIN_READ_KIND_COUNT: usize = 2;
const DURATION_BUCKETS_SECONDS: [f64; 16] = [
    0.005, 0.010, 0.025, 0.050, 0.100, 0.250, 0.500, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0,
    600.0,
];
const METHOD_LABELS: [&str; METHOD_COUNT] = ["get", "head", "put", "post", "delete", "other"];
const OUTCOME_LABELS: [&str; OUTCOME_COUNT] =
    ["1xx", "2xx", "3xx", "4xx", "5xx", "other", "cancelled"];
pub(crate) const ADMISSION_LABELS: [&str; ADMISSION_COUNT] = [
    "read",
    "git_transfer",
    "application",
    "maintenance",
    "bulk_read",
    "dataset_page",
    "dataset_projection",
    "git_discovery",
    "git_receive",
];
const TRANSFER_REJECTION_LABELS: [&str; TRANSFER_REJECTION_COUNT] = ["capacity", "coordination"];

const PROJECTION_PROBE_RESULT_LABELS: [&str; PROJECTION_PROBE_RESULT_COUNT] =
    ["ready", "changed", "error"];
const PROJECTION_PHASE_LABELS: [&str; PROJECTION_PHASE_COUNT] = ["reconcile"];
const PROJECTION_BUILD_RESULT_LABELS: [&str; PROJECTION_BUILD_RESULT_COUNT] =
    ["ok", "error", "superseded"];
const PROJECTION_BATCH_KIND_LABELS: [&str; PROJECTION_BATCH_KIND_COUNT] = ["refs", "layers"];
const PROJECTION_ORIGIN_READ_KIND_LABELS: [&str; PROJECTION_ORIGIN_READ_KIND_COUNT] =
    ["snapshot", "graph"];
const METADATA: Metadata<'static> =
    Metadata::new("crab_server", Level::INFO, Some("crab_server::metrics"));

#[derive(Clone)]
pub(crate) struct Metrics {
    inner: Arc<MetricsInner>,
}

#[derive(Clone, Copy)]
pub(crate) enum SqlPhase {
    Admission,
    Planning,
    Execution,
    Publication,
    Recovery,
}

const SQL_PHASE_LABELS: [&str; 5] = [
    "admission",
    "planning",
    "execution",
    "publication",
    "recovery",
];

#[must_use]
pub(crate) struct SqlObservation<'a> {
    seconds: &'a [Histogram; 2],
    start: Instant,
    ok: bool,
}

impl SqlObservation<'_> {
    pub(crate) fn finish(mut self, ok: bool) {
        self.ok = ok;
    }
}

impl Drop for SqlObservation<'_> {
    fn drop(&mut self) {
        // A deadline or disconnect can drop a phase future before it
        // returns an error. Count that attempt exactly once as a failure.
        self.seconds[usize::from(self.ok)].record(self.start.elapsed().as_secs_f64());
    }
}

struct MetricsInner {
    sql_seconds: [[Histogram; 2]; SQL_PHASE_LABELS.len()],
    handle: PrometheusHandle,
    git: git::GitReadMetrics,
    webhooks: webhooks::WebhookMetrics,
    billing: BillingMetrics,
    datasets: DatasetMetrics,
    methods: [MethodMetrics; METHOD_COUNT],
    admission: [AdmissionMetrics; ADMISSION_COUNT],
    repositories: Gauge,
    catalog_healthy: Gauge,
    draining: Gauge,
    receive_workers: Gauge,
    catalog_refresh_failures: Counter,
    registry_responses: [Counter; 4],
    registry_retries: Counter,
    registry_wait: Histogram,
    retention_failures: Counter,
    unclaimed_callbacks: Counter,
    transfer_admission_rejections: [Counter; TRANSFER_REJECTION_COUNT],
    projection_probes: [Counter; PROJECTION_PROBE_RESULT_COUNT],
    projection_probe_seconds: [Histogram; PROJECTION_PROBE_RESULT_COUNT],
    projection_build_seconds: [[Histogram; PROJECTION_BUILD_RESULT_COUNT]; PROJECTION_PHASE_COUNT],
    projection_batch_rows: [Counter; PROJECTION_BATCH_KIND_COUNT],
    projection_batch_bytes: [Counter; PROJECTION_BATCH_KIND_COUNT],
    projection_superseded: Counter,
    projection_ready: Gauge,
    projection_lag_generations: Gauge,
    projection_lag_seconds: Gauge,
    projection_sqlite_bytes: Gauge,
    projection_origin_reads: [Counter; PROJECTION_ORIGIN_READ_KIND_COUNT],
}

struct MethodMetrics {
    requests: [Counter; OUTCOME_COUNT],
    in_flight: Gauge,
    active_sized_response_bytes: Gauge,
    duration: Histogram,
    body_errors: Counter,
    body_aborts: Counter,
}

struct AdmissionMetrics {
    available: Gauge,
    capacity: Gauge,
}

#[derive(Default)]
pub(crate) struct RuntimeSnapshot {
    pub(crate) repositories: usize,
    pub(crate) catalog_healthy: bool,
    pub(crate) draining: bool,
    pub(crate) receive_workers: usize,
    pub(crate) registry_retries: u64,
    pub(crate) admission_available: [usize; ADMISSION_COUNT],
    pub(crate) admission_capacity: [usize; ADMISSION_COUNT],
}

impl Metrics {
    pub(crate) fn new() -> Result<Self, metrics_exporter_prometheus::BuildError> {
        let recorder = PrometheusBuilder::new()
            .set_buckets(&DURATION_BUCKETS_SECONDS)?
            .build_recorder();
        describe_metrics(&recorder);
        let methods = METHOD_LABELS.map(|method| MethodMetrics::new(&recorder, method));
        let admission = ADMISSION_LABELS.map(|class| AdmissionMetrics::new(&recorder, class));
        Ok(Self {
            inner: Arc::new(MetricsInner {
                handle: recorder.handle(),
                sql_seconds: SQL_PHASE_LABELS.map(|phase| {
                    ["error", "ok"].map(|outcome| {
                        recorder.register_histogram(
                            &key(
                                "crab_iceberg_sql_phase_seconds",
                                &[("phase", phase), ("outcome", outcome)],
                            ),
                            &METADATA,
                        )
                    })
                }),
                git: git::GitReadMetrics::new(&recorder),
                webhooks: webhooks::WebhookMetrics::new(&recorder),
                billing: BillingMetrics::new(&recorder),
                datasets: DatasetMetrics::new(&recorder),
                methods,
                admission,
                repositories: recorder.register_gauge(
                    &Key::from_static_name("crab_server_repositories"),
                    &METADATA,
                ),
                catalog_healthy: recorder.register_gauge(
                    &Key::from_static_name("crab_server_catalog_healthy"),
                    &METADATA,
                ),
                draining: recorder
                    .register_gauge(&Key::from_static_name("crab_server_draining"), &METADATA),
                receive_workers: recorder.register_gauge(
                    &Key::from_static_name("crab_server_receive_workers"),
                    &METADATA,
                ),
                unclaimed_callbacks: recorder.register_counter(
                    &Key::from_static_name("crab_auth_unclaimed_callback_failures_total"),
                    &METADATA,
                ),
                registry_retries: recorder.register_counter(
                    &Key::from_static_name("crab_registry_cell_retries_total"),
                    &METADATA,
                ),
                registry_responses: ["429", "503", "other_5xx", "other"].map(|status| {
                    recorder.register_counter(
                        &key("crab_registry_responses_total", &[("status", status)]),
                        &METADATA,
                    )
                }),
                registry_wait: recorder.register_histogram(
                    &Key::from_static_name("crab_registry_admission_wait_seconds"),
                    &METADATA,
                ),
                retention_failures: recorder.register_counter(
                    &Key::from_static_name("crab_registry_retention_failures_total"),
                    &METADATA,
                ),
                catalog_refresh_failures: recorder.register_counter(
                    &Key::from_static_name("crab_server_catalog_refresh_failures_total"),
                    &METADATA,
                ),
                transfer_admission_rejections: TRANSFER_REJECTION_LABELS.map(|reason| {
                    recorder.register_counter(
                        &key(
                            "crab_server_transfer_admission_rejections_total",
                            &[("reason", reason)],
                        ),
                        &METADATA,
                    )
                }),
                projection_probes: PROJECTION_PROBE_RESULT_LABELS.map(|result| {
                    recorder.register_counter(
                        &key("crab_git_projection_probe_total", &[("result", result)]),
                        &METADATA,
                    )
                }),
                projection_probe_seconds: PROJECTION_PROBE_RESULT_LABELS.map(|result| {
                    recorder.register_histogram(
                        &key("crab_git_projection_probe_seconds", &[("result", result)]),
                        &METADATA,
                    )
                }),
                projection_build_seconds: std::array::from_fn(|phase| {
                    std::array::from_fn(|result| {
                        recorder.register_histogram(
                            &key(
                                "crab_git_projection_build_seconds",
                                &[
                                    ("phase", PROJECTION_PHASE_LABELS[phase]),
                                    ("result", PROJECTION_BUILD_RESULT_LABELS[result]),
                                ],
                            ),
                            &METADATA,
                        )
                    })
                }),
                projection_batch_rows: PROJECTION_BATCH_KIND_LABELS.map(|kind| {
                    recorder.register_counter(
                        &key("crab_git_projection_batch_rows_total", &[("kind", kind)]),
                        &METADATA,
                    )
                }),
                projection_batch_bytes: PROJECTION_BATCH_KIND_LABELS.map(|kind| {
                    recorder.register_counter(
                        &key("crab_git_projection_batch_bytes_total", &[("kind", kind)]),
                        &METADATA,
                    )
                }),
                projection_superseded: recorder.register_counter(
                    &Key::from_static_name("crab_git_projection_superseded_total"),
                    &METADATA,
                ),
                projection_ready: recorder.register_gauge(
                    &Key::from_static_name("crab_git_projection_ready"),
                    &METADATA,
                ),
                projection_lag_generations: recorder.register_gauge(
                    &Key::from_static_name("crab_git_projection_lag_generations"),
                    &METADATA,
                ),
                projection_lag_seconds: recorder.register_gauge(
                    &Key::from_static_name("crab_git_projection_lag_seconds"),
                    &METADATA,
                ),
                projection_sqlite_bytes: recorder.register_gauge(
                    &Key::from_static_name("crab_git_projection_sqlite_bytes"),
                    &METADATA,
                ),
                projection_origin_reads: PROJECTION_ORIGIN_READ_KIND_LABELS.map(|kind| {
                    recorder.register_counter(
                        &key("crab_git_projection_origin_reads_total", &[("kind", kind)]),
                        &METADATA,
                    )
                }),
            }),
        })
    }

    pub(crate) fn start_sql(&self, phase: SqlPhase) -> SqlObservation<'_> {
        SqlObservation {
            seconds: &self.inner.sql_seconds[phase as usize],
            start: Instant::now(),
            ok: false,
        }
    }

    pub(crate) fn datasets(&self) -> &DatasetMetrics {
        &self.inner.datasets
    }

    pub(crate) fn billing(&self) -> &BillingMetrics {
        &self.inner.billing
    }

    pub(crate) fn start_request(&self, method: &Method) -> RequestObservation {
        let method = method_index(method);
        self.inner.methods[method].in_flight.increment(1);
        RequestObservation {
            metrics: self.clone(),
            method,
            started: Instant::now(),
            outcome_recorded: false,
            finished: false,
            body_bytes: 0,
        }
    }

    pub(crate) fn record_unclaimed_callback_failure(&self) {
        self.inner.unclaimed_callbacks.increment(1);
    }

    pub(crate) fn registry_response(&self, status: StatusCode) {
        let index = match status {
            StatusCode::TOO_MANY_REQUESTS => 0,
            StatusCode::SERVICE_UNAVAILABLE => 1,
            status if status.is_server_error() => 2,
            _ => 3,
        };
        self.inner.registry_responses[index].increment(1);
    }

    pub(crate) fn registry_wait(&self, elapsed: Duration) {
        self.inner.registry_wait.record(elapsed.as_secs_f64());
    }

    pub(crate) fn registry_retention_failure(&self) {
        self.inner.retention_failures.increment(1);
    }

    pub(crate) fn record_catalog_refresh_failure(&self) {
        self.inner.catalog_refresh_failures.increment(1);
    }

    pub(crate) fn record_transfer_admission_rejection(&self, coordination: bool) {
        self.inner.transfer_admission_rejections[usize::from(coordination)].increment(1);
    }

    pub(crate) fn record_projection_probe(&self, result: ProjectionProbeResult, elapsed: Duration) {
        self.inner.projection_probes[result as usize].increment(1);
        self.inner.projection_probe_seconds[result as usize].record(elapsed.as_secs_f64());
    }

    pub(crate) fn record_projection_build(
        &self,
        phase: ProjectionPhase,
        result: ProjectionBuildResult,
        elapsed: Duration,
    ) {
        self.inner.projection_build_seconds[phase as usize][result as usize]
            .record(elapsed.as_secs_f64());
    }

    pub(crate) fn record_projection_batch(&self, kind: ProjectionBatchKind, rows: u64, bytes: u64) {
        let index = kind as usize;
        self.inner.projection_batch_rows[index].increment(rows);
        self.inner.projection_batch_bytes[index].increment(bytes);
    }

    pub(crate) fn record_projection_superseded(&self) {
        self.inner.projection_superseded.increment(1);
    }

    pub(crate) fn update_projection_state(
        &self,
        ready: bool,
        lag_generations: u64,
        lag_seconds: f64,
        sqlite_bytes: u64,
    ) {
        self.inner.projection_ready.set(f64::from(ready));
        self.inner
            .projection_lag_generations
            .set(lag_generations as f64);
        self.inner.projection_lag_seconds.set(lag_seconds);
        self.inner.projection_sqlite_bytes.set(sqlite_bytes as f64);
    }

    pub(crate) fn record_projection_origin_read(&self, kind: ProjectionOriginReadKind) {
        self.inner.projection_origin_reads[kind as usize].increment(1);
    }

    pub(crate) fn record_webhook_attempt(
        &self,
        status: WebhookAttemptStatus,
        http_class: WebhookHttpClass,
        elapsed: Option<Duration>,
    ) {
        self.inner
            .webhooks
            .record_attempt(status, http_class, elapsed);
    }

    pub(crate) fn set_webhook_queue_state(
        &self,
        queue_depth: usize,
        oldest_due_age_seconds: f64,
        circuits_open: usize,
    ) {
        self.inner
            .webhooks
            .set_queue_state(queue_depth, oldest_due_age_seconds, circuits_open);
    }

    pub(crate) fn render(&self, snapshot: RuntimeSnapshot) -> String {
        self.inner
            .registry_retries
            .absolute(snapshot.registry_retries);
        self.inner.repositories.set(snapshot.repositories as f64);
        self.inner
            .catalog_healthy
            .set(f64::from(snapshot.catalog_healthy));
        self.inner.draining.set(f64::from(snapshot.draining));
        self.inner
            .receive_workers
            .set(snapshot.receive_workers as f64);
        for (index, admission) in self.inner.admission.iter().enumerate() {
            admission
                .available
                .set(snapshot.admission_available[index] as f64);
            admission
                .capacity
                .set(snapshot.admission_capacity[index] as f64);
        }
        self.inner.handle.run_upkeep();
        self.inner.handle.render()
    }

    fn record_request(&self, method: usize, outcome: usize) {
        self.inner.methods[method].requests[outcome].increment(1);
    }

    fn record_duration(&self, method: usize, started: Instant) {
        self.inner.methods[method]
            .duration
            .record(started.elapsed().as_secs_f64());
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ProjectionProbeResult {
    Ready,
    Changed,
    Error,
}

#[derive(Clone, Copy)]
pub(crate) enum ProjectionPhase {
    Reconcile,
}

#[derive(Clone, Copy)]
pub(crate) enum ProjectionBuildResult {
    Ok,
    Error,
    Superseded,
}

#[derive(Clone, Copy)]
pub(crate) enum ProjectionBatchKind {
    Refs,
    Layers,
}

#[derive(Clone, Copy)]
pub(crate) enum ProjectionOriginReadKind {
    Snapshot,
    Graph,
}

impl MethodMetrics {
    fn new(recorder: &impl Recorder, method: &'static str) -> Self {
        Self {
            requests: OUTCOME_LABELS.map(|outcome| {
                recorder.register_counter(
                    &key(
                        "crab_server_requests_total",
                        &[("method", method), ("outcome", outcome)],
                    ),
                    &METADATA,
                )
            }),
            in_flight: recorder.register_gauge(
                &key("crab_server_in_flight_requests", &[("method", method)]),
                &METADATA,
            ),
            active_sized_response_bytes: recorder.register_gauge(
                &key(
                    "crab_server_active_sized_response_bytes",
                    &[("method", method)],
                ),
                &METADATA,
            ),
            duration: recorder.register_histogram(
                &key(
                    "crab_server_request_duration_seconds",
                    &[("method", method)],
                ),
                &METADATA,
            ),
            body_errors: recorder.register_counter(
                &key(
                    "crab_server_response_body_errors_total",
                    &[("method", method)],
                ),
                &METADATA,
            ),
            body_aborts: recorder.register_counter(
                &key(
                    "crab_server_response_body_aborts_total",
                    &[("method", method)],
                ),
                &METADATA,
            ),
        }
    }
}

impl AdmissionMetrics {
    fn new(recorder: &impl Recorder, class: &'static str) -> Self {
        Self {
            available: recorder.register_gauge(
                &key(
                    "crab_server_admission_available_permits",
                    &[("class", class)],
                ),
                &METADATA,
            ),
            capacity: recorder.register_gauge(
                &key("crab_server_admission_capacity", &[("class", class)]),
                &METADATA,
            ),
        }
    }
}

pub(crate) struct RequestObservation {
    metrics: Metrics,
    method: usize,
    started: Instant,
    outcome_recorded: bool,
    finished: bool,
    body_bytes: u64,
}

impl RequestObservation {
    pub(crate) fn response(mut self, status: StatusCode) -> Self {
        self.metrics
            .record_request(self.method, status_outcome(status));
        self.outcome_recorded = true;
        self
    }

    fn body_error(&mut self) {
        self.metrics.inner.methods[self.method]
            .body_errors
            .increment(1);
        self.finish();
    }

    fn body_abort(&mut self) {
        self.metrics.inner.methods[self.method]
            .body_aborts
            .increment(1);
        self.finish();
    }

    fn finish(&mut self) {
        if self.finished {
            return;
        }
        self.metrics.record_duration(self.method, self.started);
        self.metrics.inner.methods[self.method]
            .in_flight
            .decrement(1);
        self.metrics.inner.methods[self.method]
            .active_sized_response_bytes
            .decrement(self.body_bytes as f64);
        self.body_bytes = 0;
        self.finished = true;
    }
}

impl Drop for RequestObservation {
    fn drop(&mut self) {
        if !self.outcome_recorded {
            self.metrics.record_request(self.method, 6);
            self.outcome_recorded = true;
        }
        self.finish();
    }
}

pub(crate) struct ObservedBody {
    inner: Body,
    observation: Option<RequestObservation>,
}

impl ObservedBody {
    pub(crate) fn new(inner: Body, mut observation: RequestObservation) -> Self {
        let observation = if inner.is_end_stream() {
            observation.finish();
            None
        } else {
            // Keep the initial exact body size through completion or drop.
            // This is a body-lifetime estimate, excluding unknown streams and
            // additional transport buffers rather than asserting process RSS.
            observation.body_bytes = inner.size_hint().exact().unwrap_or(0);
            observation.metrics.inner.methods[observation.method]
                .active_sized_response_bytes
                .increment(observation.body_bytes as f64);
            Some(observation)
        };
        Self { inner, observation }
    }

    fn finish(&mut self) {
        if let Some(mut observation) = self.observation.take() {
            observation.finish();
        }
    }
}

impl http_body::Body for ObservedBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        match Pin::new(&mut this.inner).poll_frame(context) {
            Poll::Ready(Some(Ok(frame))) => {
                if this.inner.is_end_stream() {
                    this.finish();
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(Some(Err(error))) => {
                if let Some(mut observation) = this.observation.take() {
                    observation.body_error();
                }
                Poll::Ready(Some(Err(error)))
            }
            Poll::Ready(None) => {
                this.finish();
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

impl Drop for ObservedBody {
    fn drop(&mut self) {
        if let Some(mut observation) = self.observation.take() {
            observation.body_abort();
        }
    }
}

fn describe_metrics(recorder: &impl Recorder) {
    recorder.describe_histogram(
        KeyName::from_const_str("crab_iceberg_sql_phase_seconds"),
        Some(Unit::Seconds),
        "Iceberg SQL phase duration by phase and outcome, including failed attempts.".into(),
    );
    describe_counter(
        recorder,
        "crab_registry_cell_retries_total",
        "Retries dispatched to registry metadata Cells.",
    );
    describe_counter(
        recorder,
        "crab_registry_responses_total",
        "Browser and native registry responses by overload and error status.",
    );
    describe_counter(
        recorder,
        "crab_registry_retention_failures_total",
        "Failed registry retention sweeps or individual registry attempts.",
    );
    recorder.describe_histogram(
        KeyName::from_const_str("crab_registry_admission_wait_seconds"),
        Some(Unit::Seconds),
        "Wait for browser registry and bulk download capacity.".into(),
    );
    describe_counter(
        recorder,
        "crab_auth_unclaimed_callback_failures_total",
        "Callbacks that failed to obtain an original browser-bound Flow claim; no identity labels.",
    );
    describe_counter(
        recorder,
        "crab_server_requests_total",
        "Public HTTP requests by bounded method and response class.",
    );
    describe_gauge(
        recorder,
        "crab_server_in_flight_requests",
        "Public requests whose handler or response body is still active.",
    );
    describe_gauge(
        recorder,
        "crab_server_active_sized_response_bytes",
        "Initial exact sizes of unfinished response bodies; excludes unknown streams and transport buffers, not an RSS estimate.",
    );
    recorder.describe_histogram(
        KeyName::from_const_str("crab_server_request_duration_seconds"),
        Some(Unit::Seconds),
        "Full public request and response-body lifetime.".into(),
    );
    describe_counter(
        recorder,
        "crab_server_response_body_errors_total",
        "Response streams that failed after headers were produced.",
    );
    describe_counter(
        recorder,
        "crab_server_response_body_aborts_total",
        "Response streams dropped before their body completed.",
    );
    describe_gauge(
        recorder,
        "crab_server_admission_available_permits",
        "Available permits in this process; dataset projections also require a deployment-wide storage lease.",
    );
    describe_gauge(
        recorder,
        "crab_server_admission_capacity",
        "Configured permits in each process-local admission class.",
    );
    describe_gauge(
        recorder,
        "crab_server_repositories",
        "Repositories loaded from the durable catalog.",
    );
    describe_gauge(
        recorder,
        "crab_server_catalog_healthy",
        "Whether the latest catalog refresh and storage probe succeeded.",
    );
    describe_gauge(
        recorder,
        "crab_server_draining",
        "Whether graceful shutdown has started.",
    );
    describe_gauge(
        recorder,
        "crab_server_receive_workers",
        "Receive workers retained for publication or cleanup.",
    );
    describe_counter(
        recorder,
        "crab_server_catalog_refresh_failures_total",
        "Catalog refresh attempts that failed or moved backwards.",
    );
    describe_counter(
        recorder,
        "crab_server_transfer_admission_rejections_total",
        "Transfers rejected because no slot was free, or because a storage lease failed.",
    );
    describe_counter(
        recorder,
        "crab_git_projection_probe_total",
        "Repository projection source probes by bounded result.",
    );
    recorder.describe_histogram(
        KeyName::from_const_str("crab_git_projection_probe_seconds"),
        Some(Unit::Seconds),
        "Repository projection source probe duration by bounded result.".into(),
    );
    recorder.describe_histogram(
        KeyName::from_const_str("crab_git_projection_build_seconds"),
        Some(Unit::Seconds),
        "Repository projection build duration by phase and result.".into(),
    );
    describe_counter(
        recorder,
        "crab_git_projection_batch_rows_total",
        "Rows submitted to repository projection batches by kind.",
    );
    describe_counter(
        recorder,
        "crab_git_projection_batch_bytes_total",
        "Serialized bytes submitted to repository projection batches by kind.",
    );
    describe_counter(
        recorder,
        "crab_git_projection_superseded_total",
        "Projection epochs superseded after an origin identity changed.",
    );
    describe_gauge(
        recorder,
        "crab_git_projection_ready",
        "Whether the most recently observed repository projection is ready.",
    );
    describe_gauge(
        recorder,
        "crab_git_projection_lag_generations",
        "Manifest generations between origin and the ready projection.",
    );
    describe_gauge(
        recorder,
        "crab_git_projection_sqlite_bytes",
        "Approximate repository projection SQLite bytes when available.",
    );
    describe_counter(
        recorder,
        "crab_git_projection_origin_reads_total",
        "Origin reads performed while rebuilding repository projections by kind.",
    );
    webhooks::describe(recorder);
}

fn describe_counter(recorder: &impl Recorder, name: &'static str, description: &'static str) {
    recorder.describe_counter(KeyName::from_const_str(name), None, description.into());
}

fn describe_gauge(recorder: &impl Recorder, name: &'static str, description: &'static str) {
    recorder.describe_gauge(KeyName::from_const_str(name), None, description.into());
}

fn key(name: &'static str, labels: &[(&'static str, &'static str)]) -> Key {
    Key::from_parts(
        name,
        labels
            .iter()
            .map(|(name, value)| Label::from_static_parts(name, value))
            .collect::<Vec<_>>(),
    )
}

fn method_index(method: &Method) -> usize {
    match *method {
        Method::GET => 0,
        Method::HEAD => 1,
        Method::PUT => 2,
        Method::POST => 3,
        Method::DELETE => 4,
        _ => 5,
    }
}

fn status_outcome(status: StatusCode) -> usize {
    match status.as_u16() / 100 {
        1 => 0,
        2 => 1,
        3 => 2,
        4 => 3,
        5 => 4,
        _ => 5,
    }
}

#[cfg(test)]
mod tests;
