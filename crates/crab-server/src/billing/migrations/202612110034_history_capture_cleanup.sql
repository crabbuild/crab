ALTER TABLE crab_billing_history_retirements
    ADD COLUMN captures_pruned_at timestamptz,
    ADD CHECK (captures_pruned_at IS NULL OR state = 'applied');

CREATE INDEX crab_billing_history_captures_pending
    ON crab_billing_history_retirements (repository, placement_generation, created_at, before_digest)
    WHERE state = 'applied' AND captures_pruned_at IS NULL;
