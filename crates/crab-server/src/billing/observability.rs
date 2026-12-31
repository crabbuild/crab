use std::time::Duration;

use crate::{metrics::BillingSnapshot, server::Server};

use super::{Billing, Error};

impl Billing {
    pub(crate) async fn run_monitoring(&self, server: &Server) {
        let metrics = server.metrics.billing();
        metrics.enable();
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                () = server.cancellation.cancelled() => return,
                _ = interval.tick() => {}
            }
            tokio::select! {
                () = server.cancellation.cancelled() => return,
                result = tokio::time::timeout(Duration::from_secs(3), self.monitoring_snapshot()) => {
                    match result {
                        Ok(Ok(snapshot)) => metrics.observe(snapshot),
                        Ok(Err(error)) => tracing::warn!(%error, "Billing ledger sample deferred"),
                        Err(_) => tracing::warn!("Billing ledger sample timed out"),
                    }
                }
            }
        }
    }

    pub(super) async fn monitoring_snapshot(&self) -> Result<BillingSnapshot, Error> {
        let (sampled_at_seconds, delivery_coverage_age_seconds, retention_coverage_age_seconds) =
            self.read::<crate::cells::billing::sources::Ages>(())
                .await?;
        let queue = self
            .cells
            .query::<crate::cells::billing::webhooks::InspectQueue>(
                crate::cells::Address::Billing,
                None,
                (),
            )
            .await?
            .output;
        Ok(BillingSnapshot {
            sampled_at_seconds,
            delivery_coverage_age_seconds,
            retention_coverage_age_seconds,
            stalled_delivery_age_seconds: queue.stalled_seconds,
            pending_webhook_age_seconds: queue.age_seconds,
            unresolved_invoice_age_seconds: queue.invoice_age_seconds,
        })
    }
}
