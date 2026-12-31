-- Install and backfill in the same transaction. Blobs and manifest bodies
-- stay charged while recoverable, independent of live catalog counts.
CREATE TABLE registry_usage (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    quota_bytes INTEGER NOT NULL DEFAULT 0 CHECK (quota_bytes >= 0),
    stored_bytes INTEGER NOT NULL CHECK (stored_bytes >= 0),
    short_lived_writers INTEGER NOT NULL DEFAULT 0 CHECK (short_lived_writers IN (0, 1)),
    packages INTEGER NOT NULL CHECK (packages >= 0),
    versions INTEGER NOT NULL CHECK (versions >= 0),
    assets INTEGER NOT NULL CHECK (assets >= 0),
    live_bytes INTEGER NOT NULL CHECK (live_bytes >= 0)
) STRICT;

CREATE TABLE pkg_usage (
    package TEXT PRIMARY KEY,
    versions INTEGER NOT NULL CHECK (versions >= 0),
    assets INTEGER NOT NULL CHECK (assets >= 0),
    live_bytes INTEGER NOT NULL CHECK (live_bytes >= 0),
    updated_at_ms INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE INDEX pkg_usage_recent ON pkg_usage(updated_at_ms DESC, package);
CREATE INDEX pkg_live_latest ON pkg_versions(package, yanked, created_at_ms DESC, version DESC)
WHERE deleted_at_ms IS NULL;
CREATE INDEX pkg_live_age ON pkg_versions(created_at_ms, package, version, yanked) WHERE deleted_at_ms IS NULL;
CREATE INDEX pkg_live_updated ON pkg_versions(package, updated_at_ms DESC) WHERE deleted_at_ms IS NULL;
CREATE INDEX pkg_tags_updated ON pkg_tags(package, updated_at_ms DESC);
CREATE INDEX pkg_tags_version ON pkg_tags(package, version);

INSERT INTO pkg_usage
SELECT package, COUNT(*), 0, 0, MAX(updated_at_ms)
FROM pkg_versions WHERE deleted_at_ms IS NULL GROUP BY package;

UPDATE pkg_usage SET
    (assets, live_bytes) = (
        SELECT COUNT(*), COALESCE(SUM(a.size), 0)
        FROM pkg_assets a JOIN pkg_versions v USING (package, version)
        WHERE a.package = pkg_usage.package AND v.deleted_at_ms IS NULL
    ),
    updated_at_ms = MAX(updated_at_ms, COALESCE((
        SELECT MAX(updated_at_ms) FROM pkg_tags WHERE package = pkg_usage.package
    ), 0));

INSERT INTO registry_usage(singleton, stored_bytes, packages, versions, assets, live_bytes)
SELECT 1, (SELECT COALESCE(SUM(size), 0) FROM registry_blobs)
        + (SELECT COALESCE(SUM(size), 0) FROM oci_manifests),
       COUNT(*), COALESCE(SUM(versions), 0), COALESCE(SUM(assets), 0), COALESCE(SUM(live_bytes), 0)
FROM pkg_usage;

CREATE TRIGGER charge_blob AFTER INSERT ON registry_blobs BEGIN
    UPDATE registry_usage SET stored_bytes = stored_bytes + NEW.size;
END;
CREATE TRIGGER charge_manifest AFTER INSERT ON oci_manifests BEGIN
    UPDATE registry_usage SET stored_bytes = stored_bytes + NEW.size;
END;

CREATE TRIGGER count_package AFTER INSERT ON pkg_usage BEGIN
    UPDATE registry_usage SET packages = packages + 1, versions = versions + NEW.versions,
        assets = assets + NEW.assets, live_bytes = live_bytes + NEW.live_bytes;
END;
CREATE TRIGGER count_changes AFTER UPDATE OF versions, assets ON pkg_usage BEGIN
    UPDATE registry_usage SET versions = versions - OLD.versions + NEW.versions,
        assets = assets - OLD.assets + NEW.assets, live_bytes = live_bytes - OLD.live_bytes + NEW.live_bytes,
        packages = packages - (NEW.versions = 0);
    DELETE FROM pkg_usage WHERE package = NEW.package AND versions = 0;
END;

CREATE TRIGGER count_version AFTER INSERT ON pkg_versions WHEN NEW.deleted_at_ms IS NULL BEGIN
    INSERT INTO pkg_usage VALUES (NEW.package, 1, 0, 0, NEW.updated_at_ms)
    ON CONFLICT(package) DO UPDATE SET versions = versions + 1;
END;
CREATE TRIGGER count_asset AFTER INSERT ON pkg_assets BEGIN
    UPDATE pkg_usage SET assets = assets + 1, live_bytes = live_bytes + NEW.size WHERE package = NEW.package;
END;

-- Tombstoning removes tags first. Restoring a version brings its files
-- back but never moves a tag. Only the affected version's files are read.
CREATE TRIGGER hide_version AFTER UPDATE OF deleted_at_ms ON pkg_versions
WHEN OLD.deleted_at_ms IS NULL AND NEW.deleted_at_ms IS NOT NULL BEGIN
    UPDATE pkg_usage SET versions = versions - 1,
        (assets, live_bytes) = (
            SELECT assets - COUNT(*), live_bytes - COALESCE(SUM(size), 0)
            FROM pkg_assets WHERE package = NEW.package AND version = NEW.version
        )
    WHERE package = NEW.package;
END;
CREATE TRIGGER show_version AFTER UPDATE OF deleted_at_ms ON pkg_versions
WHEN OLD.deleted_at_ms IS NOT NULL AND NEW.deleted_at_ms IS NULL BEGIN
    INSERT INTO pkg_usage
    SELECT NEW.package, 1, COUNT(*), COALESCE(SUM(size), 0), NEW.updated_at_ms
    FROM pkg_assets WHERE package = NEW.package AND version = NEW.version
    ON CONFLICT(package) DO UPDATE SET versions = versions + 1,
        assets = assets + excluded.assets, live_bytes = live_bytes + excluded.live_bytes;
END;

-- Retain the only durable copy of each part key across a crash between
-- closing an upload and receiving the object store's deletion response.
CREATE TABLE oci_pending_deletes (object_key TEXT PRIMARY KEY) STRICT, WITHOUT ROWID;
CREATE TRIGGER queue_part_delete AFTER DELETE ON oci_upload_parts BEGIN
    INSERT INTO oci_pending_deletes VALUES (OLD.object_key);
END;

CREATE TABLE registry_publisher_teams (
    team BLOB PRIMARY KEY CHECK (length(team) = 16)
) STRICT, WITHOUT ROWID;

-- Keep the same ordering as image inspection. A tag move touches two
-- manifests at most, independent of the number of versions in the image.
ALTER TABLE oci_manifests ADD COLUMN tag_count INTEGER NOT NULL DEFAULT 0 CHECK (tag_count >= 0);
UPDATE oci_manifests AS m SET tag_count = (
    SELECT COUNT(*) FROM oci_tags t WHERE t.image = m.image AND t.digest = m.digest
) WHERE EXISTS (SELECT 1 FROM oci_tags t WHERE t.image = m.image AND t.digest = m.digest);
CREATE INDEX oci_latest ON oci_manifests(
    image, (subject_digest IS NULL) DESC, (tag_count > 0) DESC, created_at_ms DESC, digest
) WHERE deleted_at_ms IS NULL;
CREATE INDEX oci_live_created ON oci_manifests(image, created_at_ms DESC) WHERE deleted_at_ms IS NULL;
CREATE INDEX oci_tags_updated ON oci_tags(image, updated_at_ms DESC, tag);

CREATE TABLE oci_usage (
    image TEXT PRIMARY KEY,
    manifests INTEGER NOT NULL CHECK (manifests >= 0),
    tags INTEGER NOT NULL DEFAULT 0 CHECK (tags >= 0),
    live_bytes INTEGER NOT NULL DEFAULT 0 CHECK (live_bytes >= 0),
    updated_at_ms INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX oci_recent ON oci_usage(updated_at_ms DESC, image);

-- Count distinct (digest, size) per image, even when the same config or
-- layer is shared by many manifests. Index children do not consume bytes.
CREATE TABLE oci_live_blobs (
    image TEXT NOT NULL,
    digest TEXT NOT NULL,
    size INTEGER NOT NULL,
    refs INTEGER NOT NULL CHECK (refs >= 0),
    PRIMARY KEY(image, digest, size)
) STRICT, WITHOUT ROWID;
INSERT INTO oci_live_blobs
SELECT e.image, e.child_digest, e.size, COUNT(*)
FROM oci_manifest_edges e JOIN oci_manifests m ON m.image = e.image AND m.digest = e.parent_digest
WHERE m.deleted_at_ms IS NULL AND e.child_kind IN ('config', 'layer')
GROUP BY e.image, e.child_digest, e.size;

INSERT INTO oci_usage
SELECT m.image, COUNT(*), SUM(tag_count),
       (SELECT COALESCE(SUM(size), 0) FROM oci_live_blobs b WHERE b.image = m.image),
       MAX(MAX(created_at_ms), COALESCE((SELECT MAX(updated_at_ms) FROM oci_tags t WHERE t.image = m.image), 0))
FROM oci_manifests m WHERE deleted_at_ms IS NULL GROUP BY m.image;

CREATE TRIGGER count_manifest AFTER INSERT ON oci_manifests BEGIN
    INSERT INTO oci_usage(image, manifests, updated_at_ms) VALUES (NEW.image, 1, NEW.created_at_ms)
    ON CONFLICT(image) DO UPDATE SET manifests = manifests + 1;
END;
CREATE TRIGGER count_edge AFTER INSERT ON oci_manifest_edges WHEN NEW.child_kind <> 'manifest' BEGIN
    INSERT INTO oci_live_blobs VALUES (NEW.image, NEW.child_digest, NEW.size, 1)
    ON CONFLICT(image, digest, size) DO UPDATE SET refs = refs + 1;
END;
CREATE TRIGGER count_live_blob AFTER INSERT ON oci_live_blobs BEGIN
    UPDATE oci_usage SET live_bytes = live_bytes + NEW.size WHERE image = NEW.image;
END;
CREATE TRIGGER uncount_live_blob AFTER UPDATE OF refs ON oci_live_blobs WHEN NEW.refs = 0 BEGIN
    UPDATE oci_usage SET live_bytes = live_bytes - NEW.size WHERE image = NEW.image;
    DELETE FROM oci_live_blobs WHERE image = NEW.image AND digest = NEW.digest AND size = NEW.size;
END;
CREATE TRIGGER hide_manifest AFTER UPDATE OF deleted_at_ms ON oci_manifests
WHEN OLD.deleted_at_ms IS NULL AND NEW.deleted_at_ms IS NOT NULL BEGIN
    UPDATE oci_live_blobs SET refs = refs - (
        SELECT COUNT(*) FROM oci_manifest_edges e WHERE e.image = NEW.image AND e.parent_digest = NEW.digest
        AND e.child_kind <> 'manifest' AND e.child_digest = oci_live_blobs.digest AND e.size = oci_live_blobs.size
    ) WHERE (image, digest, size) IN (
        SELECT image, child_digest, size FROM oci_manifest_edges WHERE image = NEW.image
        AND parent_digest = NEW.digest AND child_kind <> 'manifest'
    );
    UPDATE oci_usage SET manifests = manifests - 1 WHERE image = NEW.image;
    DELETE FROM oci_usage WHERE image = NEW.image AND manifests = 0;
END;
CREATE TRIGGER show_manifest AFTER UPDATE OF deleted_at_ms ON oci_manifests
WHEN OLD.deleted_at_ms IS NOT NULL AND NEW.deleted_at_ms IS NULL BEGIN
    INSERT INTO oci_usage(image, manifests, updated_at_ms) VALUES (NEW.image, 1, NEW.created_at_ms)
    ON CONFLICT(image) DO UPDATE SET manifests = manifests + 1;
    INSERT INTO oci_live_blobs
    SELECT image, child_digest, size, 1 FROM oci_manifest_edges
    WHERE image = NEW.image AND parent_digest = NEW.digest AND child_kind <> 'manifest'
    ON CONFLICT(image, digest, size) DO UPDATE SET refs = refs + 1;
END;
CREATE TRIGGER count_tag AFTER INSERT ON oci_tags BEGIN
    UPDATE oci_manifests SET tag_count = tag_count + 1 WHERE image = NEW.image AND digest = NEW.digest;
    UPDATE oci_usage SET tags = tags + 1 WHERE image = NEW.image;
END;
CREATE TRIGGER move_tag AFTER UPDATE OF digest ON oci_tags WHEN NEW.digest <> OLD.digest BEGIN
    UPDATE oci_manifests SET tag_count = tag_count - 1 WHERE image = OLD.image AND digest = OLD.digest;
    UPDATE oci_manifests SET tag_count = tag_count + 1 WHERE image = NEW.image AND digest = NEW.digest;
END;
CREATE TRIGGER uncount_tag AFTER DELETE ON oci_tags BEGIN
    UPDATE oci_manifests SET tag_count = tag_count - 1 WHERE image = OLD.image AND digest = OLD.digest;
    UPDATE oci_usage SET tags = tags - 1 WHERE image = OLD.image;
END;
