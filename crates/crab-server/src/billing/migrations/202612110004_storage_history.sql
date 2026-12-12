ALTER TABLE crab_billing_native_storage ADD COLUMN period_start bigint;

UPDATE crab_billing_native_storage SET period_start = EXTRACT(EPOCH FROM (
    date_trunc('month', to_timestamp(observed_at) AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'
))::bigint;

ALTER TABLE crab_billing_native_storage
    ALTER COLUMN period_start SET NOT NULL,
    DROP CONSTRAINT crab_billing_native_storage_pkey,
    ADD PRIMARY KEY (organization, period_start, repository, ownership_epoch, placement_generation);

DROP INDEX crab_billing_delivery_period;
