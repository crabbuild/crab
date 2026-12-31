ALTER TABLE billing_checkout ADD COLUMN storage_max_bytes INTEGER CHECK(storage_max_bytes>0);
ALTER TABLE billing_checkout ADD COLUMN storage_reserved_bytes INTEGER NOT NULL DEFAULT 0 CHECK(storage_reserved_bytes>=0);

CREATE TABLE billing_storage_claims (
    organization BLOB NOT NULL REFERENCES billing_checkout(organization),
    object_key TEXT NOT NULL,
    repository BLOB NOT NULL,
    generation INTEGER NOT NULL,
    encoded_bytes INTEGER NOT NULL CHECK(encoded_bytes>=0),
    sweep_digest TEXT,
    PRIMARY KEY (organization,object_key,repository,generation)
) STRICT, WITHOUT ROWID;
CREATE INDEX billing_placement ON billing_storage_claims(organization,repository,generation);
CREATE INDEX billing_sweep ON billing_storage_claims(organization,repository,generation,sweep_digest,object_key)
    WHERE sweep_digest IS NOT NULL;

-- Xet keys shared by repositories spend capacity only once per payer.
CREATE TRIGGER billing_claim_added AFTER INSERT ON billing_storage_claims
WHEN NOT EXISTS (SELECT 1 FROM billing_storage_claims
    WHERE organization=NEW.organization AND object_key=NEW.object_key
      AND (repository,generation)<>(NEW.repository,NEW.generation))
BEGIN
    UPDATE billing_checkout SET storage_reserved_bytes=storage_reserved_bytes+NEW.encoded_bytes
    WHERE organization=NEW.organization;
END;
CREATE TRIGGER billing_claim_released AFTER DELETE ON billing_storage_claims
WHEN NOT EXISTS (SELECT 1 FROM billing_storage_claims
    WHERE organization=OLD.organization AND object_key=OLD.object_key)
BEGIN
    UPDATE billing_checkout SET storage_reserved_bytes=storage_reserved_bytes-OLD.encoded_bytes
    WHERE organization=OLD.organization;
END;
CREATE TRIGGER billing_claim_size BEFORE INSERT ON billing_storage_claims
WHEN EXISTS (SELECT 1 FROM billing_storage_claims
    WHERE organization=NEW.organization AND object_key=NEW.object_key AND encoded_bytes<>NEW.encoded_bytes)
BEGIN
    SELECT RAISE(ABORT,'inconsistent storage claim');
END;

CREATE TABLE billing_storage_transfers (
    event BLOB PRIMARY KEY,
    repository BLOB NOT NULL,
    generation INTEGER NOT NULL,
    source BLOB NOT NULL REFERENCES billing_checkout(organization),
    destination BLOB NOT NULL REFERENCES billing_checkout(organization),
    epoch INTEGER NOT NULL,
    committed_ms INTEGER,
    state TEXT NOT NULL CHECK(state IN ('prepared','completed','discarded')),
    CHECK(source<>destination)
) STRICT, WITHOUT ROWID;
CREATE UNIQUE INDEX billing_outgoing ON billing_storage_transfers(repository,source,epoch)
    WHERE state<>'discarded';

CREATE TABLE billing_lfs_protection (
    repository BLOB NOT NULL,
    generation INTEGER NOT NULL CHECK(generation>0),
    object_key TEXT NOT NULL,
    protected_us INTEGER NOT NULL,
    retry_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(repository,generation,object_key)
) STRICT, WITHOUT ROWID;
CREATE INDEX billing_lfs_due ON billing_lfs_protection(repository,generation,protected_us,object_key);

-- Pages are invisible to balances until the entire publication is admitted.
CREATE TABLE billing_claim_pages (
    batch BLOB NOT NULL,
    part INTEGER NOT NULL,
    organization BLOB NOT NULL,
    repository BLOB NOT NULL,
    generation INTEGER NOT NULL,
    epoch INTEGER NOT NULL,
    objects TEXT NOT NULL,
    expires_ms INTEGER NOT NULL,
    PRIMARY KEY(batch,part)
) STRICT, WITHOUT ROWID;
CREATE INDEX billing_claim_pages_expiry ON billing_claim_pages(expires_ms);
