WITH outgoing AS MATERIALIZED (
    SELECT p.id, p.projected_sequence, p.projected_root_digest, p.provider_namespace, p.prefix,
           a.id AS asset, ap.sequence AS asset_head, ap.digest AS asset_digest
    FROM crab_billing_payload_baselines p
    JOIN crab_billing_asset_baselines a USING (organization,repository,ownership_epoch,placement_generation,provider_namespace,prefix)
    JOIN crab_billing_asset_projections ap ON ap.baseline=a.id
    WHERE p.id=$1 AND a.id=$2 AND p.projected_step=$5 AND ap.sequence=$6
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
), old_refs AS MATERIALIZED (
    SELECT ref_name,head_record FROM crab_billing_payload_replay_heads WHERE baseline=$1
    UNION ALL
    SELECT b.ref_name,b.head_record FROM crab_billing_payload_baseline_heads b WHERE b.baseline=$1
      AND NOT EXISTS (SELECT 1 FROM crab_billing_payload_replay_heads r
                      WHERE (r.baseline,r.ref_name)=(b.baseline,b.ref_name))
), new_refs AS MATERIALIZED (
    SELECT ref_name,head_record FROM crab_billing_payload_baseline_heads WHERE baseline=$3
), old_payloads AS MATERIALIZED (
    SELECT o.object_key,o.family,o.encoded_bytes,o.provider_etag,o.provider_version
    FROM crab_billing_payload_intervals i JOIN crab_billing_payload_objects o
      ON (i.baseline,i.opened_sequence,i.object_key)=(o.baseline,o.capture_sequence,o.object_key)
    WHERE i.baseline=$1 AND i.opened_sequence <= $5 AND (i.closed_sequence IS NULL OR i.closed_sequence > $5)
), new_payloads AS MATERIALIZED (
    SELECT object_key,family,encoded_bytes,provider_etag,provider_version
    FROM crab_billing_payload_objects JOIN incoming ON incoming.id=baseline AND incoming.source_sequence=capture_sequence
), old_assets AS MATERIALIZED (
    SELECT i.reference,o.object_key,o.sha256,o.encoded_bytes,o.provider_etag,o.provider_version
    FROM crab_billing_asset_intervals i JOIN crab_billing_asset_projected_objects o USING (baseline,object_key)
    WHERE i.baseline=$2 AND i.opened_sequence <= $6 AND (i.closed_sequence IS NULL OR i.closed_sequence > $6)
), new_assets AS MATERIALIZED (
    SELECT r.reference,o.object_key,o.sha256,o.encoded_bytes,o.provider_etag,o.provider_version
    FROM crab_billing_asset_baseline_references r JOIN crab_billing_asset_baseline_objects o USING (baseline,object_key)
    WHERE r.baseline=$4
)
SELECT EXISTS (
    SELECT 1 FROM outgoing CROSS JOIN incoming
    WHERE (outgoing.projected_sequence,outgoing.projected_root_digest,outgoing.provider_namespace,outgoing.prefix,outgoing.asset_head)
        = (incoming.source_sequence,incoming.root_digest,incoming.provider_namespace,incoming.prefix,incoming.asset_head)
    AND outgoing.asset_digest IS NOT DISTINCT FROM incoming.asset_digest
    AND NOT EXISTS (SELECT * FROM old_refs EXCEPT ALL SELECT * FROM new_refs)
    AND NOT EXISTS (SELECT * FROM new_refs EXCEPT ALL SELECT * FROM old_refs)
    AND NOT EXISTS (SELECT * FROM old_payloads EXCEPT ALL SELECT * FROM new_payloads)
    AND NOT EXISTS (SELECT * FROM new_payloads EXCEPT ALL SELECT * FROM old_payloads)
    AND NOT EXISTS (SELECT * FROM old_assets EXCEPT ALL SELECT * FROM new_assets)
    AND NOT EXISTS (SELECT * FROM new_assets EXCEPT ALL SELECT * FROM old_assets)
)
