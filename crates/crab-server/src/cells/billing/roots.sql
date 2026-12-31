CREATE TABLE billing_root_parts (
    repository BLOB NOT NULL,
    digest TEXT NOT NULL CHECK(length(digest)=64),
    part INTEGER NOT NULL CHECK(part>=0),
    bytes BLOB NOT NULL,
    PRIMARY KEY(repository,digest,part)
) STRICT, WITHOUT ROWID;

CREATE TABLE billing_roots (
    repository BLOB NOT NULL,
    organization BLOB NOT NULL,
    epoch INTEGER NOT NULL CHECK(epoch>=0),
    generation INTEGER NOT NULL CHECK(generation>0),
    predecessor TEXT NOT NULL,
    successor TEXT NOT NULL CHECK(predecessor<>successor),
    proposal TEXT NOT NULL,
    observation TEXT,
    superseded INTEGER NOT NULL DEFAULT 0 CHECK(superseded IN (0,1)),
    CHECK(superseded=0 OR observation IS NULL),
    PRIMARY KEY(repository,epoch,generation,successor)
) STRICT, WITHOUT ROWID;
CREATE INDEX billing_roots_parent ON billing_roots(repository,epoch,generation,predecessor)
    WHERE observation IS NOT NULL;
CREATE INDEX billing_root_clocks ON billing_roots(organization,repository,epoch,generation,successor)
    WHERE observation IS NOT NULL;
