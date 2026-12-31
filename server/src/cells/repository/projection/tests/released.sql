-- Attribution tables of v2.0.0-alpha.2 to v2.0.0-alpha.4, and then those of
-- v2.0.0-alpha.1, each with a few rows of epoch 1.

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
INSERT INTO git_projection_layers VALUES (1, 0, 'a', 0, 1, 2, 'ready'), (2, 1, 'b', 1, 1, 1, 'importing');
INSERT INTO git_projection_epoch_layers VALUES (1, 0, 1), (1, 1, 2);
INSERT INTO git_projection_commits VALUES (1, 0, X'07', X'41', 0, X'', 1, 1);
INSERT INTO git_projection_nodes VALUES (1, 0, 0), (1, 1, 0), (2, 0, 1);
INSERT INTO git_projection_edges VALUES (1, 1, X'61', 1, 0), (2, 0, X'61', 1, 0);

CREATE TABLE git_epoch_commits (
    epoch_id INTEGER NOT NULL REFERENCES git_projection_epochs(epoch_id),
    ordinal INTEGER NOT NULL,
    commit_oid BLOB NOT NULL,
    author_name BLOB NOT NULL,
    author_time INTEGER NOT NULL,
    message_preview BLOB NOT NULL,
    PRIMARY KEY (epoch_id, ordinal),
    UNIQUE (epoch_id, commit_oid)
) STRICT, WITHOUT ROWID;
CREATE TABLE git_attribution_nodes (
    epoch_id INTEGER NOT NULL REFERENCES git_projection_epochs(epoch_id),
    node_hash BLOB NOT NULL,
    last_change_ordinal INTEGER,
    encoded_bytes INTEGER NOT NULL,
    PRIMARY KEY (epoch_id, node_hash)
) STRICT, WITHOUT ROWID;
CREATE TABLE git_attribution_edges (
    epoch_id INTEGER NOT NULL,
    parent_hash BLOB NOT NULL,
    component BLOB NOT NULL,
    child_hash BLOB NOT NULL,
    PRIMARY KEY (epoch_id, parent_hash, component),
    FOREIGN KEY (epoch_id, parent_hash) REFERENCES git_attribution_nodes(epoch_id, node_hash),
    FOREIGN KEY (epoch_id, child_hash) REFERENCES git_attribution_nodes(epoch_id, node_hash)
) STRICT, WITHOUT ROWID;
CREATE TABLE git_attribution_roots (
    epoch_id INTEGER NOT NULL REFERENCES git_projection_epochs(epoch_id),
    commit_ordinal INTEGER NOT NULL,
    root_hash BLOB NOT NULL,
    PRIMARY KEY (epoch_id, commit_ordinal),
    FOREIGN KEY (epoch_id, root_hash) REFERENCES git_attribution_nodes(epoch_id, node_hash)
) STRICT, WITHOUT ROWID;
INSERT INTO git_epoch_commits VALUES (1, 0, X'07', X'41', 0, X'');
INSERT INTO git_attribution_nodes VALUES (1, X'01', 0, 0), (1, X'02', 0, 0);
INSERT INTO git_attribution_edges VALUES (1, X'02', X'61', X'01');
INSERT INTO git_attribution_roots VALUES (1, 0, X'02');
