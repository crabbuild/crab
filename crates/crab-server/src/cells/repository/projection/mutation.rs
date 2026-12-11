use super::*;

/// The epochs collection retains: the selected epoch, the two most recently
/// verified ones, and active builds.
const KEPT_EPOCHS: &str = "WITH keep(epoch_id) AS (SELECT ready_epoch FROM git_projection_state WHERE ready_epoch IS NOT NULL UNION SELECT epoch_id FROM (SELECT epoch_id FROM git_projection_epochs WHERE state='ready' ORDER BY verified_at_ms DESC, epoch_id DESC LIMIT 2) UNION SELECT epoch_id FROM git_projection_epochs WHERE state='building')";
/// One collection step deletes no more rows than one layer batch may insert,
/// so reclamation holds the Cell no longer than an import does.
pub(super) const COLLECTION_BATCH: usize = super::MAX_BATCH_EDGES;

pub(super) fn begin(
    context: &Transaction<'_>,
    source: &SourceIdentity,
    layers: &[LayerKey],
) -> crate::cells::Result<ProjectionAck> {
    validate_layers(source, layers)?;
    let existing = context.query(
        "SELECT epoch_id, state FROM git_projection_epochs WHERE source_token = ? AND state <> 'collecting'",
        &[text(&source.source_token)],
    )?;
    if let Some(row) = existing.rows.first() {
        let epoch_id = optional_u64(row, 0)?
            .ok_or(crate::cells::Error::Invalid("projection epoch is invalid"))?;
        match result_text(row, 1)?.as_str() {
            "ready" => {
                context.query(
                    "UPDATE git_projection_state SET ready_epoch = ? WHERE singleton = 1",
                    &[integer(epoch_id)?],
                )?;
                update_probe_state(context, source)?;
                return Ok(ProjectionAck::Ready {
                    pending: collection_pending(context)?,
                });
            }
            "building" => {
                update_probe_state(context, source)?;
                return Ok(ProjectionAck::Building {
                    epoch_id,
                    layers: slots(context, epoch_id, layers)?,
                });
            }
            // A retired epoch may already be partially reclaimed. Seal it and
            // allocate another epoch instead of reviving incomplete rows.
            _ => {
                context.query(
                    "UPDATE git_projection_epochs SET state='collecting' WHERE epoch_id=?",
                    &[integer(epoch_id)?],
                )?;
            }
        }
    }
    context.query(
        "UPDATE git_projection_epochs SET state = 'superseded' WHERE state = 'building' AND source_token <> ?",
        &[text(&source.source_token)],
    )?;
    let epoch_id = next_id(
        context,
        "SELECT COALESCE(MAX(epoch_id), 0) FROM git_projection_epochs",
    )?;
    context.query(
        "INSERT INTO git_projection_epochs(epoch_id, state, source_token, manifest_generation, manifest_etag, journal_state_digest, pack_index_hash, git_validation_digest, commit_graph_hash, path_state_hash, head_ref, started_at_ms) VALUES (?, 'building', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        &[
            integer(epoch_id)?,
            text(&source.source_token),
            integer(source.manifest_generation)?,
            text(&source.manifest_etag),
            text(&source.journal_state_digest),
            text(&source.pack_index_hash),
            text(&source.git_validation_digest),
            optional_text_value(source.commit_graph_hash.as_deref()),
            optional_text_value(source.path_state_hash.as_deref()),
            SqlValue::Blob(source.head_ref.clone()),
            integer(now(context)?)?,
        ],
    )?;
    // Equal hashes under the same parent chain are byte-identical layers with
    // identical positional references, so their rows can be shared. Rows that
    // collection has started on are never matched.
    let mut parent = 0;
    let mut next = None;
    for (position, key) in layers.iter().enumerate() {
        let found = context.query(
            "SELECT layer_id, base_ordinal, commit_count, node_count FROM git_projection_layers WHERE parent_layer_id = ? AND layer_hash = ? AND state <> 'collecting'",
            &[integer(parent)?, text(&key.hash)],
        )?;
        let layer_id = match found.rows.first() {
            Some(row) => {
                if [
                    result_i64(row, 1)?,
                    result_i64(row, 2)?,
                    result_i64(row, 3)?,
                ] != [key.base_ordinal, key.commit_count, key.node_count].map(i64::from)
                {
                    return Err(crate::cells::Error::Invalid(
                        "projection layer identity changed",
                    ));
                }
                optional_u64(row, 0)?
                    .ok_or(crate::cells::Error::Invalid("projection layer is invalid"))?
            }
            None => {
                let layer_id = match next {
                    Some(layer_id) => layer_id,
                    None => next_id(
                        context,
                        "SELECT COALESCE(MAX(layer_id), 0) FROM git_projection_layers",
                    )?,
                };
                next = Some(layer_id + 1);
                context.query(
                    "INSERT INTO git_projection_layers(layer_id, parent_layer_id, layer_hash, base_ordinal, commit_count, node_count, state) VALUES (?, ?, ?, ?, ?, ?, 'importing')",
                    &[
                        integer(layer_id)?,
                        integer(parent)?,
                        text(&key.hash),
                        integer(u64::from(key.base_ordinal))?,
                        integer(u64::from(key.commit_count))?,
                        integer(u64::from(key.node_count))?,
                    ],
                )?;
                layer_id
            }
        };
        context.query(
            "INSERT INTO git_projection_epoch_layers(epoch_id, position, layer_id) VALUES (?, ?, ?)",
            &[
                integer(epoch_id)?,
                integer(position as u64)?,
                integer(layer_id)?,
            ],
        )?;
        parent = layer_id;
    }
    update_probe_state(context, source)?;
    Ok(ProjectionAck::Building {
        epoch_id,
        layers: slots(context, epoch_id, layers)?,
    })
}

