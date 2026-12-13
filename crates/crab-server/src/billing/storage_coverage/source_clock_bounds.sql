WITH scopes AS MATERIALIZED (
    SELECT scope.*
    FROM jsonb_to_recordset(($2::text::jsonb)->'scopes') AS scope(
        repository uuid, ownership_epoch bigint, placement_generation bigint,
        payload_baseline uuid, asset_baseline uuid, asset_clocks jsonb,
        retirement jsonb, restoration jsonb, transfer jsonb, import_committed_at_ms bigint
    )
), catalog_cuts AS (
    SELECT scope.repository, scope.ownership_epoch, cut.event, cut.committed_at_ms, offered.actions
    FROM scopes scope
    CROSS JOIN LATERAL (
        VALUES (scope.retirement, ARRAY['deleted','transferred_out']),
               (scope.restoration, ARRAY['restored']),
               (scope.transfer, ARRAY['transferred_in'])
    ) AS offered(evidence, actions)
    CROSS JOIN LATERAL jsonb_to_record(COALESCE(offered.evidence,'{}'::jsonb)) AS cut(
        event uuid, committed_at_ms bigint
    )
    WHERE offered.evidence IS NOT NULL
)
SELECT NOT EXISTS (
    SELECT 1 FROM scopes scope
    CROSS JOIN LATERAL jsonb_to_recordset(scope.asset_clocks) AS clock(
        sequence bigint, receipt_digest text, committed_at_ms bigint
    )
    WHERE NOT EXISTS (
        SELECT 1 FROM crab_billing_asset_receipts receipt
        WHERE (receipt.repository,receipt.sequence,receipt.digest) =
                  (scope.repository,clock.sequence,clock.receipt_digest)
          AND clock.committed_at_ms BETWEEN (receipt.receipt->>'recorded_at_ms')::bigint AND receipt.observed_by_ms
    )
) AND NOT EXISTS (
    SELECT 1 FROM catalog_cuts cut
    WHERE NOT EXISTS (
        SELECT 1 FROM crab_billing_repository_lifecycle lifecycle
        WHERE (lifecycle.organization,lifecycle.repository,lifecycle.ownership_epoch,lifecycle.event) =
                  ($1,cut.repository,cut.ownership_epoch,cut.event)
          AND lifecycle.action = ANY(cut.actions)
          AND cut.committed_at_ms BETWEEN lifecycle.recorded_at_ms AND lifecycle.observed_by_ms
          AND NOT EXISTS (
              SELECT 1 FROM crab_billing_repository_lifecycle other
              WHERE (other.repository,other.event) = (lifecycle.repository,lifecycle.event)
                AND other.action IN ('transferred_out','transferred_in')
                AND cut.committed_at_ms > other.observed_by_ms
          )
          AND NOT EXISTS (
              SELECT 1 FROM crab_billing_repository_transfers transfer
              WHERE (transfer.repository,transfer.event) = (lifecycle.repository,lifecycle.event)
                AND transfer.committed_at_ms <> cut.committed_at_ms
          )
    )
) AND NOT EXISTS (
    SELECT 1 FROM scopes scope
    WHERE scope.import_committed_at_ms IS NOT NULL AND NOT EXISTS (
        SELECT 1 FROM crab_billing_repository_imports imported
        JOIN crab_billing_payload_baselines payload ON payload.id=imported.payload_baseline
        WHERE (payload.organization,payload.repository,payload.ownership_epoch,payload.placement_generation,payload.id,imported.asset_baseline) =
                  ($1,scope.repository,scope.ownership_epoch,scope.placement_generation,scope.payload_baseline,scope.asset_baseline)
          AND scope.import_committed_at_ms BETWEEN imported.published_at_ms
              AND floor(EXTRACT(epoch FROM payload.completed_at)*1000)::bigint
    )
)
