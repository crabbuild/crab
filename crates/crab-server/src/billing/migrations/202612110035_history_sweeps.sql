ALTER TABLE crab_billing_history_retirements
    ADD COLUMN reclamation jsonb,
    ADD COLUMN sweep_finished_at timestamptz,
    ADD COLUMN reclaim_retry_at timestamptz NOT NULL DEFAULT '-infinity',
    ADD COLUMN reclaimed_at timestamptz,
    ADD CHECK (reclamation IS NULL OR (captures_pruned_at IS NOT NULL AND reclaimed_at IS NULL)),
    ADD CHECK (sweep_finished_at IS NULL OR reclamation IS NOT NULL),
    ADD CHECK (reclaimed_at IS NULL OR captures_pruned_at IS NOT NULL);

CREATE UNIQUE INDEX crab_billing_one_history_sweep
    ON crab_billing_history_retirements (repository) WHERE reclamation IS NOT NULL;

CREATE INDEX crab_billing_history_sweeps_due
    ON crab_billing_history_retirements (repository, placement_generation, captures_pruned_at)
    WHERE captures_pruned_at IS NOT NULL AND reclaimed_at IS NULL;
