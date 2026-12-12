ALTER TABLE crab_billing_payload_baselines
    ADD COLUMN source_sequence bigint CHECK (source_sequence >= 0),
    ADD COLUMN root_record bytea CHECK (octet_length(root_record) BETWEEN 1 AND 8388608),
    ADD COLUMN frontier_digest text CHECK (frontier_digest ~ '^[0-9a-f]{64}$'),
    ADD CHECK ((source_sequence IS NULL) = (root_record IS NULL)),
    ADD CHECK ((source_sequence IS NULL) = (frontier_digest IS NULL)),
    DROP CONSTRAINT crab_billing_payload_baseline_repository_ownership_epoch_pl_key;

DROP INDEX crab_billing_active_payload_baseline;
CREATE UNIQUE INDEX crab_billing_active_payload_baseline
    ON crab_billing_payload_baselines (repository)
    WHERE retirement_event IS NULL AND source_sequence IS NOT NULL;

CREATE UNIQUE INDEX crab_billing_anchored_payload_scope
    ON crab_billing_payload_baselines (repository, ownership_epoch, placement_generation)
    WHERE source_sequence IS NOT NULL;

CREATE TABLE crab_billing_payload_baseline_heads (
    baseline uuid NOT NULL REFERENCES crab_billing_payload_baselines(id) ON DELETE CASCADE,
    ref_name text NOT NULL,
    head_record bytea NOT NULL CHECK (octet_length(head_record) > 0),
    PRIMARY KEY (baseline, ref_name)
);
