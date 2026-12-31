ALTER TABLE billing_import ADD COLUMN checkout_ready INTEGER NOT NULL DEFAULT 0;
CREATE TABLE billing_checkout (
    organization BLOB PRIMARY KEY CHECK(length(organization)=16),
    actor BLOB NOT NULL CHECK(length(actor)=16),
    attempt BLOB NOT NULL UNIQUE CHECK(length(attempt)=16),
    created INTEGER NOT NULL,
    customer TEXT UNIQUE,
    session TEXT UNIQUE,
    ready INTEGER NOT NULL CHECK(ready IN (0,1)),
    refresh_ms INTEGER,
    CHECK(session IS NULL OR customer IS NOT NULL),
    CHECK(refresh_ms IS NULL OR session IS NOT NULL)
) STRICT, WITHOUT ROWID;
CREATE INDEX billing_checkout_due ON billing_checkout(refresh_ms,organization)
    WHERE refresh_ms IS NOT NULL;
