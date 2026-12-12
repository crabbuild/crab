CREATE TABLE crab_billing_deployments (
    fingerprint text PRIMARY KEY CHECK (fingerprint ~ '^[0-9a-f]{64}$'),
    audit_digest text NOT NULL CHECK (audit_digest ~ '^[0-9a-f]{64}$'),
    approved_at timestamptz NOT NULL DEFAULT clock_timestamp()
);

ALTER TABLE crab_billing_accounts
    ADD COLUMN payment_ready_at timestamptz,
    ADD COLUMN activation_retry_after timestamptz NOT NULL DEFAULT clock_timestamp();

UPDATE crab_billing_accounts SET payment_ready_at = clock_timestamp() WHERE payment_ready;

CREATE INDEX crab_billing_activation_pending
    ON crab_billing_accounts (activation_retry_after, organization)
    WHERE payment_ready AND activated_at IS NULL;

CREATE TABLE crab_billing_activations (
    organization uuid PRIMARY KEY REFERENCES crab_billing_accounts(organization),
    setup_attempt uuid NOT NULL UNIQUE,
    authorizing_actor uuid NOT NULL,
    deployment text NOT NULL REFERENCES crab_billing_deployments(fingerprint),
    activated_at bigint NOT NULL CHECK (activated_at > 0),
    scopes jsonb NOT NULL CHECK (jsonb_typeof(scopes) = 'array')
);
