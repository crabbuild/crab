CREATE TABLE billing_identity (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    format INTEGER NOT NULL CHECK (format = 1),
    app_revision INTEGER NOT NULL DEFAULT 0 CHECK (app_revision BETWEEN 0 AND 9007199254740991)
) STRICT;

CREATE TABLE billing_payers (
    organization BLOB PRIMARY KEY CHECK (length(organization) = 16),
    bytes_per_second INTEGER CHECK (bytes_per_second > 0),
    epoch_second INTEGER NOT NULL DEFAULT 0 CHECK (epoch_second >= 0),
    reserved_bytes INTEGER NOT NULL DEFAULT 0 CHECK (reserved_bytes >= 0),
    max_concurrent INTEGER CHECK (max_concurrent > 0),
    staging_bytes INTEGER CHECK (staging_bytes > 0),
    CHECK ((max_concurrent IS NULL) = (staging_bytes IS NULL))
) STRICT, WITHOUT ROWID;

CREATE TABLE billing_uploads (
    organization BLOB NOT NULL REFERENCES billing_payers(organization),
    attempt BLOB NOT NULL CHECK (length(attempt) = 16),
    repository BLOB NOT NULL CHECK (length(repository) = 16),
    worker BLOB NOT NULL CHECK (length(worker) = 16),
    started_at_ms INTEGER NOT NULL,
    reserved_bytes INTEGER NOT NULL CHECK (reserved_bytes >= 0),
    PRIMARY KEY(organization,attempt)
) STRICT, WITHOUT ROWID;

CREATE TABLE billing_command_receipts (
    request_id BLOB PRIMARY KEY CHECK (length(request_id) = 16),
    digest BLOB NOT NULL CHECK (length(digest) = 32),
    expires_at_ms INTEGER NOT NULL,
    reply BLOB NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX billing_command_receipts_expiry ON billing_command_receipts(expires_at_ms);
