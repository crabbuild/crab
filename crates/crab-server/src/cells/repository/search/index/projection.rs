use super::*;
use crate::cells::repository::assignments;
use crate::cells::repository::collaboration::{Target, links, reactions};
use crate::cells::repository::{decode_label_ids, result_blob, result_text, result_u64_from_row};

pub(super) fn remove(context: &Transaction<'_>, id: u64) -> crate::cells::Result<()> {
    context.sql(&SqlBatch {
        statements: vec![
            statement(
                "DELETE FROM discussion_fts WHERE rowid = ?",
                vec![integer(id)?],
            ),
            statement(
                "DELETE FROM discussion_index WHERE rowid = ?",
                vec![integer(id)?],
            ),
        ],
    })?;
    Ok(())
}

pub(super) fn refresh(context: &Transaction<'_>, subject: Subject) -> crate::cells::Result<()> {
    let (table, comments, foreign, target) = match subject.kind {
        SubjectKind::Issue => (
            "repository_issues",
            "repository_issue_comments",
            "issue_number",
            Target::Issue {
                number: subject.number,
            },
        ),
        SubjectKind::Pull => (
            "repository_pulls",
            "repository_pull_comments",
            "pull_number",
            Target::Pull {
                number: subject.number,
            },
        ),
    };
    let query = format!(
        "SELECT title, body, state, label_ids, assignees, created_at_ms, updated_at_ms, author_issuer, author_subject FROM {table} WHERE number = ?"
    );
    let rows = context.sql(&SqlBatch {
        statements: vec![statement(&query, vec![integer(subject.number)?])],
    })?;
    let id = rowid(subject);
    let Some(row) = rows[0].rows.first() else {
        return remove(context, id);
    };
    let title = result_text(row, 0)?.to_lowercase();
    let source_body = result_text(row, 1)?;
    let body = source_body.to_lowercase();
    let state = result_u64_from_row(row, 2)?;
    let labels = decode_label_ids(result_blob(row, 3)?)?;
    let assignees = assignments::decode(result_blob(row, 4)?)?;
    let created = result_u64_from_row(row, 5)?;
    let updated = result_u64_from_row(row, 6)?;
    let issuer = result_text(row, 7)?;
    let subject_key = result_text(row, 8)?;
    let author_identity = super::super::people::identity(&issuer, &subject_key)?;
    let draft = subject.kind == SubjectKind::Pull
        && crate::cells::repository::pulls::readiness::load(context, subject.number)?
            == crate::cells::repository::PullReadiness::Draft;
    let counts = reactions::counts(context, target)?;
    let total = counts.values().try_fold(0u64, |total, count| {
        total
            .checked_add(*count)
            .filter(|total| *total <= MAX_NUMBER)
            .ok_or(crate::cells::Error::Invalid(
                "discussion reaction total exceeds its count range",
            ))
    })?;
    // Issue comment triggers have already applied this transaction's delta.
    // Pulls still use dirty markers. New and rebuilt documents have no prior
    // count, so those paths must read the canonical comments.
    let previous = if subject.kind == SubjectKind::Issue {
        context
            .query(
                "SELECT comments, title=?2 AND body=?3 FROM discussion_index WHERE rowid=?1",
                &[
                    integer(id)?,
                    SqlValue::Text(title.clone()),
                    SqlValue::Text(body.clone()),
                ],
            )?
            .rows
            .pop()
    } else {
        None
    };
    let (comments, reuse_text) = if let Some(row) = previous {
        (
            result_u64_from_row(&row, 0)?,
            result_u64_from_row(&row, 1)? == 1,
        )
    } else {
        let rows = context.sql(&SqlBatch {
            statements: vec![statement(
                &format!("SELECT COUNT(*) FROM {comments} WHERE {foreign} = ?"),
                vec![integer(subject.number)?],
            )],
        })?;
        (result_u64(&rows, 0, 0)?, false)
    };
    // Reviewer rows attach to canonical PRs and survive this replacement.
    // Tying them to these disposable documents would erase review relationships.
    if reuse_text {
        // FTS is contentless and independent of the disposable metadata rows.
        context.query(
            "DELETE FROM discussion_index WHERE rowid=?",
            &[integer(id)?],
        )?;
    } else {
        remove(context, id)?;
    }
    context.sql(&SqlBatch { statements: vec![statement(
        "INSERT INTO discussion_index(rowid, kind, number, state, draft, created_at_ms, updated_at_ms, title, body, comments, reactions) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        vec![integer(id)?, SqlValue::Integer(kind(subject.kind)), integer(subject.number)?, integer(state)?, SqlValue::Integer(i64::from(draft)), integer(created)?, integer(updated)?, SqlValue::Text(title.clone()), SqlValue::Text(body.clone()), integer(comments)?, integer(total)?],
    )] })?;
    let mut statements = Vec::with_capacity(labels.len() + assignees.len() + counts.len() + 1);
    if subject.kind == SubjectKind::Pull {
        let (base, head, merged) =
            crate::cells::repository::pulls::review_source(context, subject.number)?;
        super::super::reviews::teams::project(context, subject.number, id, &mut statements)?;
        // NULL identifies a link captured by a completed publication. Active
        // references follow the default branch supplied by the read handler.
        let binding = if state == 2 {
            SqlValue::Null
        } else {
            SqlValue::Text(base.clone())
        };
        for issue in links::projected_keywords(context, subject.number, &source_body, state == 2)? {
            statements.push(statement(
                "INSERT INTO discussion_index_closing_issues(document, issue, base_ref) VALUES (?, ?, ?)",
                vec![integer(id)?, integer(issue)?, binding.clone()],
            ));
        }
        statements.push(statement(
            "INSERT INTO discussion_index_pull_sources(document,base_ref,head_ref,merged_head_oid) VALUES (?,?,?,?)",
            vec![integer(id)?, SqlValue::Text(base), SqlValue::Blob(head.into_bytes()), merged.map_or(SqlValue::Null,SqlValue::Text)],
        ));
    }

    statements.push(statement(
        "INSERT INTO discussion_index_authors(document, identity) VALUES (?, ?)",
        vec![integer(id)?, SqlValue::Blob(author_identity.to_vec())],
    ));
    for label in labels {
        statements.push(statement(
            "INSERT INTO discussion_index_labels(document, label) VALUES (?, ?)",
            vec![integer(id)?, integer(label)?],
        ));
    }
    for assignee in assignees {
        statements.push(statement(
            "INSERT INTO discussion_index_assignees(document, actor, name, name_key) VALUES (?, ?, ?, ?)",
            vec![integer(id)?, SqlValue::Text(assignee.id.to_string()), SqlValue::Text(assignee.name.clone()), SqlValue::Text(assignee.name.to_lowercase())],
        ));
    }
    if let Some(milestone) =
        crate::cells::repository::collaboration::milestones::selected(context, subject)?
    {
        statements.push(statement(
            "INSERT INTO discussion_index_milestones(document, milestone) VALUES (?, ?)",
            vec![integer(id)?, integer(milestone)?],
        ));
    }
    for (kind, count) in counts {
        statements.push(statement(
            "INSERT INTO discussion_index_reaction_counts(document, kind, count) VALUES (?, ?, ?)",
            vec![
                integer(id)?,
                SqlValue::Text(kind.key().into()),
                integer(count)?,
            ],
        ));
    }
    if !reuse_text {
        statements.push(statement(
            "INSERT INTO discussion_fts(rowid, title, body) VALUES (?, ?, ?)",
            vec![integer(id)?, SqlValue::Text(title), SqlValue::Text(body)],
        ));
    }
    context.sql(&SqlBatch { statements })?;
    Ok(())
}

