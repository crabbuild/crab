CREATE TABLE crab_billing_asset_receipts (
    repository uuid NOT NULL,
    sequence bigint NOT NULL CHECK (sequence > 0),
    digest text NOT NULL CHECK (digest ~ '^[0-9a-f]{64}$'),
    receipt jsonb NOT NULL,
    PRIMARY KEY (repository, sequence)
);
