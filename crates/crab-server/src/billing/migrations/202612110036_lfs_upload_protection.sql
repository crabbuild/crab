CREATE TABLE crab_billing_lfs_upload_protection (
    repository uuid NOT NULL,
    placement_generation bigint NOT NULL CHECK (placement_generation > 0),
    object_key text NOT NULL,
    protected_at timestamptz NOT NULL,
    PRIMARY KEY (repository, placement_generation, object_key)
);

CREATE INDEX crab_billing_payload_interval_retirement
    ON crab_billing_payload_intervals (baseline, closed_sequence)
    WHERE closed_sequence IS NOT NULL;

-- Older sweeps covered Git objects only. Revisit jobs that closed an LFS
-- lifetime now that the worker can verify those payloads for reclamation.
UPDATE crab_billing_history_retirements AS j
SET reclaimed_at=NULL, reclaim_retry_at='-infinity'
WHERE j.reclaimed_at IS NOT NULL AND EXISTS (
    SELECT 1 FROM crab_billing_payload_baselines b
    JOIN crab_billing_payload_steps s ON s.baseline=b.id AND s.source='root'
      AND s.after_digest=j.retired_digest AND s.applied
    JOIN crab_billing_payload_intervals i ON (i.baseline,i.closed_sequence)=(b.id,s.step)
    JOIN crab_billing_payload_objects o
      ON (o.baseline,o.capture_sequence,o.object_key)=(i.baseline,i.opened_sequence,i.object_key)
    WHERE (b.repository,b.organization,b.ownership_epoch,b.placement_generation)=
          (j.repository,j.organization,j.ownership_epoch,j.placement_generation)
      AND o.family='lfs'
);