fn validate_layers(source: &SourceIdentity, layers: &[LayerKey]) -> crate::cells::Result<()> {
    if layers.len() > crab_metadata::path_state::MAX_LAYERS_BEFORE_COMPACTION
        || (source.path_state_hash.is_none() && !layers.is_empty())
    {
        return Err(crate::cells::Error::Invalid(
            "projection layer list is out of bounds",
        ));
    }
    let mut next = 0u32;
    for layer in layers {
        if layer.hash.len() != 64
            || !layer
                .hash
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            || layer.base_ordinal != next
            || layer.commit_count == 0
            || layer.node_count == 0
        {
            return Err(crate::cells::Error::Invalid(
                "projection layer key is invalid",
            ));
        }
        next = next
            .checked_add(layer.commit_count)
            .ok_or(crate::cells::Error::Invalid(
                "projection layer ordinals overflow",
            ))?;
    }
    Ok(())
}

/// Report each position's layer, checking that a resumed epoch has the same chain.
fn slots(
    context: &Transaction<'_>,
    epoch_id: u64,
    layers: &[LayerKey],
) -> crate::cells::Result<Vec<LayerSlot>> {
    let rows = context
        .query(
            "SELECT m.layer_id, l.state, l.layer_hash FROM git_projection_epoch_layers m JOIN git_projection_layers l ON l.layer_id = m.layer_id WHERE m.epoch_id = ? ORDER BY m.position",
            &[integer(epoch_id)?],
        )?
        .rows;
    if rows.len() != layers.len() {
        return Err(crate::cells::Error::Invalid(
            "projection epoch layers differ from its source",
        ));
    }
    rows.iter()
        .zip(layers)
        .map(|(row, key)| {
            if result_text(row, 2)? != key.hash {
                return Err(crate::cells::Error::Invalid(
                    "projection epoch layers differ from its source",
                ));
            }
            Ok(LayerSlot {
                layer_id: optional_u64(row, 0)?
                    .ok_or(crate::cells::Error::Invalid("projection layer is invalid"))?,
                ready: result_text(row, 1)? == "ready",
            })
        })
        .collect()
}

fn update_probe_state(
    context: &Transaction<'_>,
    source: &SourceIdentity,
) -> crate::cells::Result<()> {
    let now = now(context)?;
    context.query(
        "UPDATE git_projection_state SET desired_source_token = ?, desired_manifest_generation = ?, desired_manifest_etag = ?, desired_journal_digest = ?, last_probe_at_ms = ?, next_probe_at_ms = ? WHERE singleton = 1",
        &[
            text(&source.source_token),
            integer(source.manifest_generation)?,
            text(&source.manifest_etag),
            text(&source.journal_state_digest),
            integer(now)?,
            integer(now)?,
        ],
    )?;
    Ok(())
}

