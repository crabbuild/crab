CREATE TABLE crab_billing_git_frontiers (
    repository uuid NOT NULL,
    activation text NOT NULL CHECK (activation ~ '^[0-9a-f]{64}$'),
    organization uuid NOT NULL REFERENCES crab_billing_accounts(organization),
    ownership_epoch bigint NOT NULL CHECK (ownership_epoch >= 0),
    placement_generation bigint NOT NULL CHECK (placement_generation > 0),
    transaction_id text NOT NULL CHECK (transaction_id ~ '^[0-9a-f]{64}$'),
    root_digest text NOT NULL CHECK (root_digest ~ '^[0-9a-f]{64}$'),
    root_record bytea NOT NULL CHECK (octet_length(root_record) BETWEEN 1 AND 8388608),
    ref_count integer NOT NULL CHECK (ref_count > 0),
    PRIMARY KEY (repository, activation)
);

CREATE TABLE crab_billing_git_frontier_heads (
    repository uuid NOT NULL,
    activation text NOT NULL,
    ref_name text NOT NULL,
    head_record bytea NOT NULL CHECK (octet_length(head_record) > 0),
    PRIMARY KEY (repository, activation, ref_name),
    FOREIGN KEY (repository, activation) REFERENCES crab_billing_git_frontiers(repository, activation)
);
