-- A legacy collector could have reached any step after recording this time.
ALTER TABLE crab_billing_periods RENAME COLUMN stripe_started_at TO legacy_stripe_started_at;

CREATE TABLE crab_billing_invoice_operations (
    organization uuid NOT NULL,
    period_start bigint NOT NULL,
    step text NOT NULL CHECK (step IN ('draft', 'line-team', 'line-storage', 'line-downloads', 'finalize')),
    request_digest text NOT NULL CHECK (request_digest ~ '^[0-9a-f]{64}$'),
    started_at timestamptz NOT NULL,
    stripe_draft text CHECK (stripe_draft IS NULL OR (step = 'draft' AND stripe_draft ~ '^in_[a-zA-Z0-9_]+$')),
    PRIMARY KEY (organization, period_start, step),
    FOREIGN KEY (organization, period_start) REFERENCES crab_billing_periods
);
