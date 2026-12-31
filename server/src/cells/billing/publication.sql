CREATE TABLE billing_git_parts (
    repository BLOB NOT NULL,
    activation TEXT NOT NULL,
    part INTEGER NOT NULL CHECK(part>=0),
    contents BLOB NOT NULL,
    PRIMARY KEY(repository,activation,part)
) STRICT, WITHOUT ROWID;

CREATE TABLE billing_git_frontiers (
    repository BLOB NOT NULL,
    activation TEXT NOT NULL CHECK(length(activation)=64),
    identity TEXT NOT NULL,
    parts INTEGER NOT NULL CHECK(parts>0),
    refs INTEGER NOT NULL CHECK(refs>0),
    PRIMARY KEY(repository,activation)
) STRICT, WITHOUT ROWID;

CREATE TABLE billing_git_publications (
    repository BLOB NOT NULL,
    sequence INTEGER NOT NULL CHECK(sequence>0),
    organization BLOB NOT NULL REFERENCES billing_checkout(organization),
    epoch INTEGER NOT NULL CHECK(epoch>=0),
    generation INTEGER NOT NULL CHECK(generation>0),
    receipt TEXT NOT NULL,
    activation TEXT,
    observation TEXT,
    PRIMARY KEY(repository,sequence),
    UNIQUE(repository,activation),
    CHECK((activation IS NULL)=(observation IS NULL))
) STRICT, WITHOUT ROWID;
CREATE INDEX billing_git_position ON billing_git_publications(organization,repository,epoch,generation,sequence);
ALTER TABLE billing_import ADD COLUMN inventory_ready INTEGER NOT NULL DEFAULT 0;
