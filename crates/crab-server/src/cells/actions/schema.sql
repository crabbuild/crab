CREATE TABLE action_run_identity (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    name TEXT NOT NULL,
    app_revision INTEGER NOT NULL DEFAULT 1
) STRICT;
CREATE TABLE action_run_receipts (
    request_id BLOB PRIMARY KEY CHECK(length(request_id) = 16),
    digest BLOB NOT NULL CHECK(length(digest) = 32),
    expires_at_ms INTEGER NOT NULL,
    reply BLOB NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX action_run_expiry ON action_run_receipts(expires_at_ms);
