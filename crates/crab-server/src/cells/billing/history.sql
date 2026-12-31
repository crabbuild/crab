ALTER TABLE billing_import ADD COLUMN history_ready INTEGER NOT NULL DEFAULT 0;
CREATE TABLE billing_history_jobs (
    repository BLOB NOT NULL,
    before_digest TEXT NOT NULL,
    generation INTEGER NOT NULL CHECK(generation>0),
    job TEXT NOT NULL,
    created_us INTEGER NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('queued','applied','superseded')),
    pruned_ms INTEGER,
    reclamation TEXT,
    finished_ms INTEGER,
    retry_ms INTEGER NOT NULL DEFAULT 0,
    reclaimed_ms INTEGER,
    PRIMARY KEY(repository,before_digest),
    CHECK(pruned_ms IS NULL OR state='applied'),
    CHECK(reclamation IS NULL OR (pruned_ms IS NOT NULL AND reclaimed_ms IS NULL)),
    CHECK(finished_ms IS NULL OR reclamation IS NOT NULL),
    CHECK(reclaimed_ms IS NULL OR pruned_ms IS NOT NULL)
);
CREATE UNIQUE INDEX billing_history_busy ON billing_history_jobs(repository)
    WHERE state='queued' OR reclamation IS NOT NULL;
CREATE INDEX billing_history_latest ON billing_history_jobs(repository,created_us DESC,before_digest);
CREATE INDEX billing_history_pending ON billing_history_jobs(repository,generation,created_us,before_digest)
    WHERE state='applied' AND pruned_ms IS NULL;
CREATE INDEX billing_history_due ON billing_history_jobs(repository,generation,pruned_ms,before_digest)
    WHERE pruned_ms IS NOT NULL AND reclaimed_ms IS NULL;
