SELECT b.id FROM crab_billing_payload_baselines b
WHERE b.repository=$1 AND b.placement_generation=$2 AND b.provider_namespace=$3 AND b.prefix=$4
  AND EXISTS (
      SELECT 1 FROM crab_billing_payload_baselines current
      WHERE current.repository=$1 AND current.placement_generation=$2 AND current.provider_namespace=$3 AND current.prefix=$4
        AND current.organization=$5 AND current.ownership_epoch=$6 AND current.retirement_event IS NULL
        AND current.completed_at IS NOT NULL AND current.projected_root_digest=$7 AND current.projected_sequence=$8
  )
