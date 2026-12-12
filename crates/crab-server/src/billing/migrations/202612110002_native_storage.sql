CREATE TABLE crab_billing_native_storage (
    organization uuid NOT NULL REFERENCES crab_billing_accounts(organization),
    repository uuid NOT NULL,
    repository_name text NOT NULL,
    ownership_epoch bigint NOT NULL CHECK (ownership_epoch >= 0),
    placement_generation bigint NOT NULL CHECK (placement_generation > 0),
    state_digest text NOT NULL CHECK (state_digest ~ '^[0-9a-f]{64}$'),
    observed_at bigint NOT NULL,
    git_bytes bigint NOT NULL CHECK (git_bytes >= 0),
    xet_bytes bigint NOT NULL CHECK (xet_bytes >= 0),
    lfs_bytes bigint NOT NULL CHECK (lfs_bytes >= 0),
    PRIMARY KEY (organization, repository, ownership_epoch, placement_generation)
);

ALTER TABLE crab_billing_accounts ADD COLUMN setup_refresh_after timestamptz NOT NULL DEFAULT NOW();
ALTER TABLE crab_billing_deliveries ADD COLUMN repository_name text;
CREATE INDEX crab_billing_delivery_history
    ON crab_billing_deliveries (organization, period_start, repository, attempt DESC);

CREATE TABLE crab_billing_merchant (
    test_mode boolean PRIMARY KEY DEFAULT true CHECK (test_mode),
    stripe_account text NOT NULL
);
