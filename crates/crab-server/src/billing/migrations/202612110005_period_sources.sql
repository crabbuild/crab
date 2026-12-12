CREATE TABLE crab_billing_period_sources (
    organization uuid NOT NULL REFERENCES crab_billing_accounts(organization),
    period_start bigint NOT NULL,
    source text NOT NULL CHECK (source IN ('retention', 'delivery')),
    measured_through bigint NOT NULL CHECK (measured_through > period_start),
    active_start bigint NOT NULL,
    active_end bigint NOT NULL,
    quantity numeric(38,0) NOT NULL CHECK (quantity >= 0),
    evidence_digest text NOT NULL CHECK (evidence_digest ~ '^[0-9a-f]{64}$'),
    PRIMARY KEY (organization, period_start, source),
    CHECK (period_start <= active_start AND active_start < active_end AND active_end <= measured_through),
    CHECK (source <> 'delivery' OR quantity <= 9223372036854775807),
    CHECK (source <> 'retention' OR quantity <= 9223372036854775807::numeric * 2678400),
    CHECK (to_timestamp(period_start) AT TIME ZONE 'UTC' =
        date_trunc('month', to_timestamp(period_start) AT TIME ZONE 'UTC')),
    CHECK (to_timestamp(measured_through) AT TIME ZONE 'UTC' =
        (to_timestamp(period_start) AT TIME ZONE 'UTC') + interval '1 month')
);
