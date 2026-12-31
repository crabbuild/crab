CREATE TABLE billing_asset_receipts (
    repository BLOB NOT NULL,
    sequence INTEGER NOT NULL CHECK(sequence>0),
    digest TEXT NOT NULL CHECK(length(digest)=64),
    receipt TEXT NOT NULL,
    observed_ms INTEGER NOT NULL CHECK(observed_ms>0),
    PRIMARY KEY(repository,sequence)
) STRICT, WITHOUT ROWID;

CREATE TABLE billing_asset_positions (
    baseline BLOB PRIMARY KEY,
    sequence INTEGER NOT NULL CHECK(sequence>=0),
    digest TEXT,
    CHECK((sequence=0)=(digest IS NULL))
) STRICT, WITHOUT ROWID;

CREATE TABLE billing_asset_objects (
    baseline BLOB NOT NULL,
    object_key TEXT NOT NULL,
    metadata TEXT NOT NULL,
    PRIMARY KEY(baseline,object_key)
) STRICT, WITHOUT ROWID;

CREATE TABLE billing_asset_intervals (
    baseline BLOB NOT NULL,
    reference TEXT NOT NULL,
    object_key TEXT NOT NULL,
    opened_sequence INTEGER NOT NULL CHECK(opened_sequence>=0),
    closed_sequence INTEGER CHECK(closed_sequence>opened_sequence),
    PRIMARY KEY(baseline,reference,opened_sequence),
    FOREIGN KEY(baseline,object_key) REFERENCES billing_asset_objects(baseline,object_key)
) STRICT, WITHOUT ROWID;
CREATE UNIQUE INDEX billing_asset_open ON billing_asset_intervals(baseline,reference)
    WHERE closed_sequence IS NULL;
CREATE INDEX billing_asset_live_objects ON billing_asset_intervals(baseline,object_key)
    WHERE closed_sequence IS NULL;
