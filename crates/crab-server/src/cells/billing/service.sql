ALTER TABLE billing_import ADD COLUMN service_ready INTEGER NOT NULL DEFAULT 0;
ALTER TABLE billing_checkout ADD COLUMN paid_ms INTEGER;
ALTER TABLE billing_checkout ADD COLUMN activate_ms INTEGER;
ALTER TABLE billing_checkout ADD COLUMN activated INTEGER;
ALTER TABLE billing_checkout ADD COLUMN cancellation INTEGER;
ALTER TABLE billing_checkout ADD COLUMN expires INTEGER;
ALTER TABLE billing_checkout ADD COLUMN pending INTEGER NOT NULL DEFAULT 0;
CREATE INDEX billing_activation_due ON billing_checkout(activate_ms,organization)
    WHERE activated IS NULL AND paid_ms IS NOT NULL;
CREATE INDEX billing_service_pending ON billing_checkout(organization) WHERE pending=1;

CREATE TABLE billing_deployment (
    fingerprint TEXT PRIMARY KEY CHECK(length(fingerprint)=64),
    digest TEXT NOT NULL CHECK(length(digest)=64),
    approved_ms INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE billing_activation (
    organization BLOB PRIMARY KEY REFERENCES billing_checkout(organization),
    attempt BLOB NOT NULL UNIQUE CHECK(length(attempt)=16),
    actor BLOB NOT NULL CHECK(length(actor)=16),
    deployment TEXT NOT NULL REFERENCES billing_deployment(fingerprint),
    activated INTEGER NOT NULL CHECK(activated>0),
    scopes TEXT NOT NULL CHECK(json_type(scopes)='array')
) STRICT, WITHOUT ROWID;

ALTER TABLE billing_operations ADD COLUMN unresolved INTEGER NOT NULL DEFAULT 1;
UPDATE billing_operations SET unresolved=0
 WHERE (organization,period) IN (SELECT organization,period FROM billing_invoices);
CREATE INDEX billing_unresolved ON billing_operations(started) WHERE unresolved=1;
