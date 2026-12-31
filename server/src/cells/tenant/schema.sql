CREATE TABLE tenant_identity (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    id BLOB NOT NULL CHECK (length(id) = 16),
    format INTEGER NOT NULL CHECK (format = 1),
    app_revision INTEGER NOT NULL DEFAULT 0 CHECK (app_revision BETWEEN 0 AND 9007199254740991)
) STRICT;
CREATE TABLE tenant_accounts (
    actor BLOB PRIMARY KEY CHECK (length(actor) = 16),
    active INTEGER NOT NULL CHECK (active IN (0, 1)),
    administrator INTEGER NOT NULL CHECK (administrator IN (0, 1)),
    version INTEGER NOT NULL CHECK (version BETWEEN 1 AND 9007199254740991),
    incarnation INTEGER NOT NULL CHECK (incarnation BETWEEN 1 AND 9007199254740991)
) STRICT, WITHOUT ROWID;
CREATE INDEX tenant_active_administrators ON tenant_accounts(administrator, active);
CREATE TABLE tenant_command_receipts (
    request_id BLOB PRIMARY KEY CHECK (length(request_id) = 16),
    digest BLOB NOT NULL CHECK (length(digest) = 32),
    expires_at_ms INTEGER NOT NULL,
    reply BLOB NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX tenant_command_receipts_expiry ON tenant_command_receipts(expires_at_ms);
