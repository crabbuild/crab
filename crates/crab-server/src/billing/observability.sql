WITH clock AS (
    SELECT statement_timestamp() AS sampled_at,
           date_trunc('month', statement_timestamp() AT TIME ZONE 'UTC') AS current_month
), service_months AS (
    SELECT a.organization, a.activated_at, a.cancellation_at,
           extract(epoch FROM (month.start AT TIME ZONE 'UTC'))::bigint AS start_at,
           extract(epoch FROM ((month.start + interval '1 month') AT TIME ZONE 'UTC'))::bigint AS end_at
    FROM crab_billing_accounts a CROSS JOIN clock
    CROSS JOIN LATERAL generate_series(
        date_trunc('month', to_timestamp(a.activated_at) AT TIME ZONE 'UTC'),
        LEAST(clock.current_month - interval '1 month',
              date_trunc('month', to_timestamp(a.cancellation_at) AT TIME ZONE 'UTC')),
        interval '1 month'
    ) AS month(start)
    WHERE a.payment_ready AND a.activated_at IS NOT NULL
), outstanding AS (
    SELECT min(m.end_at) FILTER (WHERE kind.source = 'delivery') AS delivery_cutoff,
           min(m.end_at) FILTER (WHERE kind.source = 'retention') AS retention_cutoff
    FROM service_months m
    CROSS JOIN (VALUES ('delivery'), ('retention')) AS kind(source)
    WHERE GREATEST(m.start_at, m.activated_at) < LEAST(m.end_at, m.cancellation_at)
      AND NOT EXISTS (
        SELECT 1 FROM crab_billing_period_sources s
        WHERE (s.organization, s.period_start, s.source) = (m.organization, m.start_at, kind.source)
          AND s.quarantined_at IS NULL AND s.measured_through = m.end_at
          AND s.active_start = GREATEST(m.start_at, m.activated_at)
          AND s.active_end = LEAST(m.end_at, m.cancellation_at)
      )
), oldest_delivery AS (
    SELECT LEAST(
        (SELECT min(checkpointed_at) FROM crab_billing_deliveries
         WHERE NOT terminal AND NOT incomplete AND NOT export),
        (SELECT min(checkpointed_at) FROM crab_billing_deliveries
         WHERE incomplete AND NOT export)
    ) AS checkpointed_at
), oldest_invoice AS (
    SELECT min(LEAST(to_timestamp(p.legacy_stripe_started_at), j.started_at)) AS started_at
    FROM crab_billing_periods p
    LEFT JOIN LATERAL (
        SELECT min(o.started_at) AS started_at
        FROM crab_billing_invoice_operations o
        WHERE (o.organization, o.period_start) = (p.organization, p.period_start)
    ) j ON true
    WHERE p.invoice_status IS NULL
)
SELECT floor(extract(epoch FROM clock.sampled_at))::bigint,
       GREATEST(0, floor(extract(epoch FROM clock.sampled_at))::bigint - outstanding.delivery_cutoff),
       GREATEST(0, floor(extract(epoch FROM clock.sampled_at))::bigint - outstanding.retention_cutoff),
       CASE WHEN oldest_delivery.checkpointed_at < clock.sampled_at - $1::bigint * interval '1 second'
            THEN floor(extract(epoch FROM clock.sampled_at - oldest_delivery.checkpointed_at))::bigint
            ELSE 0 END,
       GREATEST(0, floor(extract(epoch FROM clock.sampled_at - (
           SELECT min(received_at) FROM crab_billing_webhooks WHERE NOT processed
       )))::bigint),
       GREATEST(0, floor(extract(epoch FROM clock.sampled_at - oldest_invoice.started_at))::bigint)
FROM clock CROSS JOIN outstanding CROSS JOIN oldest_delivery CROSS JOIN oldest_invoice
