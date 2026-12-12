CREATE TABLE crab_billing_git_publications (
    organization uuid NOT NULL REFERENCES crab_billing_accounts(organization),
    repository uuid NOT NULL,
    ownership_epoch bigint NOT NULL CHECK (ownership_epoch >= 0),
    placement_generation bigint NOT NULL CHECK (placement_generation > 0),
    sequence bigint NOT NULL CHECK (sequence > 0),
    acknowledged_at_ms bigint NOT NULL CHECK (acknowledged_at_ms > 0),
    base_root text NOT NULL CHECK (base_root ~ '^[0-9a-f]{64}$'),
    transaction_id text NOT NULL CHECK (transaction_id ~ '^[0-9a-f]{64}$'),
    run_hash text NOT NULL CHECK (run_hash ~ '^[0-9a-f]{64}$'),
    run_size bigint NOT NULL CHECK (run_size > 0),
    PRIMARY KEY (repository, sequence)
);

ALTER TABLE crab_billing_merchant ADD COLUMN collection_paused boolean NOT NULL DEFAULT false;
