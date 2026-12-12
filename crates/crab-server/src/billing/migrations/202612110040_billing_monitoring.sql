ALTER TABLE crab_billing_webhooks
    ADD COLUMN received_at timestamptz NOT NULL DEFAULT statement_timestamp();

-- Older pending events lack an ingest timestamp. Their provider timestamp
-- preserves a conservative age until the queue drains.
UPDATE crab_billing_webhooks SET received_at = to_timestamp(event_created_at)
WHERE NOT processed AND event_created_at > 0;

CREATE INDEX crab_billing_pending_webhook_age ON crab_billing_webhooks (received_at)
    WHERE NOT processed;

CREATE INDEX crab_billing_incomplete_delivery_age ON crab_billing_deliveries (checkpointed_at)
    WHERE incomplete AND NOT export;

CREATE INDEX crab_billing_unissued_periods ON crab_billing_periods (organization, period_start)
    WHERE invoice_status IS NULL;
