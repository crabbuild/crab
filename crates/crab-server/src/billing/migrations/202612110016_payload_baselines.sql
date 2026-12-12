CREATE TABLE crab_billing_payload_baselines (
    id uuid PRIMARY KEY,
    repository uuid NOT NULL UNIQUE,
    organization uuid NOT NULL REFERENCES crab_billing_accounts(organization),
    ownership_epoch bigint NOT NULL CHECK (ownership_epoch >= 0),
    placement_generation bigint NOT NULL CHECK (placement_generation > 0),
    provider_namespace text NOT NULL,
    prefix text NOT NULL,
    root_digest text NOT NULL CHECK (root_digest ~ '^[0-9a-f]{64}$'),
    view_digest text NOT NULL CHECK (view_digest ~ '^[0-9a-f]{64}$'),
    next_source integer NOT NULL DEFAULT 0 CHECK (next_source >= 0),
    completed_at timestamptz
);

CREATE TABLE crab_billing_payload_baseline_objects (
    baseline uuid NOT NULL REFERENCES crab_billing_payload_baselines(id) ON DELETE CASCADE,
    object_key text NOT NULL,
    family text NOT NULL CHECK (family IN ('git', 'xet', 'lfs')),
    payload_bytes bigint NOT NULL CHECK (payload_bytes >= 0),
    encoded_bytes bigint NOT NULL CHECK (encoded_bytes >= payload_bytes),
    provider_etag text,
    provider_version text,
    provider_last_modified_ms bigint NOT NULL,
    PRIMARY KEY (baseline, object_key)
);
