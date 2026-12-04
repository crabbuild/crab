CREATE TABLE organization_membership_control (
    actor BLOB PRIMARY KEY REFERENCES organization_members(actor),
    manual_epoch INTEGER CHECK(manual_epoch BETWEEN 1 AND 9007199254740991),
    removed_version INTEGER CHECK(removed_version BETWEEN 1 AND 9007199254740991)
) STRICT, WITHOUT ROWID;
CREATE TABLE organization_membership_bindings (
    generation BLOB PRIMARY KEY CHECK(length(generation)=16),
    team BLOB NOT NULL REFERENCES organization_teams(id),
    active INTEGER NOT NULL CHECK(active IN (0,1)),
    enrollment INTEGER NOT NULL CHECK(enrollment IN (0,1)),
    binding BLOB NOT NULL,
    applied_revision INTEGER CHECK(applied_revision BETWEEN 1 AND 9007199254740991),
    pending_revision INTEGER CHECK(pending_revision BETWEEN 1 AND 9007199254740991),
    pending_digest BLOB CHECK(pending_digest IS NULL OR length(pending_digest)=32),
    cursor BLOB CHECK(cursor IS NULL OR length(cursor)=16),
    previous_generation BLOB CHECK(previous_generation IS NULL OR length(previous_generation)=16),
    CHECK((pending_revision IS NULL)=(pending_digest IS NULL))
) STRICT, WITHOUT ROWID;
CREATE UNIQUE INDEX organization_membership_team_binding ON organization_membership_bindings(team) WHERE active=1;
CREATE TABLE organization_membership_sources (
    generation BLOB NOT NULL REFERENCES organization_membership_bindings(generation),
    actor BLOB NOT NULL CHECK(length(actor)=16),
    desired INTEGER NOT NULL CHECK(desired IN (0,1)),
    membership_epoch INTEGER CHECK(membership_epoch BETWEEN 1 AND 9007199254740991),
    PRIMARY KEY(generation,actor)
) STRICT, WITHOUT ROWID;
CREATE INDEX organization_membership_desired_sources ON organization_membership_sources(generation,actor) WHERE desired=1;
CREATE INDEX organization_membership_actor_sources ON organization_membership_sources(actor,generation) WHERE desired=1;
CREATE TABLE organization_membership_projection_receipts (
    generation BLOB NOT NULL CHECK(length(generation)=16),
    revision INTEGER NOT NULL CHECK(revision BETWEEN 1 AND 9007199254740991),
    cursor BLOB NOT NULL CHECK(length(cursor)=16),
    digest BLOB NOT NULL CHECK(length(digest)=32),
    decision_digest BLOB NOT NULL CHECK(length(decision_digest)=32),
    outcome BLOB NOT NULL,
    PRIMARY KEY(generation,revision,cursor)
) STRICT, WITHOUT ROWID;
