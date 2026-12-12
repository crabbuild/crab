ALTER TABLE crab_billing_invoice_operations
    ADD COLUMN stripe_invoice_item text CHECK (stripe_invoice_item IS NULL OR (
        step IN ('line-team', 'line-storage', 'line-downloads')
        AND stripe_invoice_item ~ '^ii_[a-zA-Z0-9_]+$'
    ));
