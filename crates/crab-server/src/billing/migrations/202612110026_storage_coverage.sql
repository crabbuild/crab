CREATE TABLE crab_billing_storage_coverage (
    organization uuid NOT NULL REFERENCES crab_billing_accounts(organization),
    period_start bigint NOT NULL,
    period_end bigint NOT NULL,
    active_start bigint NOT NULL,
    active_end bigint NOT NULL,
    audit_digest text NOT NULL CHECK (audit_digest ~ '^[0-9a-f]{64}$'),
    manifest jsonb NOT NULL,
    approved_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    retry_after timestamptz NOT NULL DEFAULT clock_timestamp(),
    certified_at timestamptz,
    PRIMARY KEY (organization, period_start),
    CHECK (period_start <= active_start AND active_start < active_end AND active_end <= period_end)
);
