ALTER TABLE crab_billing_lfs_upload_protection
    ADD COLUMN expiry_retry_at timestamptz NOT NULL DEFAULT '-infinity';

CREATE INDEX crab_billing_lfs_upload_expiry_due
    ON crab_billing_lfs_upload_protection (repository, placement_generation, protected_at);
