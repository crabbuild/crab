ALTER TABLE billing_import ADD COLUMN meter_ready INTEGER NOT NULL DEFAULT 0;
ALTER TABLE billing_checkout ADD COLUMN frozen_through INTEGER;
CREATE TABLE billing_deliveries (
    attempt TEXT PRIMARY KEY,
    organization BLOB NOT NULL REFERENCES billing_checkout(organization),
    repository TEXT NOT NULL,
    repository_name TEXT,
    ownership_epoch INTEGER NOT NULL,
    placement_generation INTEGER,
    meter_revision INTEGER,
    surface TEXT,
    period_start INTEGER NOT NULL,
    admitted_at INTEGER NOT NULL,
    export INTEGER NOT NULL CHECK(export IN (0,1)),
    confirmed_bytes INTEGER NOT NULL CHECK(confirmed_bytes>=0),
    checkpoint_us INTEGER NOT NULL,
    terminal INTEGER NOT NULL CHECK(terminal IN (0,1)),
    incomplete INTEGER NOT NULL CHECK(incomplete IN (0,1) AND NOT (terminal AND incomplete)),
    waiver_digest TEXT,
    waived_us INTEGER,
    CHECK((meter_revision IS NULL)=(placement_generation IS NULL) AND (meter_revision IS NULL)=(surface IS NULL)),
    CHECK(meter_revision>0 AND placement_generation>0),
    CHECK(surface IN ('browser','git','lfs','catalog_s3')),
    CHECK((waiver_digest IS NULL)=(waived_us IS NULL)),
    CHECK(waiver_digest IS NULL OR (terminal AND NOT export AND waived_us>=checkpoint_us AND length(waiver_digest)=64))
) STRICT, WITHOUT ROWID;
CREATE INDEX billing_delivery_repository ON billing_deliveries(organization,period_start,repository,attempt DESC);
CREATE INDEX billing_delivery_month ON billing_deliveries(organization,period_start,attempt);
CREATE INDEX billing_delivery_recovery ON billing_deliveries(checkpoint_us,attempt) WHERE terminal=0 AND incomplete=0;
CREATE INDEX billing_delivery_pending ON billing_deliveries(checkpoint_us) WHERE terminal=0 AND export=0;
CREATE INDEX billing_delivery_open ON billing_deliveries(organization,period_start) WHERE terminal=0 AND export=0;
CREATE INDEX billing_delivery_tail ON billing_deliveries(organization,checkpoint_us) WHERE confirmed_bytes>0 AND export=0;

CREATE TABLE billing_samples (
    organization BLOB NOT NULL REFERENCES billing_checkout(organization),
    period_start INTEGER NOT NULL,
    repository TEXT NOT NULL,
    ownership_epoch INTEGER NOT NULL CHECK(ownership_epoch>=0),
    placement_generation INTEGER NOT NULL CHECK(placement_generation>0),
    repository_name TEXT NOT NULL,
    state_digest TEXT NOT NULL CHECK(length(state_digest)=64 AND state_digest NOT GLOB '*[^0-9a-f]*'),
    observed_at INTEGER NOT NULL,
    git_bytes INTEGER NOT NULL CHECK(git_bytes>=0),
    xet_bytes INTEGER NOT NULL CHECK(xet_bytes>=0),
    lfs_bytes INTEGER NOT NULL CHECK(lfs_bytes>=0),
    PRIMARY KEY(organization,period_start,repository,ownership_epoch,placement_generation)
) STRICT, WITHOUT ROWID;

CREATE TABLE billing_delivery_windows (
    organization BLOB NOT NULL REFERENCES billing_checkout(organization),
    period_start INTEGER NOT NULL,
    period_end INTEGER NOT NULL,
    active_start INTEGER NOT NULL,
    active_end INTEGER NOT NULL,
    meter_revision INTEGER NOT NULL,
    audit_digest TEXT NOT NULL,
    frozen INTEGER NOT NULL DEFAULT 0,
    certified INTEGER NOT NULL DEFAULT 0,
    CHECK(period_start<=active_start AND active_start<active_end AND active_end<=period_end),
    PRIMARY KEY(organization,period_start)
) STRICT, WITHOUT ROWID;
CREATE INDEX billing_review_pending ON billing_delivery_windows(period_start,organization) WHERE certified=0;

