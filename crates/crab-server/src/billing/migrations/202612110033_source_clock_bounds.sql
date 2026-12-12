-- A recorded transition was already visible when its durable receipt entered
-- PostgreSQL. On upgrade, the migration time is a valid upper bound on old rows.
ALTER TABLE crab_billing_asset_receipts
    ADD COLUMN observed_by_ms bigint NOT NULL
        DEFAULT (floor(EXTRACT(epoch FROM statement_timestamp()) * 1000)::bigint)
        CHECK (observed_by_ms > 0);

ALTER TABLE crab_billing_repository_lifecycle
    ADD COLUMN observed_by_ms bigint NOT NULL
        DEFAULT (floor(EXTRACT(epoch FROM statement_timestamp()) * 1000)::bigint)
        CHECK (observed_by_ms > 0);

CREATE INDEX crab_billing_transfer_clock_observations
    ON crab_billing_repository_lifecycle (repository, event)
    WHERE action IN ('transferred_out', 'transferred_in');
