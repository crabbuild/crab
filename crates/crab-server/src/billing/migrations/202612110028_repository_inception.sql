CREATE TABLE crab_billing_repository_inceptions (
    repository uuid PRIMARY KEY,
    organization uuid NOT NULL REFERENCES crab_billing_accounts(organization),
    payload_baseline uuid NOT NULL UNIQUE REFERENCES crab_billing_payload_baselines(id),
    asset_baseline uuid NOT NULL UNIQUE REFERENCES crab_billing_asset_baselines(id),
    verified_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
