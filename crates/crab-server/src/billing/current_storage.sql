WITH live AS (
    SELECT * FROM UNNEST($5::uuid[],$6::bigint[],$7::bigint[],$8::text[])
        AS live(repository,ownership_epoch,placement_generation,prefix)
), lifecycle AS (
    SELECT l.repository,l.ownership_epoch,l.event,l.action,
           COALESCE(t.committed_at_ms,l.recorded_at_ms) / 1000 AS seconds
    FROM crab_billing_repository_lifecycle l
    LEFT JOIN crab_billing_repository_transfers t USING (event,repository)
    WHERE l.organization=$1
), scopes AS (
    SELECT p.repository,p.ownership_epoch,p.placement_generation,p.provider_namespace,p.prefix,
           p.id AS payload,p.source_sequence,p.projected_step,p.projected_sequence,p.projected_root_digest,
           a.id AS asset,a.head_sequence,ap.sequence AS asset_sequence,
           GREATEST($2, entry.seconds, imported.published_at_ms / 1000,
                    floor(EXTRACT(epoch FROM inception.verified_at))::bigint) AS since,
           LEAST($3, exit.seconds) AS until,exit.event AS exit_event,
           CASE
             WHEN entry.action='restored' THEN restored.asset_baseline IS NOT NULL
             WHEN entry.action='transferred_in' THEN transferred.new_asset IS NOT NULL
             WHEN imported.payload_baseline IS NOT NULL THEN imported.published_at_ms IS NOT NULL
             WHEN inception.payload_baseline IS NOT NULL THEN p.source_sequence=0 AND a.head_sequence=0
             ELSE GREATEST(p.completed_at,a.completed_at)<=to_timestamp($2)
           END AS anchored,
           CASE WHEN exit.event IS NULL THEN p.retirement_event IS NULL AND a.retirement_event IS NULL
             ELSE p.retirement_event=exit.event AND a.retirement_event=exit.event
               AND (retired.event,retired.git_sequence,retired.root_digest,retired.asset_sequence) =
                   (exit.event,p.projected_sequence,p.projected_root_digest,ap.sequence)
               AND retired.asset_digest IS NOT DISTINCT FROM ap.digest
           END AS witnessed
    FROM crab_billing_payload_baselines p
    JOIN crab_billing_asset_baselines a
         USING (organization,repository,ownership_epoch,placement_generation,provider_namespace,prefix)
    JOIN crab_billing_asset_projections ap ON ap.baseline=a.id
    LEFT JOIN lifecycle entry ON entry.repository=p.repository AND entry.ownership_epoch=p.ownership_epoch
         AND entry.action IN ('restored','transferred_in')
    LEFT JOIN lifecycle exit ON exit.repository=p.repository AND exit.ownership_epoch=p.ownership_epoch
         AND exit.action IN ('deleted','transferred_out')
    LEFT JOIN crab_billing_repository_inceptions inception ON (inception.payload_baseline,inception.asset_baseline)=(p.id,a.id)
    LEFT JOIN crab_billing_repository_imports imported ON (imported.payload_baseline,imported.asset_baseline)=(p.id,a.id)
    LEFT JOIN crab_billing_restoration_captures restored ON (restored.payload_baseline,restored.asset_baseline)=(p.id,a.id)
    LEFT JOIN crab_billing_repository_transfers transferred ON (transferred.new_payload,transferred.new_asset,transferred.event)=(p.id,a.id,entry.event)
    LEFT JOIN crab_billing_repository_retirements retired ON (retired.payload_baseline,retired.asset_baseline)=(p.id,a.id)
    WHERE p.organization=$1 AND p.completed_at IS NOT NULL AND a.completed_at IS NOT NULL
      AND p.source_sequence IS NOT NULL AND p.projected_step IS NOT NULL
      AND (exit.seconds IS NULL OR exit.seconds>$2)
), covers_inventory AS (
    SELECT COALESCE((SELECT COALESCE(cursor::jsonb->'applied','null') FROM crab_billing_catalog_cursors WHERE organization=$1), 'null')=$9::text::jsonb
        AND NOT EXISTS (SELECT 1 FROM crab_billing_catalog_cursors WHERE organization=$1
            AND NULLIF(cursor::jsonb->'window','null') IS NOT NULL)
        AND NOT EXISTS (
            SELECT 1 FROM live WHERE NOT EXISTS (
                SELECT 1 FROM scopes s WHERE (s.repository,s.ownership_epoch,s.placement_generation,s.prefix) =
                    (live.repository,live.ownership_epoch,live.placement_generation,live.prefix) AND s.provider_namespace=$4
            )
        )
        AND NOT EXISTS (
            SELECT 1 FROM lifecycle l WHERE l.action IN ('deleted','transferred_out') AND l.seconds>$2
              AND NOT EXISTS (SELECT 1 FROM scopes s WHERE (s.repository,s.ownership_epoch)=(l.repository,l.ownership_epoch))
        )
        AND NOT EXISTS (
            SELECT 1 FROM scopes s WHERE s.anchored IS DISTINCT FROM true OR s.witnessed IS DISTINCT FROM true
              OR (s.exit_event IS NULL AND (
                NOT EXISTS (
                    SELECT 1 FROM live WHERE (s.repository,s.ownership_epoch,s.placement_generation,s.prefix) =
                        (live.repository,live.ownership_epoch,live.placement_generation,live.prefix) AND s.provider_namespace=$4
                )
                OR EXISTS (SELECT 1 FROM crab_billing_git_publications p
                    WHERE (p.repository,p.organization,p.ownership_epoch,p.placement_generation) =
                          (s.repository,$1,s.ownership_epoch,s.placement_generation) AND p.sequence>s.projected_sequence)
                OR EXISTS (SELECT 1 FROM crab_billing_asset_receipts r WHERE r.repository=s.repository AND r.sequence>s.asset_sequence)
                OR EXISTS (SELECT 1 FROM crab_billing_root_transitions r
                    WHERE (r.repository,r.organization,r.ownership_epoch,r.placement_generation,r.before_digest) =
                          (s.repository,$1,s.ownership_epoch,s.placement_generation,s.projected_root_digest)
                      AND r.provider_last_modified_ms IS NOT NULL AND r.superseded_at IS NULL)
              ))
        )
        AS complete
), intervals AS (
    SELECT s.provider_namespace,i.object_key,o.encoded_bytes,o.provider_version,o.provider_etag,
           CASE WHEN i.opened_sequence=s.source_sequence THEN s.since ELSE GREATEST(s.since,open.observed_at_ms / 1000) END AS starts,
           LEAST(s.until,close.observed_at_ms / 1000) AS ends,
           (i.opened_sequence=s.source_sequence OR open.observed_at_ms IS NOT NULL)
              AND (i.closed_sequence IS NULL OR i.closed_sequence>s.projected_step OR close.observed_at_ms IS NOT NULL)
              AND COALESCE(open.observed_at_ms<=close.observed_at_ms,true) AS valid
    FROM scopes s JOIN crab_billing_payload_intervals i ON i.baseline=s.payload AND i.opened_sequence<=s.projected_step
    JOIN crab_billing_payload_objects o ON (o.baseline,o.object_key,o.capture_sequence)=(i.baseline,i.object_key,i.opened_sequence)
    LEFT JOIN crab_billing_applied_payload_clocks open ON (open.baseline,open.step)=(i.baseline,i.opened_sequence)
          AND open.observed_at_ms>0
    LEFT JOIN crab_billing_applied_payload_clocks close ON (close.baseline,close.step)=(i.baseline,i.closed_sequence)
          AND close.step<=s.projected_step AND close.observed_at_ms>0
    WHERE s.since<s.until
    UNION ALL
    SELECT s.provider_namespace,i.object_key,o.encoded_bytes,o.provider_version,o.provider_etag,
           CASE WHEN i.opened_sequence=s.head_sequence THEN s.since ELSE GREATEST(s.since,open.observed_by_ms / 1000) END,
           LEAST(s.until,close.observed_by_ms / 1000),
           (i.opened_sequence=s.head_sequence OR open.sequence IS NOT NULL)
              AND (i.closed_sequence IS NULL OR i.closed_sequence>s.asset_sequence OR close.sequence IS NOT NULL)
              AND COALESCE(open.observed_by_ms<=close.observed_by_ms,true)
    FROM scopes s JOIN crab_billing_asset_intervals i ON i.baseline=s.asset AND i.opened_sequence<=s.asset_sequence
    JOIN crab_billing_asset_projected_objects o USING (baseline,object_key)
    LEFT JOIN crab_billing_asset_receipts open ON (open.repository,open.sequence)=(s.repository,i.opened_sequence)
    LEFT JOIN crab_billing_asset_receipts close ON (close.repository,close.sequence)=(s.repository,i.closed_sequence)
          AND close.sequence<=s.asset_sequence
    WHERE s.since<s.until
), objects AS (
    SELECT range_agg(int8range(starts,ends,'[)')) AS lifetime,MIN(encoded_bytes) AS bytes,
           MIN(encoded_bytes)=MAX(encoded_bytes) AND COUNT(DISTINCT COALESCE(NULLIF(NULLIF(provider_version,''),'null'),provider_etag))=1 AS consistent
    FROM intervals WHERE starts<ends GROUP BY provider_namespace,object_key
), total AS (
    SELECT COALESCE(SUM((upper(segment)-lower(segment))::numeric * bytes),0)::text AS quantity,
           COALESCE(BOOL_AND(consistent),true) AS consistent
    FROM objects CROSS JOIN LATERAL UNNEST(lifetime) AS segment
)
SELECT CASE WHEN covers_inventory.complete AND total.consistent AND NOT EXISTS (
    SELECT 1 FROM intervals WHERE NOT valid
) THEN total.quantity END
FROM covers_inventory CROSS JOIN total;
