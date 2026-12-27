SELECT previous.id,previous.projected_step,ARRAY(
    SELECT later.id FROM crab_billing_payload_baselines later
    WHERE (later.repository,later.placement_generation,later.provider_namespace,later.prefix) =
          (previous.repository,previous.placement_generation,previous.provider_namespace,previous.prefix)
      AND later.ownership_epoch > previous.ownership_epoch
)
FROM crab_billing_payload_baselines previous
JOIN crab_billing_payload_baselines current
  ON (current.repository,current.placement_generation,current.provider_namespace,current.prefix) =
     (previous.repository,previous.placement_generation,previous.provider_namespace,previous.prefix)
 AND current.organization=$4 AND current.ownership_epoch=$5
 AND current.completed_at IS NOT NULL AND current.retirement_event IS NULL
WHERE previous.repository=$1 AND previous.placement_generation=$2 AND previous.organization=$3 AND previous.ownership_epoch=$6
