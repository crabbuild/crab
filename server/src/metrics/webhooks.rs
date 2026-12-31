use std::time::Duration;

use metrics::{Counter, Gauge, Histogram, Key, KeyName, Recorder, Unit};

use super::{METADATA, describe_counter, describe_gauge, key};

const ATTEMPT_STATUS_COUNT: usize = 5;
const HTTP_CLASS_COUNT: usize = 8;

const ATTEMPT_STATUS_LABELS: [&str; ATTEMPT_STATUS_COUNT] = [
    "delivered",
    "transient_failure",
    "permanent_failure",
    "waiting_for_publication",
    "cancelled",
];

const HTTP_CLASS_LABELS: [&str; HTTP_CLASS_COUNT] =
    ["2xx", "3xx", "408", "429", "4xx", "5xx", "network", "none"];

#[derive(Clone, Copy)]
pub(crate) enum WebhookAttemptStatus {
    Delivered,
    TransientFailure,
    PermanentFailure,
    WaitingForPublication,
    Cancelled,
}

#[derive(Clone, Copy)]
pub(crate) enum WebhookHttpClass {
    Http2xx,
    Http3xx,
    Http408,
    Http429,
    Http4xx,
    Http5xx,
    Network,
    None,
}

impl WebhookHttpClass {
    pub(crate) fn from_status(status: Option<u16>, attempted_http: bool) -> Self {
        match status {
            Some(200..=299) => Self::Http2xx,
            Some(300..=399) => Self::Http3xx,
            Some(408) => Self::Http408,
            Some(429) => Self::Http429,
            Some(400..=499) => Self::Http4xx,
            Some(500..=599) => Self::Http5xx,
            _ if attempted_http => Self::Network,
            _ => Self::None,
        }
    }
}

pub(super) struct WebhookMetrics {
    delivery_attempts: [[Counter; HTTP_CLASS_COUNT]; ATTEMPT_STATUS_COUNT],
    delivery_latency: Histogram,
    queue_depth: Gauge,
    oldest_due_age_seconds: Gauge,
    circuits_open: Gauge,
}

impl WebhookMetrics {
    pub(super) fn new(recorder: &impl Recorder) -> Self {
        Self {
            delivery_attempts: ATTEMPT_STATUS_LABELS.map(|status| {
                HTTP_CLASS_LABELS.map(|http_class| {
                    recorder.register_counter(
                        &key(
                            "crab_server_webhook_delivery_attempts_total",
                            &[("status", status), ("http_class", http_class)],
                        ),
                        &METADATA,
                    )
                })
            }),
            delivery_latency: recorder.register_histogram(
                &Key::from_static_name("crab_server_webhook_delivery_latency_seconds"),
                &METADATA,
            ),
            queue_depth: recorder.register_gauge(
                &Key::from_static_name("crab_server_webhook_queue_depth"),
                &METADATA,
            ),
            oldest_due_age_seconds: recorder.register_gauge(
                &Key::from_static_name("crab_server_webhook_oldest_due_age_seconds"),
                &METADATA,
            ),
            circuits_open: recorder.register_gauge(
                &Key::from_static_name("crab_server_webhook_circuits_open"),
                &METADATA,
            ),
        }
    }

    pub(super) fn record_attempt(
        &self,
        status: WebhookAttemptStatus,
        http_class: WebhookHttpClass,
        elapsed: Option<Duration>,
    ) {
        self.delivery_attempts[status as usize][http_class as usize].increment(1);
        if let Some(elapsed) = elapsed {
            self.delivery_latency.record(elapsed.as_secs_f64());
        }
    }

    pub(super) fn set_queue_state(
        &self,
        queue_depth: usize,
        oldest_due_age_seconds: f64,
        circuits_open: usize,
    ) {
        self.queue_depth.set(queue_depth as f64);
        self.oldest_due_age_seconds
            .set(oldest_due_age_seconds.max(0.0));
        self.circuits_open.set(circuits_open as f64);
    }
}

pub(super) fn describe(recorder: &impl Recorder) {
    describe_counter(
        recorder,
        "crab_server_webhook_delivery_attempts_total",
        "Outbound webhook delivery attempts by outcome status and HTTP response class.",
    );
    recorder.describe_histogram(
        KeyName::from_const_str("crab_server_webhook_delivery_latency_seconds"),
        Some(Unit::Seconds),
        "Latency of outbound webhook HTTP delivery attempts.".into(),
    );
    describe_gauge(
        recorder,
        "crab_server_webhook_queue_depth",
        "Queued or in-flight outbound webhook deliveries observed across sampled repositories.",
    );
    describe_gauge(
        recorder,
        "crab_server_webhook_oldest_due_age_seconds",
        "Age in seconds of the oldest overdue outbound webhook delivery across sampled repositories.",
    );
    describe_gauge(
        recorder,
        "crab_server_webhook_circuits_open",
        "Outbound webhook destinations currently in cooldown due to consecutive failures.",
    );
}
