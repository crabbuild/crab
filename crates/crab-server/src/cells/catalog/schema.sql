CREATE TABLE catalog_command_receipts (
    request_id BLOB PRIMARY KEY,
    digest BLOB NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    reply BLOB NOT NULL
) STRICT, WITHOUT ROWID;

CREATE INDEX catalog_command_receipts_expiry
ON catalog_command_receipts(expires_at_ms);
