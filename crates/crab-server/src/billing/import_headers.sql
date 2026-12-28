WITH pairs AS (
  SELECT p AS g,a AS a
    FROM (SELECT * FROM crab_billing_payload_baselines WHERE source_sequence IS NOT NULL) p
    FULL JOIN crab_billing_asset_baselines a
      USING(repository,organization,ownership_epoch,placement_generation,provider_namespace,prefix)
)
SELECT json_build_object(
 'scope',json_build_object('repository',coalesce((g).repository,(a).repository),
 'organization',coalesce((g).organization,(a).organization),'generation',coalesce((g).placement_generation,(a).placement_generation),
 'epoch',coalesce((g).ownership_epoch,(a).ownership_epoch)),
 'provider',coalesce((g).provider_namespace,(a).provider_namespace),'prefix',coalesce((g).prefix,(a).prefix),
 'git',CASE WHEN (g).id IS NOT NULL THEN json_build_object('id',(g).id,'sequence',(g).source_sequence,
    'root',(g).root_digest,'size',octet_length((g).root_record),'view',(g).view_digest,'frontier',(g).frontier_digest,
    'etag',coalesce(i.root_etag,r.root_etag,t.root_etag),'version',coalesce(i.root_version,r.root_version,t.root_version),
    'next',(g).next_source,'completed',floor(extract(epoch FROM (g).completed_at)*1000)::bigint,
    'projected',CASE WHEN (g).projected_step IS NOT NULL THEN json_build_object('step',(g).projected_step,
        'sequence',(g).projected_sequence,'digest',(g).projected_root_digest) END) END,
 'asset',CASE WHEN (a).id IS NOT NULL THEN json_build_object('id',(a).id,'head',json_build_array((a).head_sequence,(a).head_digest),
    'cursor',(a).cursor,'completed',floor(extract(epoch FROM (a).completed_at)*1000)::bigint) END,
 'origin',CASE WHEN i.payload_baseline IS NOT NULL THEN json_build_object('Imported',i.published_at_ms)
    WHEN r.payload_baseline IS NOT NULL THEN json_build_object('Restored',r.deletion_event)
    WHEN t.event IS NOT NULL THEN json_build_object('Transferred',t.event)
    WHEN e.repository IS NOT NULL THEN json_build_object('Empty',floor(extract(epoch FROM e.verified_at)*1000)::bigint)
    ELSE to_json('Scan'::text) END,
 'retired',coalesce((g).retirement_event,(a).retirement_event),'sealed',w.event IS NOT NULL
)::text, (g).root_record
FROM pairs
LEFT JOIN crab_billing_repository_imports i ON i.payload_baseline=(g).id
LEFT JOIN crab_billing_restoration_captures r ON r.payload_baseline=(g).id
LEFT JOIN crab_billing_repository_transfers t ON t.new_payload=(g).id
LEFT JOIN crab_billing_repository_inceptions e ON e.payload_baseline=(g).id
LEFT JOIN crab_billing_repository_retirements w ON w.payload_baseline=(g).id
ORDER BY coalesce((g).repository,(a).repository),coalesce((g).ownership_epoch,(a).ownership_epoch)
