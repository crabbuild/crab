ALTER TABLE billing_import ADD COLUMN headers_ready INTEGER NOT NULL DEFAULT 0;
CREATE TABLE billing_inventory (
    repository BLOB NOT NULL,
    epoch INTEGER NOT NULL CHECK(epoch>=0),
    generation INTEGER NOT NULL CHECK(generation>0),
    organization BLOB NOT NULL REFERENCES billing_checkout(organization),
    payload BLOB UNIQUE,
    asset BLOB UNIQUE,
    retired BLOB,
    restoring INTEGER NOT NULL CHECK(restoring IN (0,1)),
    header TEXT NOT NULL,
    PRIMARY KEY(repository,epoch,generation)
) STRICT, WITHOUT ROWID;
CREATE UNIQUE INDEX billing_live_inventory ON billing_inventory(repository) WHERE retired IS NULL;
CREATE INDEX billing_payer_inventory ON billing_inventory(organization,repository,epoch,generation);
CREATE TABLE billing_handoffs (
    event BLOB PRIMARY KEY,
    repository BLOB NOT NULL,
    epoch INTEGER NOT NULL,
    revision INTEGER NOT NULL CHECK(revision>0),
    completed INTEGER NOT NULL CHECK(completed IN (0,1)),
    pin TEXT NOT NULL,
    UNIQUE(repository,epoch)
) STRICT, WITHOUT ROWID;
CREATE UNIQUE INDEX billing_pending_handoff ON billing_handoffs(repository) WHERE completed=0;
CREATE INDEX billing_handoff_revision ON billing_handoffs(revision,event) WHERE completed=0;
