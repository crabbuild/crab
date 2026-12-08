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
-- One imported path-state layer. Its parent chain pins every positional node
-- reference and commit ordinal inside it; parent 0 marks the first position.
CREATE TABLE git_projection_layers (
    layer_id INTEGER PRIMARY KEY,
    parent_layer_id INTEGER NOT NULL,
    layer_hash TEXT NOT NULL,
    base_ordinal INTEGER NOT NULL,
    commit_count INTEGER NOT NULL,
    node_count INTEGER NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('importing', 'ready', 'collecting'))
) STRICT;
CREATE UNIQUE INDEX git_projection_layer_chain ON git_projection_layers(parent_layer_id, layer_hash) WHERE state <> 'collecting';
CREATE INDEX git_projection_layer_children ON git_projection_layers(parent_layer_id);
CREATE TABLE git_projection_epoch_layers (
    epoch_id INTEGER NOT NULL REFERENCES git_projection_epochs(epoch_id),
    position INTEGER NOT NULL,
    layer_id INTEGER NOT NULL REFERENCES git_projection_layers(layer_id),
    PRIMARY KEY (epoch_id, position)
) STRICT, WITHOUT ROWID;
CREATE INDEX git_projection_layer_epochs ON git_projection_epoch_layers(layer_id, epoch_id);
-- Cross-layer references (root, child) carry no foreign key: SQLite would
-- scan every edge to check each deleted node. Sealing proves them instead.
CREATE TABLE git_projection_commits (
    layer_id INTEGER NOT NULL REFERENCES git_projection_layers(layer_id),
    ordinal INTEGER NOT NULL,
    commit_oid BLOB NOT NULL,
    author_name BLOB NOT NULL,
    author_time INTEGER NOT NULL,
    message_preview BLOB NOT NULL,
    root_layer INTEGER NOT NULL,
    root_node INTEGER NOT NULL,
    PRIMARY KEY (layer_id, ordinal)
) STRICT, WITHOUT ROWID;
CREATE INDEX git_projection_commit_oids ON git_projection_commits(commit_oid);
CREATE TABLE git_projection_nodes (
    layer_id INTEGER NOT NULL REFERENCES git_projection_layers(layer_id),
    node INTEGER NOT NULL,
    last_change_ordinal INTEGER,
    PRIMARY KEY (layer_id, node)
) STRICT, WITHOUT ROWID;
CREATE TABLE git_projection_edges (
    layer_id INTEGER NOT NULL REFERENCES git_projection_layers(layer_id),
    node INTEGER NOT NULL,
    component BLOB NOT NULL,
    child_layer INTEGER NOT NULL,
    child_node INTEGER NOT NULL,
    PRIMARY KEY (layer_id, node, component)
) STRICT, WITHOUT ROWID;
