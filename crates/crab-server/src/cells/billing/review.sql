CREATE TABLE billing_storage_reviews(
    organization BLOB NOT NULL REFERENCES billing_checkout(organization),
    period INTEGER NOT NULL,
    period_end INTEGER NOT NULL,
    active_start INTEGER NOT NULL,
    active_end INTEGER NOT NULL,
    audit TEXT NOT NULL CHECK(length(audit)=64),
    manifest TEXT NOT NULL CHECK(json_valid(manifest)),
    approved_ms INTEGER NOT NULL,
    retry_ms INTEGER NOT NULL,
    writer BLOB,
    certified INTEGER NOT NULL CHECK(certified IN (0,1)),
    PRIMARY KEY(organization,period),
    CHECK(period<=active_start AND active_start<active_end AND active_end<=period_end)
) STRICT, WITHOUT ROWID;
CREATE INDEX billing_review_due ON billing_storage_reviews(retry_ms,period,organization) WHERE certified=0;
