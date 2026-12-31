CREATE TABLE xet_catalog_positions (
    slot TEXT PRIMARY KEY,
    snapshot BLOB NOT NULL
) WITHOUT ROWID;

CREATE TABLE xet_chunks (
    hash BLOB PRIMARY KEY CHECK (length(hash) = 32),
    xorb BLOB NOT NULL CHECK (length(xorb) = 32),
    first_revision INTEGER NOT NULL CHECK (first_revision > 0)
) WITHOUT ROWID;

CREATE TABLE xet_xorbs (
    hash BLOB PRIMARY KEY CHECK (length(hash) = 32),
    descriptor BLOB NOT NULL,
    first_revision INTEGER NOT NULL CHECK (first_revision > 0)
) WITHOUT ROWID;

CREATE TABLE xet_file_identities (
    hash BLOB PRIMARY KEY CHECK (length(hash) = 32),
    sha256 BLOB NOT NULL CHECK (length(sha256) = 32),
    size INTEGER NOT NULL CHECK (size >= 0)
) WITHOUT ROWID;
CREATE INDEX xet_file_identity_sha256 ON xet_file_identities (sha256);

CREATE TABLE xet_copies (
    credential BLOB NOT NULL CHECK (length(credential) = 16),
    sha256 BLOB NOT NULL CHECK (length(sha256) = 32),
    source BLOB NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    PRIMARY KEY (credential, sha256)
) WITHOUT ROWID;
CREATE INDEX xet_copy_expiry ON xet_copies (expires_at_ms);

CREATE TABLE xet_chunk_sources (
    hash BLOB NOT NULL CHECK (length(hash) = 32),
    repository BLOB NOT NULL CHECK (length(repository) = 16),
    PRIMARY KEY (hash, repository)
) WITHOUT ROWID;

CREATE TABLE xet_xorb_offers (
    credential BLOB NOT NULL CHECK (length(credential) = 16),
    hash BLOB NOT NULL CHECK (length(hash) = 32),
    source BLOB NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    PRIMARY KEY (credential, hash)
) WITHOUT ROWID;
CREATE INDEX xet_xorb_offer_expiry ON xet_xorb_offers (expires_at_ms);

CREATE TABLE xet_index_command_receipts (
    request_id BLOB PRIMARY KEY,
    digest BLOB NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    reply BLOB NOT NULL
) WITHOUT ROWID;
CREATE INDEX xet_index_receipt_expiry ON xet_index_command_receipts (expires_at_ms);
