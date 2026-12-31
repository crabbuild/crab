CREATE TABLE registry_identity (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    id BLOB NOT NULL CHECK (length(id) = 16),
    format INTEGER NOT NULL CHECK (format = 1),
    app_revision INTEGER NOT NULL DEFAULT 0 CHECK (app_revision BETWEEN 0 AND 9007199254740991)
) STRICT;

CREATE TABLE registry_metadata (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    owner TEXT NOT NULL,
    slug TEXT NOT NULL,
    ecosystem TEXT NOT NULL,
    display_name TEXT NOT NULL,
    description TEXT NOT NULL,
    visibility TEXT NOT NULL CHECK (visibility IN ('private', 'internal', 'public')),
    storage_generation INTEGER NOT NULL DEFAULT 1 CHECK (storage_generation >= 1),
    policy_revision INTEGER NOT NULL DEFAULT 1 CHECK (policy_revision >= 1),
    writes_paused INTEGER NOT NULL DEFAULT 0 CHECK (writes_paused IN (0, 1)),
    retired INTEGER NOT NULL DEFAULT 0 CHECK (retired IN (0, 1)),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= created_at_ms)
) STRICT;

CREATE TABLE registry_tokens (
    token_id BLOB PRIMARY KEY CHECK (length(token_id) = 16),
    name TEXT NOT NULL,
    scope TEXT NOT NULL CHECK (scope IN ('read', 'write', 'admin')),
    secret_digest BLOB NOT NULL CHECK (length(secret_digest) = 32),
    created_by TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    expires_at_ms INTEGER NULL,
    revoked_at_ms INTEGER NULL
) STRICT, WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS registry_tokens_by_creation
ON registry_tokens(created_at_ms, token_id);

CREATE TABLE registry_blobs (
    digest TEXT PRIMARY KEY,
    size INTEGER NOT NULL CHECK (size >= 0),
    locator_id BLOB NOT NULL CHECK (length(locator_id) = 16),
    storage_generation INTEGER NOT NULL CHECK (storage_generation >= 1),
    storage_kind TEXT NOT NULL DEFAULT 'whole' CHECK (storage_kind IN ('whole', 'xet')),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0)
) STRICT, WITHOUT ROWID;

CREATE TABLE oci_repo_blobs (
    image TEXT NOT NULL,
    digest TEXT NOT NULL REFERENCES registry_blobs(digest),
    mounted_from TEXT NULL,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    PRIMARY KEY (image, digest)
) STRICT, WITHOUT ROWID;

CREATE TABLE oci_uploads (
    upload_id BLOB PRIMARY KEY CHECK (length(upload_id) = 16),
    image TEXT NOT NULL,
    storage_generation INTEGER NOT NULL CHECK (storage_generation >= 1),
    committed_offset INTEGER NOT NULL DEFAULT 0 CHECK (committed_offset >= 0),
    part_count INTEGER NOT NULL DEFAULT 0 CHECK (part_count >= 0),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    actor TEXT NOT NULL,
    policy_revision INTEGER NOT NULL CHECK (policy_revision >= 1),
    state TEXT NOT NULL CHECK (state IN ('active', 'completed', 'cancelled')),
    final_digest TEXT NULL,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= created_at_ms),
    expires_at_ms INTEGER NOT NULL CHECK (expires_at_ms >= created_at_ms)
) STRICT, WITHOUT ROWID;

CREATE INDEX oci_uploads_expiring
ON oci_uploads(expires_at_ms) WHERE state = 'active';

CREATE TABLE oci_upload_parts (
    upload_id BLOB NOT NULL REFERENCES oci_uploads(upload_id) ON DELETE CASCADE,
    part_seq INTEGER NOT NULL CHECK (part_seq >= 0),
    start_offset INTEGER NOT NULL CHECK (start_offset >= 0),
    length INTEGER NOT NULL CHECK (length >= 0),
    object_key TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    PRIMARY KEY (upload_id, part_seq)
) STRICT, WITHOUT ROWID;

CREATE TABLE oci_manifests (
    image TEXT NOT NULL,
    digest TEXT NOT NULL,
    publication_id BLOB NOT NULL CHECK (length(publication_id) = 16),
    media_type TEXT NOT NULL,
    artifact_type TEXT NULL,
    subject_digest TEXT NULL,
    size INTEGER NOT NULL CHECK (size >= 0),
    locator_id BLOB NOT NULL CHECK (length(locator_id) = 16),
    storage_generation INTEGER NOT NULL CHECK (storage_generation >= 1),
    config_digest TEXT NULL,
    annotations_json TEXT NULL,
    deleted_at_ms INTEGER NULL,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    PRIMARY KEY (image, digest)
) STRICT, WITHOUT ROWID;

CREATE INDEX oci_manifests_by_subject
ON oci_manifests(image, subject_digest, digest);

