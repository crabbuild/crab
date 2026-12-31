CREATE TABLE billing_catalog_cursors (
    organization BLOB PRIMARY KEY REFERENCES billing_checkout(organization),
    cursor TEXT NOT NULL
) STRICT, WITHOUT ROWID;
CREATE TABLE billing_lifecycle (
    organization BLOB NOT NULL REFERENCES billing_checkout(organization),
    repository BLOB NOT NULL,
    epoch INTEGER NOT NULL CHECK(epoch>=0),
    action TEXT NOT NULL CHECK(action IN ('deleted','restored','transferred_in','transferred_out')),
    event BLOB NOT NULL,
    revision INTEGER NOT NULL CHECK(revision>0),
    recorded_ms INTEGER NOT NULL CHECK(recorded_ms>0),
    observed_ms INTEGER NOT NULL CHECK(observed_ms>0),
    PRIMARY KEY (organization,repository,epoch,action)
) STRICT, WITHOUT ROWID;
-- A restored inventory can be several pages behind its durable capture.
CREATE TABLE billing_catalog_projection (
    organization BLOB NOT NULL REFERENCES billing_catalog_cursors(organization),
    previous TEXT NOT NULL,
    next TEXT NOT NULL,
    events TEXT NOT NULL,
    observed_ms INTEGER NOT NULL,
    PRIMARY KEY (organization,previous)
) STRICT, WITHOUT ROWID;
CREATE INDEX billing_lifecycle_clock ON billing_lifecycle(repository,event,observed_ms)
    WHERE action IN ('transferred_out','transferred_in');
