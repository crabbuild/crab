CREATE TABLE billing_multipart (
    upload BLOB PRIMARY KEY,
    organization BLOB NOT NULL REFERENCES billing_payers(organization),
    repository BLOB NOT NULL,
    initiated INTEGER NOT NULL CHECK (initiated>=0),
    closing INTEGER NOT NULL DEFAULT 0 CHECK (closing IN (0,1))
) STRICT, WITHOUT ROWID;
CREATE INDEX billing_orphans ON billing_multipart(initiated);

ALTER TABLE billing_uploads ADD COLUMN multipart BLOB REFERENCES billing_multipart(upload) ON DELETE CASCADE;
ALTER TABLE billing_uploads ADD COLUMN part_key TEXT;
ALTER TABLE billing_uploads ADD COLUMN stored INTEGER NOT NULL DEFAULT 0 CHECK (stored=0 OR (stored=1 AND multipart IS NOT NULL));
CREATE INDEX billing_parts ON billing_uploads(multipart,part_key) WHERE multipart IS NOT NULL;
CREATE UNIQUE INDEX billing_attempts ON billing_uploads(attempt);

CREATE TABLE billing_recoveries (
    attempt BLOB PRIMARY KEY,
    organization BLOB NOT NULL REFERENCES billing_payers(organization),
    repository BLOB NOT NULL,
    worker BLOB NOT NULL,
    reserved_bytes INTEGER NOT NULL,
    multipart BLOB,
    part_key TEXT,
    started_at_ms INTEGER NOT NULL,
    audit_digest TEXT NOT NULL,
    recovered_at_ms INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
