CREATE TABLE crab_billing_accounts (
    organization uuid PRIMARY KEY,
    authorizing_actor uuid NOT NULL,
    setup_attempt uuid NOT NULL UNIQUE,
    created_at bigint NOT NULL,
    plan_revision integer NOT NULL CHECK (plan_revision = 1),
    stripe_customer text UNIQUE,
    checkout_session text UNIQUE,
    payment_ready boolean NOT NULL DEFAULT false,
    activated_at bigint,
    cancellation_at bigint,
    CHECK (activated_at IS NULL OR payment_ready)
);

CREATE TABLE crab_billing_periods (
    organization uuid NOT NULL REFERENCES crab_billing_accounts(organization),
    period_start bigint NOT NULL,
    period_end bigint NOT NULL,
    active_start bigint NOT NULL,
    active_end bigint NOT NULL,
    stored_byte_seconds numeric(38,0) NOT NULL CHECK (stored_byte_seconds >= 0),
    downloaded_bytes bigint NOT NULL CHECK (downloaded_bytes >= 0),
    measured_through bigint NOT NULL,
    coverage_digest text,
    stripe_started_at bigint,
    collection_retry_after timestamptz NOT NULL DEFAULT NOW(),
    invoice_refresh_after timestamptz NOT NULL DEFAULT NOW(),
    stripe_invoice text UNIQUE,
    invoice_status text,
    invoice_total_cents bigint,
    PRIMARY KEY (organization, period_start),
    CHECK (period_start < period_end),
    CHECK (period_start <= active_start AND active_start <= active_end AND active_end <= period_end),
    CHECK (period_start <= measured_through AND measured_through <= period_end),
    CHECK (coverage_digest IS NULL OR measured_through = period_end)
);

CREATE TABLE crab_billing_webhooks (
    event text PRIMARY KEY,
    kind text NOT NULL,
    stripe_object text NOT NULL,
    processed boolean NOT NULL DEFAULT false,
    retry_after timestamptz NOT NULL DEFAULT NOW()
);

CREATE TABLE crab_billing_deliveries (
    attempt uuid PRIMARY KEY,
    organization uuid NOT NULL REFERENCES crab_billing_accounts(organization),
    repository uuid NOT NULL,
    ownership_epoch bigint NOT NULL,
    period_start bigint NOT NULL,
    confirmed_bytes bigint NOT NULL DEFAULT 0 CHECK (confirmed_bytes >= 0),
    terminal boolean NOT NULL DEFAULT false
);

CREATE INDEX crab_billing_delivery_period ON crab_billing_deliveries (organization, period_start);
