CREATE TABLE security_audit_identity (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    format INTEGER NOT NULL CHECK(format=1),
    next_sequence INTEGER NOT NULL CHECK(next_sequence>0)
) STRICT;
INSERT INTO security_audit_identity VALUES (1,1,1);
CREATE TABLE security_audit_events (
    sequence INTEGER PRIMARY KEY CHECK(sequence>0),
    id BLOB NOT NULL UNIQUE CHECK(length(id)=16),
    digest BLOB NOT NULL CHECK(length(digest)=32),
    recorded_at_ms INTEGER NOT NULL,
    body BLOB NOT NULL CHECK(length(body)<=32768)
) STRICT;
