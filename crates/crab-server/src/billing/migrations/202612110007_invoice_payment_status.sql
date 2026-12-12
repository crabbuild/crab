ALTER TABLE crab_billing_periods
    ADD COLUMN next_payment_at bigint,
    ADD COLUMN payment_issue text CHECK (payment_issue IN ('failed', 'action_required')),
    ADD COLUMN payment_issue_at bigint NOT NULL DEFAULT 0;

ALTER TABLE crab_billing_webhooks ADD COLUMN event_created_at bigint NOT NULL DEFAULT 0;
