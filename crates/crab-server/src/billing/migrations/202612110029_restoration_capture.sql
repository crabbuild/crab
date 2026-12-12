CREATE TABLE crab_billing_restoration_captures (
    payload_baseline uuid PRIMARY KEY REFERENCES crab_billing_payload_baselines(id) ON DELETE CASCADE,
    asset_baseline uuid NOT NULL UNIQUE REFERENCES crab_billing_asset_baselines(id) ON DELETE CASCADE,
    deletion_event uuid NOT NULL,
    root_etag text,
    root_version text,
    CHECK (root_etag IS NOT NULL OR root_version IS NOT NULL)
);
