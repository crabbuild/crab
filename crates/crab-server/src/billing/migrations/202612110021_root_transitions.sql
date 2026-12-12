CREATE TABLE crab_billing_root_transitions (
    repository uuid NOT NULL,
    organization uuid NOT NULL REFERENCES crab_billing_accounts(organization),
    ownership_epoch bigint NOT NULL CHECK (ownership_epoch >= 0),
    placement_generation bigint NOT NULL CHECK (placement_generation > 0),
    before_digest text NOT NULL CHECK (before_digest ~ '^[0-9a-f]{64}$'),
    after_digest text NOT NULL CHECK (after_digest ~ '^[0-9a-f]{64}$'),
    before_record bytea NOT NULL CHECK (octet_length(before_record) BETWEEN 1 AND 8388608),
    after_record bytea NOT NULL CHECK (octet_length(after_record) BETWEEN 1 AND 8388608),
    before_etag text,
    before_version text,
    prepared_sequence bigint CHECK (prepared_sequence >= 0),
    observed_sequence bigint CHECK (observed_sequence >= 0),
    provider_etag text,
    provider_version text,
    provider_last_modified_ms bigint,
    recovered boolean,
    CHECK (before_digest <> after_digest),
    CHECK (provider_last_modified_ms IS NOT NULL OR (
        observed_sequence IS NULL AND provider_etag IS NULL AND provider_version IS NULL
    )),
    CHECK ((provider_last_modified_ms IS NULL) = (recovered IS NULL)),
    PRIMARY KEY (repository, ownership_epoch, placement_generation, after_digest)
);

CREATE INDEX crab_billing_root_transition_pending
    ON crab_billing_root_transitions (repository, ownership_epoch, placement_generation)
    WHERE provider_last_modified_ms IS NULL;
