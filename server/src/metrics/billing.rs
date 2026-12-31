use metrics::{Counter, Gauge, Key, Recorder};

use super::{METADATA, describe_counter, describe_gauge, key};

pub(crate) struct BillingSnapshot {
    pub(crate) sampled_at_seconds: i64,
    pub(crate) delivery_coverage_age_seconds: i64,
    pub(crate) retention_coverage_age_seconds: i64,
    pub(crate) stalled_delivery_age_seconds: i64,
    pub(crate) pending_webhook_age_seconds: i64,
    pub(crate) unresolved_invoice_age_seconds: i64,
}

pub(crate) struct BillingMetrics {
    enabled: Gauge,
    sampled_at: Gauge,
    delivery_coverage: Gauge,
    retention_coverage: Gauge,
    stalled_delivery: Gauge,
    pending_webhook: Gauge,
    unresolved_invoice: Gauge,
    invoice_mismatches: Counter,
    capture_failures: [Counter; 2],
}

#[derive(Clone, Copy)]
pub(crate) enum CaptureSource {
    Payload,
    Asset,
}

impl BillingMetrics {
    pub(super) fn new(recorder: &impl Recorder) -> Self {
        let gauge = |name, help| {
            describe_gauge(recorder, name, help);
            recorder.register_gauge(&Key::from_static_name(name), &METADATA)
        };
        let mismatch = "crab_server_billing_invoice_mismatches_total";
        describe_counter(
            recorder,
            mismatch,
            "Conflicting Stripe invoice or adjustment evidence seen by billing reconciliation.",
        );
        let capture = "crab_server_billing_storage_capture_failures_total";
        describe_counter(
            recorder,
            capture,
            "Native billing storage capture failures by source.",
        );
        Self {
            enabled: gauge(
                "crab_server_billing_enabled",
                "Whether the billing deployment is configured.",
            ),
            sampled_at: gauge(
                "crab_server_billing_sample_timestamp_seconds",
                "Unix timestamp of the latest successful billing ledger sample.",
            ),
            delivery_coverage: gauge(
                "crab_server_billing_delivery_coverage_age_seconds",
                "Seconds since the end of the oldest completed service month missing a verified delivery source.",
            ),
            retention_coverage: gauge(
                "crab_server_billing_retention_coverage_age_seconds",
                "Seconds since the end of the oldest completed service month missing a verified retention source.",
            ),
            stalled_delivery: gauge(
                "crab_server_billing_stalled_delivery_age_seconds",
                "Seconds since the oldest stalled billable delivery checkpoint.",
            ),
            pending_webhook: gauge(
                "crab_server_billing_pending_webhook_age_seconds",
                "Seconds since the oldest pending Stripe webhook was received.",
            ),
            unresolved_invoice: gauge(
                "crab_server_billing_unresolved_invoice_age_seconds",
                "Seconds since the first invoice mutation for the oldest period still awaiting an issued invoice.",
            ),
            invoice_mismatches: recorder
                .register_counter(&Key::from_static_name(mismatch), &METADATA),
            capture_failures: ["payload", "asset"].map(|source| {
                recorder.register_counter(&key(capture, &[("source", source)]), &METADATA)
            }),
        }
    }

    pub(crate) fn enable(&self) {
        self.enabled.set(1.0);
    }

    pub(crate) fn observe(&self, snapshot: BillingSnapshot) {
        self.delivery_coverage
            .set(snapshot.delivery_coverage_age_seconds as f64);
        self.retention_coverage
            .set(snapshot.retention_coverage_age_seconds as f64);
        self.stalled_delivery
            .set(snapshot.stalled_delivery_age_seconds as f64);
        self.pending_webhook
            .set(snapshot.pending_webhook_age_seconds as f64);
        self.unresolved_invoice
            .set(snapshot.unresolved_invoice_age_seconds as f64);
        self.sampled_at.set(snapshot.sampled_at_seconds as f64);
    }

    pub(crate) fn invoice_mismatch(&self) {
        self.invoice_mismatches.increment(1);
    }

    pub(crate) fn capture_failure(&self, source: CaptureSource) {
        self.capture_failures[source as usize].increment(1);
    }
}