CREATE TABLE oci_manifest_edges (
    image TEXT NOT NULL,
    parent_digest TEXT NOT NULL,
    child_kind TEXT NOT NULL CHECK (child_kind IN ('config', 'layer', 'manifest')),
    child_digest TEXT NOT NULL,
    media_type TEXT NOT NULL,
    size INTEGER NOT NULL CHECK (size >= 0),
    platform_json TEXT NULL,
    PRIMARY KEY (image, parent_digest, child_kind, child_digest)
) STRICT, WITHOUT ROWID;

CREATE TABLE oci_tags (
    image TEXT NOT NULL,
    tag TEXT NOT NULL,
    digest TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    updated_by TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0),
    PRIMARY KEY (image, tag)
) STRICT, WITHOUT ROWID;

CREATE INDEX oci_tags_by_digest
ON oci_tags(image, digest);

CREATE TABLE oci_tag_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    image TEXT NOT NULL,
    tag TEXT NOT NULL,
    previous_digest TEXT NULL,
    new_digest TEXT NULL,
    actor TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0)
) STRICT;

CREATE TABLE registry_events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id BLOB NOT NULL CHECK (length(event_id) = 16),
    kind TEXT NOT NULL,
    actor TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0)
) STRICT;

CREATE TABLE registry_command_receipts (
    request_id BLOB PRIMARY KEY CHECK (length(request_id) = 16),
    digest BLOB NOT NULL CHECK (length(digest) = 32),
    expires_at_ms INTEGER NOT NULL,
    reply BLOB NOT NULL
) STRICT, WITHOUT ROWID;

CREATE INDEX registry_command_receipts_expiry
ON registry_command_receipts(expires_at_ms);

CREATE TABLE IF NOT EXISTS pkg_versions (
    package TEXT NOT NULL,
    version TEXT NOT NULL,
    display_name TEXT NOT NULL,
    publication_id BLOB NOT NULL CHECK (length(publication_id) = 16),
    summary TEXT NOT NULL DEFAULT '',
    description TEXT NOT NULL DEFAULT '',
    license TEXT NULL,
    author TEXT NULL,
    homepage TEXT NULL,
    metadata_json TEXT NULL,
    yanked INTEGER NOT NULL DEFAULT 0 CHECK (yanked IN (0, 1)),
    yank_reason TEXT NULL,
    deleted_at_ms INTEGER NULL,
    published_by TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0),
    PRIMARY KEY (package, version)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS pkg_assets (
    package TEXT NOT NULL,
    version TEXT NOT NULL,
    filename TEXT NOT NULL,
    digest TEXT NOT NULL REFERENCES registry_blobs(digest),
    sha1 TEXT NULL,
    sha512_sri TEXT NULL,
    md5 TEXT NULL,
    media_type TEXT NOT NULL,
    size INTEGER NOT NULL CHECK (size >= 0),
    asset_metadata_json TEXT NULL,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    PRIMARY KEY (package, version, filename)
) STRICT, WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS pkg_assets_by_digest
ON pkg_assets(digest);

CREATE INDEX IF NOT EXISTS pkg_assets_by_filename
ON pkg_assets(filename);

CREATE INDEX IF NOT EXISTS pkg_versions_by_publication
ON pkg_versions(package, created_at_ms, version);

CREATE INDEX IF NOT EXISTS pkg_versions_state
ON pkg_versions(package, version, deleted_at_ms, updated_at_ms);

CREATE INDEX IF NOT EXISTS pkg_versions_deleted
ON pkg_versions(deleted_at_ms, package, version) WHERE deleted_at_ms IS NOT NULL;

CREATE INDEX IF NOT EXISTS oci_manifests_deleted
ON oci_manifests(deleted_at_ms, image, digest) WHERE deleted_at_ms IS NOT NULL;

CREATE TABLE IF NOT EXISTS pkg_tags (
    package TEXT NOT NULL,
    tag TEXT NOT NULL,
    version TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    updated_by TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0),
    PRIMARY KEY (package, tag)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS pkg_tag_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    package TEXT NOT NULL,
    tag TEXT NOT NULL,
    previous_version TEXT NULL,
    new_version TEXT NULL,
    actor TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0)
) STRICT;

CREATE TABLE IF NOT EXISTS pkg_restores (
    package TEXT NOT NULL,
    version TEXT NOT NULL,
    restored_at_ms INTEGER NOT NULL CHECK (restored_at_ms >= 0),
    PRIMARY KEY (package, version)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS registry_retention (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    delete_after_days INTEGER NOT NULL CHECK (delete_after_days BETWEEN 0 AND 3650),
    keep_latest INTEGER NOT NULL CHECK (keep_latest BETWEEN 1 AND 1000)
) STRICT;
