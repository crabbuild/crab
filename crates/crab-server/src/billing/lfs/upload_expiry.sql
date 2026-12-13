SELECT u.object_key, (EXTRACT(EPOCH FROM u.protected_at)*1000000)::bigint, EXISTS (
    SELECT 1 FROM crab_billing_payload_baselines b
    JOIN crab_billing_payload_intervals i ON i.baseline=b.id AND i.object_key=u.object_key
    WHERE b.repository=$1 AND b.placement_generation=$2 AND b.provider_namespace=$4 AND b.prefix=$5
) AS linked
FROM crab_billing_lfs_upload_protection u
WHERE u.repository=$1 AND u.placement_generation=$2
  AND u.protected_at <= statement_timestamp() - $3::bigint * interval '1 second'
  AND u.expiry_retry_at <= statement_timestamp()
  AND EXISTS (
      SELECT 1 FROM crab_billing_payload_baselines b
      WHERE b.repository=$1 AND b.placement_generation=$2 AND b.provider_namespace=$4 AND b.prefix=$5
        AND b.organization=$6 AND b.ownership_epoch=$7 AND b.retirement_event IS NULL
        AND b.completed_at IS NOT NULL AND b.projected_root_digest=$8 AND b.projected_sequence=$9
  )
ORDER BY u.protected_at,u.object_key
LIMIT 64;
