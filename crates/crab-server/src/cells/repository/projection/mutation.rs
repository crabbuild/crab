use super::*;

/// The epochs collection retains: the selected epoch, the two most recently
/// verified ones, and active builds.
const KEPT_EPOCHS: &str = "WITH keep(epoch_id) AS (SELECT ready_epoch FROM git_projection_state WHERE ready_epoch IS NOT NULL UNION SELECT epoch_id FROM (SELECT epoch_id FROM git_projection_epochs WHERE state='ready' ORDER BY verified_at_ms DESC, epoch_id DESC LIMIT 2) UNION SELECT epoch_id FROM git_projection_epochs WHERE state='building')";
/// Most rows that one collection step deletes, so that it holds the Cell briefly.
pub(super) const COLLECTION_BATCH: usize = 2 * 1024;

pub(super) fn begin(
    context: &Transaction<'_>,
    source: &SourceIdentity,
) -> crate::cells::Result<ProjectionAck> {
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
                return Ok(ProjectionAck::Building { epoch_id });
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
    update_probe_state(context, source)?;
    Ok(ProjectionAck::Building { epoch_id })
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

pub(super) fn promote(
    context: &Transaction<'_>,
    epoch_id: u64,
    source: &SourceIdentity,
) -> crate::cells::Result<()> {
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

pub(super) fn collection_pending(context: &Transaction<'_>) -> crate::cells::Result<bool> {
    Ok(retired::table(context)?.is_some() || collection_epoch(context)?.is_some())
}

/// Run one collection step and report whether retired rows remain.
///
/// A step drops one table of a released version, or deletes at most
/// `COLLECTION_BATCH` rows, so one Cell write can retire several small epochs.
pub(super) fn collect(context: &Transaction<'_>) -> crate::cells::Result<bool> {
    // Epochs wait for the released tables, whose rows refer to them.
    if let Some(table) = retired::table(context)? {
        context.query(&format!("DROP TABLE {table}"), &[])?;
        return collection_pending(context);
    }
    let mut budget = COLLECTION_BATCH;
    while budget > 0
        && let Some(epoch) = collection_epoch(context)?
    {
        budget = retire(context, epoch, budget)?;
    }
    collection_pending(context)
}

/// Seal an epoch, then spend up to `budget` deletions on its refs and finally
/// the epoch itself; return the unspent budget.
fn retire(context: &Transaction<'_>, epoch: u64, budget: usize) -> crate::cells::Result<usize> {
    context.query(
        "UPDATE git_projection_epochs SET state='collecting' WHERE epoch_id=?",
        &[integer(epoch)?],
    )?;
    let names = context
        .query(
            &format!(
                "SELECT name FROM git_projection_refs WHERE epoch_id=? ORDER BY name LIMIT {budget}"
            ),
            &[integer(epoch)?],
        )?
        .rows;
    // SQLite 3.45 can scan an owner range for a tuple-IN DELETE. Complete
    // point keys keep the work bound independent of the remaining rows.
    for name in &names {
        let mut key = vec![integer(epoch)?];
        key.extend(name.iter().cloned());
        context.query(
            "DELETE FROM git_projection_refs WHERE epoch_id=? AND name=?",
            &key,
        )?;
    }
    if names.len() == budget {
        return Ok(0);
    }
    context.query(
        "DELETE FROM git_projection_epochs WHERE epoch_id=?",
        &[integer(epoch)?],
    )?;
    Ok(budget - names.len() - 1)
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
