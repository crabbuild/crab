CREATE TABLE crab_billing_catalog_cursors (
    organization uuid PRIMARY KEY REFERENCES crab_billing_accounts(organization),
    cursor text NOT NULL DEFAULT '{}'
);

CREATE TABLE crab_billing_repository_lifecycle (
    organization uuid NOT NULL REFERENCES crab_billing_accounts(organization),
    repository uuid NOT NULL,
    ownership_epoch bigint NOT NULL CHECK (ownership_epoch >= 0),
    action text NOT NULL CHECK (action IN ('deleted', 'restored')),
    event uuid NOT NULL,
    catalog_revision bigint NOT NULL CHECK (catalog_revision > 0),
    recorded_at_ms bigint NOT NULL CHECK (recorded_at_ms > 0),
    PRIMARY KEY (organization, repository, ownership_epoch, action)
);

ALTER TABLE crab_billing_asset_baselines
    DROP CONSTRAINT crab_billing_asset_baselines_repository_key,
    ADD COLUMN retirement_event uuid,
    ADD UNIQUE (repository, ownership_epoch, placement_generation);
CREATE UNIQUE INDEX crab_billing_active_asset_baseline
    ON crab_billing_asset_baselines (repository) WHERE retirement_event IS NULL;

ALTER TABLE crab_billing_payload_baselines
    DROP CONSTRAINT crab_billing_payload_baselines_repository_key,
    ADD COLUMN retirement_event uuid,
    ADD UNIQUE (repository, ownership_epoch, placement_generation);
CREATE UNIQUE INDEX crab_billing_active_payload_baseline
    ON crab_billing_payload_baselines (repository) WHERE retirement_event IS NULL;
