CREATE TABLE crab_billing_asset_baselines (
    id uuid PRIMARY KEY,
    repository uuid NOT NULL UNIQUE,
    organization uuid NOT NULL REFERENCES crab_billing_accounts(organization),
    ownership_epoch bigint NOT NULL CHECK (ownership_epoch >= 0),
    placement_generation bigint NOT NULL CHECK (placement_generation > 0),
    provider_namespace text NOT NULL,
    prefix text NOT NULL,
    head_sequence bigint NOT NULL CHECK (head_sequence >= 0),
    head_digest text CHECK (head_digest ~ '^[0-9a-f]{64}$'),
    cursor text,
    completed_at timestamptz,
    CHECK ((head_sequence = 0) = (head_digest IS NULL)),
    CHECK ((cursor IS NULL) = (completed_at IS NOT NULL))
);

CREATE TABLE crab_billing_asset_baseline_objects (
    baseline uuid NOT NULL REFERENCES crab_billing_asset_baselines(id) ON DELETE CASCADE,
    object_key text NOT NULL,
    sha256 text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    encoded_bytes bigint NOT NULL CHECK (encoded_bytes >= 0),
    provider_etag text,
    provider_version text,
    provider_last_modified_ms bigint NOT NULL,
    PRIMARY KEY (baseline, object_key)
);

CREATE TABLE crab_billing_asset_baseline_references (
    baseline uuid NOT NULL,
    reference text NOT NULL,
    object_key text NOT NULL,
    FOREIGN KEY (baseline, object_key)
        REFERENCES crab_billing_asset_baseline_objects(baseline, object_key) ON DELETE CASCADE,
    PRIMARY KEY (baseline, reference)
);
