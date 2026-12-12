CREATE TABLE crab_billing_history_retirements (
    repository uuid NOT NULL,
    organization uuid NOT NULL REFERENCES crab_billing_accounts(organization),
    ownership_epoch bigint NOT NULL CHECK (ownership_epoch >= 0),
    placement_generation bigint NOT NULL CHECK (placement_generation > 0),
    before_digest text NOT NULL CHECK (before_digest ~ '^[0-9a-f]{64}$'),
    fence_id text NOT NULL CHECK (fence_id ~ '^[0-9a-f]{64}$'),
    expires_at bigint NOT NULL CHECK (expires_at > 0),
    keep_last integer NOT NULL CHECK (keep_last > 0),
    entered_digest text NOT NULL CHECK (entered_digest ~ '^[0-9a-f]{64}$'),
    retired_digest text NOT NULL CHECK (retired_digest ~ '^[0-9a-f]{64}$'),
    released_digest text NOT NULL CHECK (released_digest ~ '^[0-9a-f]{64}$'),
    created_at timestamptz NOT NULL DEFAULT statement_timestamp(),
    state text NOT NULL DEFAULT 'queued' CHECK (state IN ('queued', 'applied', 'superseded')),
    PRIMARY KEY (repository, before_digest)
);

CREATE UNIQUE INDEX crab_billing_one_history_retirement
    ON crab_billing_history_retirements (repository) WHERE state = 'queued';
