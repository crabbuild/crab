CREATE TABLE crab_billing_repository_retirements (
    payload_baseline uuid PRIMARY KEY REFERENCES crab_billing_payload_baselines(id) ON DELETE CASCADE,
    asset_baseline uuid NOT NULL UNIQUE REFERENCES crab_billing_asset_baselines(id) ON DELETE CASCADE,
    event uuid NOT NULL,
    git_sequence bigint NOT NULL CHECK (git_sequence >= 0),
    root_digest text NOT NULL CHECK (root_digest ~ '^[0-9a-f]{64}$'),
    asset_sequence bigint NOT NULL CHECK (asset_sequence >= 0),
    asset_digest text CHECK (asset_digest ~ '^[0-9a-f]{64}$'),
    verified_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    CHECK ((asset_sequence = 0) = (asset_digest IS NULL))
);
