ALTER TABLE crab_billing_payload_baselines
    ADD COLUMN projected_step bigint CHECK (projected_step >= projected_sequence),
    ADD COLUMN projected_root_digest text CHECK (projected_root_digest ~ '^[0-9a-f]{64}$');

UPDATE crab_billing_payload_baselines
    SET projected_step = projected_sequence, projected_root_digest = root_digest
    WHERE projected_sequence IS NOT NULL;

ALTER TABLE crab_billing_payload_baselines
    ADD CHECK ((projected_sequence IS NULL) = (projected_step IS NULL)),
    ADD CHECK ((projected_sequence IS NULL) = (projected_root_digest IS NULL));

-- Earlier interrupted scans did not identify the publication their provisional
-- rows belonged to. Rebuild those rows from the durable producer evidence.
DELETE FROM crab_billing_payload_objects AS object
USING crab_billing_payload_baselines AS baseline
WHERE object.baseline = baseline.id AND object.capture_sequence > baseline.projected_step;

CREATE TABLE crab_billing_payload_steps (
    baseline uuid NOT NULL REFERENCES crab_billing_payload_baselines(id) ON DELETE CASCADE,
    step bigint NOT NULL CHECK (step > 0),
    source text NOT NULL CHECK (source IN ('git', 'root')),
    native_sequence bigint NOT NULL CHECK (native_sequence >= 0),
    before_digest text NOT NULL CHECK (before_digest ~ '^[0-9a-f]{64}$'),
    after_digest text NOT NULL CHECK (after_digest ~ '^[0-9a-f]{64}$'),
    evidence_digest text NOT NULL CHECK (evidence_digest ~ '^[0-9a-f]{64}$'),
    applied boolean NOT NULL DEFAULT false,
    CHECK ((source = 'git') = (before_digest = after_digest)),
    PRIMARY KEY (baseline, step)
);

CREATE INDEX crab_billing_confirmed_root_predecessor
    ON crab_billing_root_transitions (repository, ownership_epoch, placement_generation, before_digest)
    WHERE provider_last_modified_ms IS NOT NULL;
