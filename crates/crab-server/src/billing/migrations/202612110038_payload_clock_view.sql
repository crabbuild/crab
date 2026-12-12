CREATE VIEW crab_billing_applied_payload_clocks AS
SELECT s.baseline,s.step,s.evidence_digest,
       COALESCE(g.provider_last_modified_ms,r.provider_last_modified_ms) AS observed_at_ms,
       COALESCE(g.provider_etag,r.provider_etag) AS provider_etag,
       COALESCE(g.provider_version,r.provider_version) AS provider_version
FROM crab_billing_payload_steps s JOIN crab_billing_payload_baselines b ON b.id=s.baseline
LEFT JOIN crab_billing_git_publications p ON s.source='git' AND
    (p.organization,p.repository,p.ownership_epoch,p.placement_generation,p.sequence) =
    (b.organization,b.repository,b.ownership_epoch,b.placement_generation,s.native_sequence)
LEFT JOIN crab_billing_git_activations g ON (g.repository,g.sequence,g.activation) =
    (p.repository,p.sequence,s.evidence_digest)
LEFT JOIN crab_billing_root_transitions r ON s.source='root' AND
    (r.organization,r.repository,r.ownership_epoch,r.placement_generation,r.before_digest,r.after_digest) =
    (b.organization,b.repository,b.ownership_epoch,b.placement_generation,s.before_digest,s.after_digest)
    AND r.prepared_sequence=s.native_sequence AND r.observed_sequence=s.native_sequence
    AND r.superseded_at IS NULL AND s.evidence_digest=r.after_digest
WHERE s.applied;
