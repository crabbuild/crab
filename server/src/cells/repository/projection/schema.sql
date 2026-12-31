CREATE TABLE git_projection_epochs (
    epoch_id INTEGER PRIMARY KEY,
    state TEXT NOT NULL CHECK (state IN ('building', 'ready', 'superseded', 'collecting')),
    source_token TEXT NOT NULL,
    manifest_generation INTEGER NOT NULL,
    manifest_etag TEXT NOT NULL,
    journal_state_digest TEXT NOT NULL,
    pack_index_hash TEXT NOT NULL,
    git_validation_digest TEXT NOT NULL,
    commit_graph_hash TEXT,
    path_state_hash TEXT,
    head_ref BLOB NOT NULL,
    started_at_ms INTEGER NOT NULL,
    verified_at_ms INTEGER
) STRICT;
CREATE UNIQUE INDEX git_projection_source ON git_projection_epochs(source_token) WHERE state <> 'collecting';
CREATE TABLE git_projection_state (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    ready_epoch INTEGER,
    desired_source_token TEXT,
    desired_manifest_generation INTEGER,
    desired_manifest_etag TEXT,
    desired_journal_digest TEXT,
    last_probe_at_ms INTEGER NOT NULL DEFAULT 0,
    next_probe_at_ms INTEGER NOT NULL DEFAULT 0,
    last_error_code TEXT,
    FOREIGN KEY (ready_epoch) REFERENCES git_projection_epochs(epoch_id)
) STRICT;
INSERT INTO git_projection_state(singleton) VALUES (1);
CREATE TABLE git_projection_refs (
    epoch_id INTEGER NOT NULL REFERENCES git_projection_epochs(epoch_id),
    name BLOB NOT NULL,
    target_oid BLOB NOT NULL,
    peeled_oid BLOB,
    PRIMARY KEY (epoch_id, name)
) STRICT, WITHOUT ROWID;