-- A replayed import can encounter an already installed fence. Only an
-- existing attempt may predate that fence, never a new admission.
CREATE TRIGGER billing_delivery_admission BEFORE INSERT ON billing_deliveries
WHEN NEW.export=0 AND NEW.admitted_at<(SELECT frozen_through FROM billing_checkout WHERE organization=NEW.organization)
AND NOT EXISTS(SELECT 1 FROM billing_deliveries WHERE attempt=NEW.attempt)
BEGIN
    SELECT RAISE(ABORT,'frozen delivery period');
END;
CREATE TRIGGER billing_delivery_keep BEFORE DELETE ON billing_deliveries
WHEN OLD.terminal OR OLD.incomplete
BEGIN
    SELECT RAISE(ABORT,'immutable delivery');
END;
CREATE TRIGGER billing_delivery_final BEFORE UPDATE ON billing_deliveries
WHEN (OLD.terminal AND (OLD.terminal,OLD.confirmed_bytes,OLD.checkpoint_us,OLD.waiver_digest,OLD.waived_us)
    IS NOT (NEW.terminal,NEW.confirmed_bytes,NEW.checkpoint_us,NEW.waiver_digest,NEW.waived_us))
    OR (OLD.incomplete AND (NEW.waiver_digest IS NULL OR NEW.checkpoint_us<>OLD.checkpoint_us OR NEW.confirmed_bytes<>OLD.confirmed_bytes))
    OR (NOT OLD.incomplete AND OLD.waiver_digest IS NULL AND NEW.waiver_digest IS NOT NULL)
BEGIN
    SELECT RAISE(ABORT,'immutable checkpoint');
END;
CREATE TRIGGER billing_delivery_identity BEFORE UPDATE OF attempt,organization,repository,repository_name,
    ownership_epoch,placement_generation,meter_revision,surface,period_start,admitted_at,export ON billing_deliveries
BEGIN
    SELECT RAISE(ABORT,'immutable delivery identity');
END;

CREATE TABLE billing_retention_windows (
    organization BLOB NOT NULL REFERENCES billing_checkout(organization),
    period_start INTEGER NOT NULL,
    writer BLOB NOT NULL,
    proof TEXT,
    PRIMARY KEY(organization,period_start)
) STRICT, WITHOUT ROWID;

-- Imported lifetimes can span months. New intervals are clipped to the
-- reviewed month and stay invisible until that writer publishes its proof.
CREATE TABLE billing_retained (
    id INTEGER PRIMARY KEY,
    organization BLOB NOT NULL REFERENCES billing_checkout(organization),
    period_start INTEGER,
    placement TEXT NOT NULL,
    object_digest TEXT NOT NULL CHECK(length(object_digest)=64),
    repository TEXT NOT NULL,
    ownership_epoch INTEGER NOT NULL CHECK(ownership_epoch>=0),
    retained_from INTEGER NOT NULL,
    retained_until INTEGER CHECK(retained_until>retained_from),
    encoded_bytes INTEGER NOT NULL CHECK(encoded_bytes>=0),
    source_digest TEXT NOT NULL CHECK(length(source_digest)=64),
    UNIQUE(organization,placement,object_digest,repository,ownership_epoch,retained_from)
) STRICT;
CREATE INDEX billing_retained_page ON billing_retained(organization,period_start,placement,object_digest,retained_from,id);

CREATE TABLE billing_sources (
    organization BLOB NOT NULL REFERENCES billing_checkout(organization),
    period_start INTEGER NOT NULL,
    source TEXT NOT NULL CHECK(source IN ('delivery','retention')),
    measured_through INTEGER NOT NULL,
    active_start INTEGER NOT NULL,
    active_end INTEGER NOT NULL,
    quantity TEXT NOT NULL,
    evidence_digest TEXT NOT NULL CHECK(length(evidence_digest)=64),
    quarantined INTEGER NOT NULL DEFAULT 0,
    projected INTEGER NOT NULL DEFAULT 0,
    CHECK(period_start<=active_start AND active_start<active_end AND active_end<=measured_through),
    PRIMARY KEY(organization,period_start,source)
) STRICT, WITHOUT ROWID;
CREATE INDEX billing_pending_close ON billing_sources(period_start,organization)
    WHERE source='retention' AND projected=0 AND quarantined=0;
