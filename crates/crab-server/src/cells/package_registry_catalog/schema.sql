CREATE TABLE package_registry_catalog_identity (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    format INTEGER NOT NULL CHECK (format = 1),
    app_revision INTEGER NOT NULL DEFAULT 0 CHECK (app_revision BETWEEN 0 AND 9007199254740991)
) STRICT;

CREATE TABLE package_registry_routes (
    owner TEXT NOT NULL,
    slug TEXT NOT NULL,
    registry_id BLOB NOT NULL CHECK (length(registry_id) = 16),
    ecosystem TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('reserved', 'active', 'retiring', 'retired')),
    creation_request_id BLOB NOT NULL CHECK (length(creation_request_id) = 16),
    retirement_request_id BLOB NULL CHECK (retirement_request_id IS NULL OR length(retirement_request_id) = 16),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= created_at_ms),
    PRIMARY KEY (owner, slug)
) STRICT, WITHOUT ROWID;

CREATE UNIQUE INDEX package_registry_routes_by_id
ON package_registry_routes(registry_id);

CREATE INDEX package_registry_routes_by_owner_state
ON package_registry_routes(owner, state, slug);

CREATE INDEX IF NOT EXISTS package_registry_routes_by_ecosystem
ON package_registry_routes(owner, state, ecosystem, slug);

CREATE TABLE package_registry_catalog_command_receipts (
    request_id BLOB PRIMARY KEY CHECK (length(request_id) = 16),
    digest BLOB NOT NULL CHECK (length(digest) = 32),
    expires_at_ms INTEGER NOT NULL,
    reply BLOB NOT NULL
) STRICT, WITHOUT ROWID;

CREATE INDEX package_registry_catalog_command_receipts_expiry
ON package_registry_catalog_command_receipts(expires_at_ms);

CREATE TABLE IF NOT EXISTS package_registry_retention (
    registry_id BLOB PRIMARY KEY CHECK (length(registry_id) = 16),
    due_at_ms INTEGER NOT NULL CHECK (due_at_ms >= 0)
) STRICT, WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS package_registry_retention_due
ON package_registry_retention(due_at_ms);
