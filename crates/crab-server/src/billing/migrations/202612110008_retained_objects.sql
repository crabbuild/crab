CREATE TABLE crab_billing_retained_objects (
    organization uuid NOT NULL REFERENCES crab_billing_accounts(organization),
    repository uuid NOT NULL,
    ownership_epoch bigint NOT NULL CHECK (ownership_epoch >= 0),
    placement uuid NOT NULL,
    object_digest text NOT NULL CHECK (object_digest ~ '^[0-9a-f]{64}$'),
    retained_from bigint NOT NULL,
    retained_until bigint,
    encoded_bytes bigint NOT NULL CHECK (encoded_bytes >= 0),
    source_digest text NOT NULL CHECK (source_digest ~ '^[0-9a-f]{64}$'),
    PRIMARY KEY (organization, placement, object_digest, repository, ownership_epoch, retained_from),
    CHECK (retained_until IS NULL OR retained_until > retained_from)
);

CREATE INDEX crab_billing_retained_object_window
    ON crab_billing_retained_objects (organization, retained_from, retained_until);

ALTER TABLE crab_billing_deliveries ADD COLUMN admitted_at bigint NOT NULL
    DEFAULT floor(EXTRACT(EPOCH FROM clock_timestamp()))::bigint;

ALTER TABLE crab_billing_period_sources ADD COLUMN quarantined_at timestamptz;
