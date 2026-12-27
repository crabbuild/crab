WITH outgoing AS MATERIALIZED (
    SELECT p.id, p.projected_sequence, p.projected_root_digest, p.provider_namespace, p.prefix,
           a.id AS asset, $6::bigint AS asset_head, $9::text AS asset_digest
    FROM crab_billing_payload_baselines p
    JOIN crab_billing_asset_baselines a USING (organization,repository,ownership_epoch,placement_generation,provider_namespace,prefix)
    WHERE p.id=$1 AND a.id=$2 AND p.projected_step=$5
), incoming AS MATERIALIZED (
    SELECT p.id, p.source_sequence, p.root_digest, p.provider_namespace, p.prefix,
           a.id AS asset, a.head_sequence AS asset_head, a.head_digest AS asset_digest
    FROM crab_billing_payload_baselines p
    JOIN crab_billing_asset_baselines a USING (organization,repository,ownership_epoch,placement_generation,provider_namespace,prefix)
    WHERE p.id=$3 AND a.id=$4 AND (
        LEAST(p.completed_at,a.completed_at) >= to_timestamp($7::bigint / 1000.0)
        OR EXISTS (SELECT 1 FROM crab_billing_restoration_captures capture
                   WHERE (capture.payload_baseline,capture.asset_baseline,capture.deletion_event)=($3,$4,$8))
    )
)
SELECT EXISTS (
    SELECT 1 FROM outgoing CROSS JOIN incoming
    WHERE (outgoing.projected_sequence,outgoing.projected_root_digest,outgoing.provider_namespace,outgoing.prefix,outgoing.asset_head)
        = (incoming.source_sequence,incoming.root_digest,incoming.provider_namespace,incoming.prefix,incoming.asset_head)
    AND outgoing.asset_digest IS NOT DISTINCT FROM incoming.asset_digest
)