pub(super) fn apply_refs(
    context: &Transaction<'_>,
    epoch_id: u64,
    rows: &[RefRow],
) -> crate::cells::Result<()> {
    let mut statements = Vec::with_capacity(rows.len());
    for row in rows {
        statements.push(statement(
            "INSERT OR REPLACE INTO git_projection_refs(epoch_id, name, target_oid, peeled_oid) VALUES (?, ?, ?, ?)",
            vec![
                integer(epoch_id)?,
                SqlValue::Blob(row.name.clone()),
                SqlValue::Blob(row.target_oid.clone()),
                row.peeled_oid
                    .clone()
                    .map_or(SqlValue::Null, SqlValue::Blob),
            ],
        ));
    }
    execute_statements(context, statements)
}

/// One member of an epoch's layer chain, in position order.
struct Member {
    layer_id: u64,
    ready: bool,
    base_ordinal: u64,
    commit_count: u64,
    node_count: u64,
}

fn members(context: &Transaction<'_>, epoch_id: u64) -> crate::cells::Result<Vec<Member>> {
    context
        .query(
            "SELECT m.layer_id, l.state, l.base_ordinal, l.commit_count, l.node_count FROM git_projection_epoch_layers m JOIN git_projection_layers l ON l.layer_id = m.layer_id WHERE m.epoch_id = ? ORDER BY m.position",
            &[integer(epoch_id)?],
        )?
        .rows
        .iter()
        .map(|row| {
            let number = |column| {
                optional_u64(row, column)?
                    .ok_or(crate::cells::Error::Invalid("projection layer is invalid"))
            };
            Ok(Member {
                layer_id: number(0)?,
                ready: result_text(row, 1)? == "ready",
                base_ordinal: number(2)?,
                commit_count: number(3)?,
                node_count: number(4)?,
            })
        })
        .collect()
}

/// Locate a referenced node in the importing layer or one of its ancestors.
fn referenced(
    members: &[Member],
    position: usize,
    layer_id: u64,
    node: u32,
) -> crate::cells::Result<usize> {
    let index = members[..=position]
        .iter()
        .position(|member| member.layer_id == layer_id)
        .ok_or(crate::cells::Error::Invalid(
            "projection reference leaves its layer chain",
        ))?;
    if u64::from(node) >= members[index].node_count {
        return Err(crate::cells::Error::Invalid(
            "projection reference is out of bounds",
        ));
    }
    Ok(index)
}

pub(super) fn apply_layer(
    context: &Transaction<'_>,
    epoch_id: u64,
    batch: &LayerBatch,
) -> crate::cells::Result<()> {
    let members = members(context, epoch_id)?;
    let position = members
        .iter()
        .position(|member| member.layer_id == batch.layer_id)
        .ok_or(crate::cells::Error::Invalid(
            "projection layer is not part of its epoch",
        ))?;
    let layer = &members[position];
    if layer.ready {
        return Err(crate::cells::Error::Invalid(
            "projection layer is already sealed",
        ));
    }
    let ordinals = layer.base_ordinal..layer.base_ordinal + layer.commit_count;
    let mut statements =
        Vec::with_capacity(batch.nodes.len() + batch.edges.len() + batch.commits.len());
    // Rows are a pure function of the verified layer bytes and their chain,
    // so a resumed or repeated import inserts each row at most once.
    for row in &batch.nodes {
        if u64::from(row.node) >= layer.node_count
            || row
                .last_change_ordinal
                .is_some_and(|ordinal| u64::from(ordinal) >= ordinals.end)
        {
            return Err(crate::cells::Error::Invalid(
                "projection node is out of bounds",
            ));
        }
        statements.push(statement(
            "INSERT OR IGNORE INTO git_projection_nodes(layer_id, node, last_change_ordinal) VALUES (?, ?, ?)",
            vec![
                integer(layer.layer_id)?,
                integer(u64::from(row.node))?,
                row.last_change_ordinal
                    .map_or(SqlValue::Null, |value| SqlValue::Integer(i64::from(value))),
            ],
        ));
    }
    for row in &batch.edges {
        let child = referenced(&members, position, row.child_layer, row.child_node)?;
        if u64::from(row.node) >= layer.node_count
            || (child == position && row.child_node >= row.node)
            || row.component.is_empty()
            || row.component.iter().any(|byte| matches!(byte, 0 | b'/'))
        {
            return Err(crate::cells::Error::Invalid(
                "projection edge is out of bounds or cyclic",
            ));
        }
        statements.push(statement(
            "INSERT OR IGNORE INTO git_projection_edges(layer_id, node, component, child_layer, child_node) VALUES (?, ?, ?, ?, ?)",
            vec![
                integer(layer.layer_id)?,
                integer(u64::from(row.node))?,
                SqlValue::Blob(row.component.clone()),
                integer(row.child_layer)?,
                integer(u64::from(row.child_node))?,
            ],
        ));
    }
    for row in &batch.commits {
        referenced(&members, position, row.root_layer, row.root_node)?;
        if !ordinals.contains(&u64::from(row.ordinal)) || row.oid.len() != 20 {
            return Err(crate::cells::Error::Invalid(
                "projection commit is out of bounds",
            ));
        }
        statements.push(statement(
            "INSERT OR IGNORE INTO git_projection_commits(layer_id, ordinal, commit_oid, author_name, author_time, message_preview, root_layer, root_node) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            vec![
                integer(layer.layer_id)?,
                integer(u64::from(row.ordinal))?,
                SqlValue::Blob(row.oid.clone()),
                SqlValue::Blob(row.author_name.clone()),
                SqlValue::Integer(row.author_time),
                SqlValue::Blob(row.message_preview.clone()),
                integer(row.root_layer)?,
                integer(u64::from(row.root_node))?,
            ],
        ));
    }
    execute_statements(context, statements)?;
    let Some(seal) = batch.seal else {
        return Ok(());
    };
    // Bounds checks plus exact counts prove every node and commit index is
    // present. A ready parent makes every ancestor ready, so all references
    // of a sealed layer resolve without cross-layer foreign keys.
    if position > 0 && !members[position - 1].ready {
        return Err(crate::cells::Error::Invalid(
            "projection layer parent is not sealed",
        ));
    }
    let count = |table: &str| {
        result_u64(
            &[context.query(
                &format!("SELECT COUNT(*) FROM {table} WHERE layer_id = ?"),
                &[integer(layer.layer_id)?],
            )?],
            0,
            0,
        )
    };
    if [
        count("git_projection_commits")?,
        count("git_projection_nodes")?,
        count("git_projection_edges")?,
    ] != [layer.commit_count, layer.node_count, seal.edges]
        || u64::from(seal.commits) != layer.commit_count
        || u64::from(seal.nodes) != layer.node_count
    {
        return Err(crate::cells::Error::Invalid(
            "projection layer is incomplete",
        ));
    }
    context.query(
        "UPDATE git_projection_layers SET state = 'ready' WHERE layer_id = ? AND state = 'importing'",
        &[integer(layer.layer_id)?],
    )?;
    Ok(())
}

