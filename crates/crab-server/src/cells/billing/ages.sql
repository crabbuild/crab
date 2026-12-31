WITH RECURSIVE months(organization,activated,cancellation,start_at,end_at) AS (
    SELECT organization,activated,cancellation,
           unixepoch(activated,'unixepoch','start of month'),
           unixepoch(activated,'unixepoch','start of month','+1 month')
    FROM billing_checkout WHERE ready=1 AND activated IS NOT NULL
    UNION ALL
    SELECT organization,activated,cancellation,end_at,
           unixepoch(end_at,'unixepoch','+1 month')
    FROM months WHERE end_at<min(?1,coalesce(cancellation,?1))
), kinds(source) AS (VALUES ('delivery'),('retention'))
SELECT coalesce(?1-min(end_at) FILTER (WHERE source='delivery'),0),
       coalesce(?1-min(end_at) FILTER (WHERE source='retention'),0)
FROM months m CROSS JOIN kinds k
WHERE end_at<=?1 AND max(start_at,activated)<min(end_at,coalesce(cancellation,end_at))
AND NOT EXISTS (
    SELECT 1 FROM billing_sources s
    WHERE s.organization=m.organization AND s.period_start=m.start_at AND s.source=k.source
      AND s.quarantined=0 AND s.measured_through=m.end_at
      AND s.active_start=max(m.start_at,m.activated)
      AND s.active_end=min(m.end_at,coalesce(m.cancellation,m.end_at))
)
