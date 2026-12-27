SELECT u.object_key, u.protected_us, EXISTS (
    SELECT 1 FROM crab_billing_payload_baselines b
    JOIN crab_billing_payload_intervals i ON i.baseline=b.id AND i.object_key=u.object_key
    WHERE b.repository=$1 AND b.placement_generation=$2 AND b.provider_namespace=$4 AND b.prefix=$5
) AS linked
FROM unnest($3::text[],$10::bigint[]) AS u(object_key,protected_us)
WHERE EXISTS (
      SELECT 1 FROM crab_billing_payload_baselines b
      WHERE b.repository=$1 AND b.placement_generation=$2 AND b.provider_namespace=$4 AND b.prefix=$5
        AND b.organization=$6 AND b.ownership_epoch=$7 AND b.retirement_event IS NULL
        AND b.completed_at IS NOT NULL AND b.projected_root_digest=$8 AND b.projected_sequence=$9
  )
ORDER BY u.protected_us,u.object_key
LIMIT 64;