pub(super) fn promote(
    context: &Transaction<'_>,
    epoch_id: u64,
    source: &SourceIdentity,
) -> crate::cells::Result<()> {
    if members(context, epoch_id)?
        .iter()
        .any(|member| !member.ready)
    {
        return Err(crate::cells::Error::Invalid(
            "projection epoch has unsealed layers",
        ));
    }
    let result = context.query(
        "UPDATE git_projection_epochs SET state = 'ready', verified_at_ms = ? WHERE epoch_id = ? AND source_token = ? AND state = 'building'",
        &[
            integer(now(context)?)?,
            integer(epoch_id)?,
            text(&source.source_token),
        ],
    )?;
    if result.rows_affected != 1 {
        return Err(crate::cells::Error::Invalid(
            "projection epoch cannot be promoted",
        ));
    }
    context.query(
        "UPDATE git_projection_state SET ready_epoch = ?, last_error_code = NULL WHERE singleton = 1",
        &[integer(epoch_id)?],
    )?;
    Ok(())
}

pub(super) fn supersede(context: &Transaction<'_>, epoch_id: u64) -> crate::cells::Result<()> {
    context.query(
        "UPDATE git_projection_epochs SET state = 'superseded' WHERE epoch_id = ? AND state = 'building'",
        &[integer(epoch_id)?],
    )?;
    Ok(())
}

fn collection_epoch(context: &Transaction<'_>) -> crate::cells::Result<Option<u64>> {
    first_id(context.query(
        &format!("{KEPT_EPOCHS} SELECT epoch_id FROM git_projection_epochs WHERE state='collecting' OR epoch_id NOT IN (SELECT epoch_id FROM keep) ORDER BY (state='collecting') DESC, epoch_id LIMIT 1"),
        &[],
    )?)
}

/// A layer is retired once no epoch lists it and no layer builds on it, so
/// layers leave children first and every reference outlives its referrers.
fn collection_layer(context: &Transaction<'_>) -> crate::cells::Result<Option<u64>> {
    first_id(context.query(
        "SELECT layer_id FROM git_projection_layers l WHERE state='collecting' OR (NOT EXISTS (SELECT 1 FROM git_projection_epoch_layers m WHERE m.layer_id=l.layer_id) AND NOT EXISTS (SELECT 1 FROM git_projection_layers c WHERE c.parent_layer_id=l.layer_id)) ORDER BY (state='collecting') DESC, layer_id DESC LIMIT 1",
        &[],
    )?)
}

