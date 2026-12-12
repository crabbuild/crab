CREATE TABLE crab_billing_git_activations (
    repository uuid NOT NULL,
    sequence bigint NOT NULL,
    activation text NOT NULL CHECK (activation ~ '^[0-9a-f]{64}$'),
    record bytea NOT NULL CHECK (octet_length(record) BETWEEN 1 AND 16384),
    provider_version text,
    provider_etag text,
    provider_last_modified_ms bigint NOT NULL,
    marker_last_modified_ms bigint NOT NULL,
    PRIMARY KEY (repository, sequence),
    UNIQUE (repository, activation),
    FOREIGN KEY (repository, sequence) REFERENCES crab_billing_git_publications(repository, sequence)
);
