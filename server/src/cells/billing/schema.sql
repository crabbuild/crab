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

CREATE TABLE billing_import (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    merchant TEXT NOT NULL,
    active INTEGER,
    pending INTEGER,
    written INTEGER NOT NULL DEFAULT 0,
    manifest TEXT
) STRICT;

CREATE TABLE billing_ledger (
    generation INTEGER NOT NULL,
    ordinal INTEGER NOT NULL,
    relation TEXT NOT NULL,
    row_key TEXT NOT NULL,
    part INTEGER NOT NULL,
    payload TEXT NOT NULL,
    PRIMARY KEY (generation,relation,row_key,part),
    UNIQUE (generation,ordinal)
) STRICT, WITHOUT ROWID;

CREATE TABLE billing_events (
    event TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    stripe_object TEXT NOT NULL,
    created INTEGER NOT NULL,
    received_ms INTEGER NOT NULL,
    processed INTEGER NOT NULL CHECK (processed IN (0, 1))
) STRICT, WITHOUT ROWID;
CREATE INDEX billing_pending ON billing_events(received_ms) WHERE processed=0;

CREATE TABLE billing_seals (
    organization BLOB NOT NULL,
    period INTEGER NOT NULL,
    customer TEXT NOT NULL,
    evidence TEXT NOT NULL,
    usage TEXT NOT NULL,
    PRIMARY KEY (organization,period)
) STRICT, WITHOUT ROWID;

CREATE TABLE billing_operations (
    organization BLOB NOT NULL,
    period INTEGER NOT NULL,
    step TEXT NOT NULL,
    digest TEXT NOT NULL,
    started INTEGER NOT NULL,
    receipt TEXT,
    PRIMARY KEY (organization,period,step),
    FOREIGN KEY (organization,period) REFERENCES billing_seals(organization,period)
) STRICT, WITHOUT ROWID;

CREATE TABLE billing_invoices (
    organization BLOB NOT NULL,
    period INTEGER NOT NULL,
    invoice TEXT UNIQUE,
    total INTEGER NOT NULL,
    status TEXT NOT NULL,
    next_payment INTEGER,
    issue TEXT,
    issue_at INTEGER NOT NULL,
    PRIMARY KEY (organization,period)
) STRICT, WITHOUT ROWID;
