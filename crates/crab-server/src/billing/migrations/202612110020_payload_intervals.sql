ALTER TABLE crab_billing_payload_baselines
    ADD COLUMN projected_sequence bigint CHECK (projected_sequence IS NULL OR (
        source_sequence IS NOT NULL AND projected_sequence >= source_sequence AND completed_at IS NOT NULL
    ));

ALTER TABLE crab_billing_payload_baseline_objects RENAME TO crab_billing_payload_objects;
ALTER TABLE crab_billing_payload_objects
    ADD COLUMN capture_sequence bigint NOT NULL DEFAULT 0 CHECK (capture_sequence >= 0),
    DROP CONSTRAINT crab_billing_payload_baseline_objects_pkey;
UPDATE crab_billing_payload_objects AS object SET capture_sequence = baseline.source_sequence
    FROM crab_billing_payload_baselines AS baseline
    WHERE baseline.id = object.baseline AND baseline.source_sequence IS NOT NULL;
ALTER TABLE crab_billing_payload_objects
    ALTER COLUMN capture_sequence DROP DEFAULT,
    ADD PRIMARY KEY (baseline, capture_sequence, object_key);

CREATE TABLE crab_billing_payload_intervals (
    baseline uuid NOT NULL,
    object_key text NOT NULL,
    opened_sequence bigint NOT NULL,
    closed_sequence bigint CHECK (closed_sequence > opened_sequence),
    PRIMARY KEY (baseline, object_key, opened_sequence),
    FOREIGN KEY (baseline, opened_sequence, object_key)
        REFERENCES crab_billing_payload_objects(baseline, capture_sequence, object_key) ON DELETE CASCADE
);
CREATE UNIQUE INDEX crab_billing_open_payload_interval
    ON crab_billing_payload_intervals (baseline, object_key) WHERE closed_sequence IS NULL;

CREATE TABLE crab_billing_payload_replay_heads (
    baseline uuid NOT NULL REFERENCES crab_billing_payload_baselines(id) ON DELETE CASCADE,
    ref_name text NOT NULL,
    head_record bytea NOT NULL CHECK (octet_length(head_record) > 0),
    PRIMARY KEY (baseline, ref_name)
);