pub(super) fn collection_pending(context: &Transaction<'_>) -> crate::cells::Result<bool> {
    Ok(collection_epoch(context)?.is_some() || collection_layer(context)?.is_some())
}

/// An owner table and the tables keyed by its id, drained in order before it.
struct Owner {
    table: &'static str,
    key: &'static str,
    rows: &'static [(&'static str, &'static str)],
}

const EPOCH: Owner = Owner {
    table: "git_projection_epochs",
    key: "epoch_id",
    rows: &[
        ("git_projection_refs", "name"),
        ("git_projection_epoch_layers", "position"),
    ],
};

const LAYER: Owner = Owner {
    table: "git_projection_layers",
    key: "layer_id",
    rows: &[
        ("git_projection_edges", "node,component"),
        ("git_projection_commits", "ordinal"),
        ("git_projection_nodes", "node"),
    ],
};

/// Run one bounded collection step and report whether retired rows remain.
///
/// A step spends at most `COLLECTION_BATCH` row deletions across owners, so
/// one Cell write can retire several small epochs or layers.
pub(super) fn collect(context: &Transaction<'_>) -> crate::cells::Result<bool> {
    let mut budget = COLLECTION_BATCH;
    while budget > 0 {
        // Epochs go first: retiring one releases the layers only it listed.
        let (owner, id) = if let Some(epoch) = collection_epoch(context)? {
            (&EPOCH, epoch)
        } else if let Some(layer) = collection_layer(context)? {
            (&LAYER, layer)
        } else {
            return Ok(false);
        };
        budget = retire(context, owner, id, budget)?;
    }
    collection_pending(context)
}

/// Seal an owner, then spend up to `budget` deletions on its rows and finally
/// the owner row; return the unspent budget.
fn retire(
    context: &Transaction<'_>,
    owner: &Owner,
    id: u64,
    mut budget: usize,
) -> crate::cells::Result<usize> {
    context.query(
        &format!(
            "UPDATE {} SET state='collecting' WHERE {}=?",
            owner.table, owner.key
        ),
        &[integer(id)?],
    )?;
    for (table, columns) in owner.rows {
        budget = drain(context, table, owner.key, columns, id, budget)?;
        if budget == 0 {
            return Ok(0);
        }
    }
    context.query(
        &format!("DELETE FROM {} WHERE {}=?", owner.table, owner.key),
        &[integer(id)?],
    )?;
    Ok(budget - 1)
}

/// Delete up to `budget` of an owner's rows; return the unspent budget.
fn drain(
    context: &Transaction<'_>,
    table: &str,
    owner: &str,
    columns: &str,
    id: u64,
    budget: usize,
) -> crate::cells::Result<usize> {
    let rows = context
        .query(
            &format!(
                "SELECT {columns} FROM {table} WHERE {owner}=? ORDER BY {columns} LIMIT {budget}"
            ),
            &[integer(id)?],
        )?
        .rows;
    // SQLite 3.45 can scan an owner range for a tuple-IN DELETE. Complete
    // point keys keep the work bound independent of the remaining rows.
    let keys = columns
        .split(',')
        .map(|column| format!(" AND {column}=?"))
        .collect::<String>();
    let delete = format!("DELETE FROM {table} WHERE {owner}=?{keys}");
    for row in &rows {
        let mut parameters = vec![integer(id)?];
        parameters.extend(row.iter().cloned());
        context.query(&delete, &parameters)?;
    }
    Ok(budget - rows.len())
}

fn first_id(result: SqlResultSet) -> crate::cells::Result<Option<u64>> {
    result
        .rows
        .first()
        .map(|row| optional_u64(row, 0))
        .transpose()
        .map(Option::flatten)
}

fn next_id(context: &Transaction<'_>, sql: &str) -> crate::cells::Result<u64> {
    result_u64(&[context.query(sql, &[])?], 0, 0)?
        .checked_add(1)
        .ok_or(crate::cells::Error::Invalid(
            "projection identifier is exhausted",
        ))
}

fn now(context: &Transaction<'_>) -> crate::cells::Result<u64> {
    u64::try_from(context.now_ms())
        .map_err(|_| crate::cells::Error::Invalid("projection timestamp is negative"))
}