pub(in crate::cells::repository) fn issue_reaction(
    context: &Transaction<'_>,
    number: u64,
    reaction: reactions::Kind,
    count: u64,
) -> crate::cells::Result<()> {
    let id = integer(rowid(Subject {
        kind: SubjectKind::Issue,
        number,
    }))?;
    let key = SqlValue::Text(reaction.key().into());
    if count == 0 {
        context.query(
            "DELETE FROM discussion_index_reaction_counts WHERE document=? AND kind=?",
            &[id.clone(), key],
        )?;
    } else {
        context.query(
            "INSERT INTO discussion_index_reaction_counts(document,kind,count) VALUES (?,?,?)
             ON CONFLICT(document,kind) DO UPDATE SET count=excluded.count",
            &[id.clone(), key, integer(count)?],
        )?;
    }
    // Sum at most eight projected kinds. No issue body, comments or unrelated
    // metadata enter this mutation, and a missing document must abort it.
    let changed = context.query(
        "UPDATE discussion_index SET reactions=(
           SELECT COALESCE(SUM(count),0) FROM discussion_index_reaction_counts WHERE document=?1
         ) WHERE rowid=?1",
        &[id],
    )?;
    if changed.rows_affected != 1 {
        return Err(crate::cells::Error::Invalid(
            "indexed reaction target is missing",
        ));
    }
    invalidate_cursors(context)
}
