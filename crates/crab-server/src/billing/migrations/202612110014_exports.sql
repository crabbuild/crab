ALTER TABLE crab_billing_accounts ADD COLUMN export_ends_at bigint;
UPDATE crab_billing_accounts SET export_ends_at = cancellation_at + 2592000
    WHERE cancellation_at IS NOT NULL;
ALTER TABLE crab_billing_accounts ADD CONSTRAINT crab_billing_export_window
    CHECK ((cancellation_at IS NULL AND export_ends_at IS NULL)
        OR (cancellation_at IS NOT NULL AND export_ends_at IS NOT NULL
            AND cancellation_at < export_ends_at));

ALTER TABLE crab_billing_deliveries ADD COLUMN export boolean NOT NULL DEFAULT false;
UPDATE crab_billing_deliveries d SET export = true
    FROM crab_billing_accounts a
    WHERE d.organization = a.organization AND d.admitted_at >= a.cancellation_at;
