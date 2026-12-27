SELECT previous.id,previous.projected_step,retire.retired_digest,ARRAY(
    SELECT later.id FROM crab_billing_payload_baselines later
    WHERE (later.repository,later.placement_generation,later.provider_namespace,later.prefix) =
          (previous.repository,previous.placement_generation,previous.provider_namespace,previous.prefix)
      AND later.ownership_epoch > previous.ownership_epoch
)
FROM crab_billing_history_retirements retire
JOIN crab_billing_payload_baselines previous
  ON (previous.repository,previous.organization,previous.ownership_epoch,previous.placement_generation) =
     (retire.repository,retire.organization,retire.ownership_epoch,retire.placement_generation)
JOIN crab_billing_payload_baselines current
  ON (current.repository,current.placement_generation,current.provider_namespace,current.prefix) =
     (previous.repository,previous.placement_generation,previous.provider_namespace,previous.prefix)
 AND current.organization=$4 AND current.ownership_epoch=$5
 AND current.completed_at IS NOT NULL AND current.retirement_event IS NULL
WHERE retire.repository=$1 AND retire.placement_generation=$2 AND retire.before_digest=$3
