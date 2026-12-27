CREATE TABLE billing_payload_position (
    baseline BLOB PRIMARY KEY,
    step INTEGER NOT NULL CHECK(step>=0)
) STRICT, WITHOUT ROWID;

CREATE TABLE billing_payload_objects (
    baseline BLOB NOT NULL,
    object_key TEXT NOT NULL,
    opened INTEGER NOT NULL CHECK(opened>=0),
    closed INTEGER CHECK(closed>opened),
    metadata TEXT NOT NULL,
    visible INTEGER NOT NULL DEFAULT 0 CHECK(visible IN (0,1)),
    PRIMARY KEY(baseline,object_key,opened)
) STRICT, WITHOUT ROWID;
CREATE UNIQUE INDEX billing_payload_live ON billing_payload_objects(baseline,object_key)
    WHERE visible=1 AND closed IS NULL;
CREATE INDEX billing_payload_stage ON billing_payload_objects(baseline,opened) WHERE visible=0;
CREATE INDEX billing_payload_retired ON billing_payload_objects(baseline,closed,object_key)
    WHERE closed IS NOT NULL;

CREATE TABLE billing_payload_heads (
    baseline BLOB NOT NULL,
    name TEXT NOT NULL,
    step INTEGER NOT NULL CHECK(step>=-1),
    record BLOB NOT NULL,
    PRIMARY KEY(baseline,name,step)
) STRICT, WITHOUT ROWID;

CREATE TABLE billing_payload_steps (
    baseline BLOB NOT NULL,
    step INTEGER NOT NULL CHECK(step>0),
    source TEXT NOT NULL CHECK(source IN ('git','root')),
    native_sequence INTEGER NOT NULL CHECK(native_sequence>=0),
    before_digest TEXT NOT NULL CHECK(length(before_digest)=64),
    after_digest TEXT NOT NULL CHECK(length(after_digest)=64),
    evidence_digest TEXT NOT NULL CHECK(length(evidence_digest)=64),
    CHECK((source='git')=(before_digest=after_digest)),
    PRIMARY KEY(baseline,step)
) STRICT, WITHOUT ROWID;
CREATE INDEX billing_payload_root ON billing_payload_steps(baseline,after_digest) WHERE source='root';
