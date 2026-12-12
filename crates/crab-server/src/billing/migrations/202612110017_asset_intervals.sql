CREATE TABLE crab_billing_asset_projections (
    baseline uuid PRIMARY KEY REFERENCES crab_billing_asset_baselines(id) ON DELETE CASCADE,
    sequence bigint NOT NULL CHECK (sequence >= 0),
    digest text CHECK (digest ~ '^[0-9a-f]{64}$'),
    CHECK ((sequence = 0) = (digest IS NULL))
);

CREATE TABLE crab_billing_asset_projected_objects (
    baseline uuid NOT NULL REFERENCES crab_billing_asset_projections(baseline) ON DELETE CASCADE,
    object_key text NOT NULL,
    sha256 text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    encoded_bytes bigint NOT NULL CHECK (encoded_bytes >= 0),
    provider_etag text,
    provider_version text,
    provider_last_modified_ms bigint NOT NULL,
    PRIMARY KEY (baseline, object_key)
);

CREATE TABLE crab_billing_asset_intervals (
    baseline uuid NOT NULL,
    reference text NOT NULL,
    object_key text NOT NULL,
    opened_sequence bigint NOT NULL CHECK (opened_sequence >= 0),
    closed_sequence bigint CHECK (closed_sequence > opened_sequence),
    FOREIGN KEY (baseline, object_key)
        REFERENCES crab_billing_asset_projected_objects(baseline, object_key) ON DELETE CASCADE,
    PRIMARY KEY (baseline, reference, opened_sequence)
);

CREATE UNIQUE INDEX crab_billing_asset_open_reference
    ON crab_billing_asset_intervals (baseline, reference) WHERE closed_sequence IS NULL;
