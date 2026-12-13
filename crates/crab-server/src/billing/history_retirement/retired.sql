SELECT item.family, item.object_key, item.encoded_bytes, item.provider_etag, item.provider_version,
       item.provider_last_modified_ms,
       EXISTS (SELECT 1 FROM crab_billing_lfs_upload_protection upload
               WHERE (upload.repository,upload.placement_generation,upload.object_key) =
                     (retire.repository,retire.placement_generation,item.object_key)
                 AND upload.protected_at > statement_timestamp() - $6::bigint * interval '1 second')
FROM crab_billing_history_retirements retire
JOIN crab_billing_payload_baselines previous
  ON (previous.repository,previous.organization,previous.ownership_epoch,previous.placement_generation) =
     (retire.repository,retire.organization,retire.ownership_epoch,retire.placement_generation)
JOIN crab_billing_payload_baselines current
  ON (current.repository,current.placement_generation,current.provider_namespace,current.prefix) =
     (previous.repository,previous.placement_generation,previous.provider_namespace,previous.prefix)
 AND current.organization=$4 AND current.ownership_epoch=$5
 AND current.completed_at IS NOT NULL AND current.retirement_event IS NULL
JOIN crab_billing_payload_steps step ON step.baseline=previous.id
 AND step.source='root' AND step.after_digest=retire.retired_digest AND step.applied
JOIN crab_billing_payload_intervals lifetime
  ON (lifetime.baseline,lifetime.closed_sequence) = (previous.id,step.step)
JOIN crab_billing_payload_objects item
  ON (item.baseline,item.capture_sequence,item.object_key) =
     (lifetime.baseline,lifetime.opened_sequence,lifetime.object_key)
WHERE retire.repository=$1 AND retire.placement_generation=$2 AND retire.before_digest=$3
  AND (item.family='lfs' OR (item.family='xet' AND EXISTS (
      SELECT 1 FROM crab_billing_storage_claims claim
      WHERE (claim.organization,claim.repository,claim.placement_generation,claim.object_key) =
            ($4,$1,$2,item.object_key) AND claim.encoded_bytes=item.encoded_bytes
  )))
  AND NOT EXISTS (
      SELECT 1 FROM crab_billing_payload_baselines later
      JOIN crab_billing_payload_intervals retained
        ON retained.baseline=later.id AND retained.object_key=item.object_key
      WHERE (later.repository,later.placement_generation,later.provider_namespace,later.prefix) =
            (previous.repository,previous.placement_generation,previous.provider_namespace,previous.prefix)
        AND ((later.id=previous.id AND retained.opened_sequence > step.step)
             OR later.ownership_epoch > previous.ownership_epoch)
  )
ORDER BY item.object_key
