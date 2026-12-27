CREATE TABLE agent_session_identity (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    name TEXT NOT NULL,
    app_revision INTEGER NOT NULL DEFAULT 1
) STRICT;
CREATE TABLE agent_session_receipts (
    request_id BLOB PRIMARY KEY CHECK(length(request_id) = 16),
    digest BLOB NOT NULL CHECK(length(digest) = 32),
    expires_at_ms INTEGER NOT NULL,
    reply BLOB NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX agent_session_expiry ON agent_session_receipts(expires_at_ms);
