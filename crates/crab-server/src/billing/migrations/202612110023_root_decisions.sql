ALTER TABLE crab_billing_root_transitions
    ADD COLUMN superseded_at timestamptz,
    ADD CHECK (superseded_at IS NULL OR provider_last_modified_ms IS NULL);

DROP INDEX crab_billing_root_transition_pending;
