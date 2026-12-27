WITH live AS (
    SELECT * FROM UNNEST($5::uuid[],$6::bigint[],$7::bigint[],$8::text[])
        AS live(repository,ownership_epoch,placement_generation,prefix)
), lifecycle AS (
    SELECT l.repository,l.ownership_epoch,l.event,l.action,
           COALESCE(l.committed_ms,l.recorded_at_ms) / 1000 AS seconds
    FROM jsonb_to_recordset($10::text::jsonb) AS l(
        repository uuid,ownership_epoch bigint,event uuid,action text,recorded_at_ms bigint,committed_ms bigint
    )
), snapshots AS MATERIALIZED (
    SELECT * FROM jsonb_to_recordset($11::text::jsonb) AS cut(
        payload uuid,step bigint,asset uuid,sequence bigint,digest text,pending boolean
    )
), scopes AS (
    SELECT p.repository,p.ownership_epoch,p.placement_generation,p.provider_namespace,p.prefix,
           p.id AS payload,ap.pending,p.source_sequence,p.projected_step,p.projected_sequence,p.projected_root_digest,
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
    JOIN snapshots ap ON (ap.asset,ap.payload,ap.step)=(a.id,p.id,p.projected_step)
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
    SELECT COALESCE((SELECT cursor FROM crab_billing_catalog_cursors WHERE organization=$1),'{}')=$9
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
                OR s.pending
              ))
        )
        AS complete
)
SELECT complete,s.payload,s.since,s.until
FROM covers_inventory LEFT JOIN scopes s ON complete AND s.since<s.until
