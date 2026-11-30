use crate::cells::{
    Result,
    application::{SqlValue, Transaction},
    repository::{RepositoryActor, actors, integer},
};

pub(in crate::cells::repository) fn reviewed(
    context: &Transaction<'_>,
    pull: u64,
    number: u64,
    author: &RepositoryActor,
) -> Result<()> {
    let identity = actors::identity(author.authority)?;
    context.query("INSERT INTO discussion_index_reviewers(pull, identity, reviewed, requested, review_number) VALUES (?, ?, 1, 0, ?) ON CONFLICT(pull, identity) DO UPDATE SET reviewed = 1, requested = 0, review_number = excluded.review_number", &[integer(pull)?, SqlValue::Blob(identity.to_vec()), integer(number)?])?;
    Ok(())
}
pub(in crate::cells::repository) fn requested(
    context: &Transaction<'_>,
    pull: u64,
    author: &RepositoryActor,
    requested: bool,
    request_id: &str,
) -> Result<()> {
    let identity = actors::identity(author.authority)?;
    let id = request_id.to_owned();
    let values = [integer(pull)?, SqlValue::Blob(identity.to_vec())];
    if requested {
        context.query("INSERT INTO discussion_index_reviewers(pull, identity, reviewed, requested, request_id) VALUES (?, ?, 0, 1, ?) ON CONFLICT(pull, identity) DO UPDATE SET requested = 1, request_id = excluded.request_id", &[values[0].clone(), values[1].clone(), SqlValue::Text(id)])?;
    } else {
        context.query(
            "UPDATE discussion_index_reviewers SET requested = 0, request_id = ? WHERE pull = ? AND identity = ?",
            &[SqlValue::Text(id), values[0].clone(), values[1].clone()],
        )?;
        context.query("DELETE FROM discussion_index_reviewers WHERE pull = ? AND identity = ? AND reviewed = 0 AND requested = 0", &values)?;
    }
    Ok(())
}
