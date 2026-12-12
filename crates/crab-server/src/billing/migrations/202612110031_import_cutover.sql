CREATE TABLE crab_billing_repository_imports (
    payload_baseline uuid PRIMARY KEY REFERENCES crab_billing_payload_baselines(id) ON DELETE CASCADE,
    asset_baseline uuid NOT NULL UNIQUE REFERENCES crab_billing_asset_baselines(id) ON DELETE CASCADE,
    root_etag text,
    root_version text,
    published_at_ms bigint CHECK (published_at_ms > 0),
    CHECK (root_etag IS NOT NULL OR root_version IS NOT NULL)
);
