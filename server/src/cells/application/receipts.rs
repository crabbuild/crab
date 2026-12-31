//! Resolve replay before fresh work. All receipt SQL runs in the caller's
//! transaction so a rejected savepoint can still have a durable reply.
use super::{
    Address, Error, MAX_RESULT_BYTES, MutationIdentity, MutationResult, OperationId, Reply,
    Request, Result, SqlBatch, SqlStatement, SqlValue, Transaction, Value, catalog, repository,
    xet_index,
};

const MAX_RETRY_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;

pub(super) fn execute(
    context: &mut Transaction<'_>,
    request: Request,
    identity: MutationIdentity,
    prune: bool,
    dispatch: impl FnOnce(&mut Transaction<'_>, Request) -> Result<MutationResult<Value>>,
) -> Result<Reply> {
    let target = request.target;
    if identity.expires_at_ms <= identity.issued_at_ms
        || identity.expires_at_ms.saturating_sub(identity.issued_at_ms) > MAX_RETRY_WINDOW_MS
        || identity.issued_at_ms > context.now_ms().saturating_add(30_000)
    {
        return Err(Error::Invalid("Cell command lifetime is invalid"));
    }
    let receipts = match request.target {
        // The log knows a repeated append by the receipts of its pushes. Another one
        // here would add several pages to every push.
        Address::Repository(_) if request.operation == repository::git_log::Append::ID => None,
        _ => Some(command_receipts(request.target)),
    };
    let receipt = match receipts {
        Some(receipts) => {
            let payload = serde_json::to_vec(&(
                request.operation,
                identity.issued_at_ms,
                identity.expires_at_ms,
                &request.input,
            ))?;
            let digest = blake3::hash(&payload);
            if let Some(reply) = replay(context, receipts, identity, &digest, prune)? {
                return Ok(reply);
            }
            Some((receipts, digest))
        }
        None => None,
    };
    // Replay precedes expiry and archive checks; fresh expired IDs never execute.
    if identity.expires_at_ms <= context.now_ms() {
        return Err(Error::Expired);
    }
    let result = context.apply(|application| dispatch(application, request))?;
    let (rejected, output) = match result {
        MutationResult::Success(value) => (false, value),
        MutationResult::Rejected(value) => (true, value),
    };
    let reply = Reply {
        revision: revision(context, target)?,
        rejected,
        output,
    };
    let Some((receipts, digest)) = receipt else {
        return Ok(reply);
    };
    let bytes = serde_json::to_vec(&reply)?;
    if bytes.len() > MAX_RESULT_BYTES {
        return Err(Error::Invalid("Cell command output exceeds its byte limit"));
    }
    context.storage.sql_cursor(
        &format!("INSERT INTO {receipts}(request_id, digest, expires_at_ms, reply) VALUES (?, ?, ?, ?)"),
        &[SqlValue::Blob(identity.request_id.as_bytes().to_vec()), SqlValue::Blob(digest.as_bytes().to_vec()), SqlValue::Integer(identity.expires_at_ms), SqlValue::Blob(bytes)],
    ).map_err(Error::sdk)?;
    Ok(reply)
}

/// Table with the receipts of the commands that one kind of Cell ran.
fn command_receipts(target: Address) -> &'static str {
    match target {
        Address::Repository(_) => "repository_command_receipts",
        Address::ActionRun(_) => "action_run_receipts",
        Address::AgentSession(_) => "agent_session_receipts",
        Address::Directory => "directory_command_receipts",
        Address::Organization(_) => "organization_command_receipts",
        Address::Tenant(_) => "tenant_command_receipts",
        Address::Catalog(_) => "catalog_command_receipts",
        Address::XetIndex(_) => "xet_index_command_receipts",
        Address::PackageRegistryCatalog => "package_registry_catalog_command_receipts",
        Address::Billing => "billing_command_receipts",
        Address::PackageRegistry(_) => "registry_command_receipts",
    }
}

/// The reply of a command that ran before, if this is its repetition.
fn replay(
    context: &Transaction<'_>,
    receipts: &str,
    identity: MutationIdentity,
    digest: &blake3::Hash,
    prune: bool,
) -> Result<Option<Reply>> {
    // All reservations in a batch share a clock. Sweep once, since a full
    // group inserts fewer receipts than one bounded sweep can retire.
    if prune {
        context.storage.sql_cursor(
            &format!("DELETE FROM {receipts} WHERE request_id IN (SELECT request_id FROM {receipts} WHERE expires_at_ms <= ? ORDER BY expires_at_ms LIMIT 128)"),
            &[SqlValue::Integer(context.now_ms().saturating_sub(MAX_RETRY_WINDOW_MS))],
        ).map_err(Error::sdk)?;
    }
    let mut existing = context
        .storage
        .sql_cursor(
            &format!("SELECT digest, reply FROM {receipts} WHERE request_id = ?"),
            &[SqlValue::Blob(identity.request_id.as_bytes().to_vec())],
        )
        .map_err(Error::sdk)?;
    let Some(row) = existing.next_raw().map_err(Error::sdk)? else {
        return Ok(None);
    };
    let [SqlValue::Blob(stored_digest), SqlValue::Blob(reply)] = row.as_slice() else {
        return Err(Error::Invalid("Cell command receipt is invalid"));
    };
    if stored_digest.as_slice() != digest.as_bytes() {
        return Err(Error::RequestConflict);
    }
    Ok(Some(serde_json::from_slice(reply)?))
}

pub(super) fn revision(context: &Transaction<'_>, target: Address) -> Result<u64> {
    let sql = match target {
        Address::Repository(_) => {
            "SELECT app_revision FROM repository_identity WHERE singleton = 1"
        }
        Address::AgentSession(_) => {
            "SELECT app_revision FROM agent_session_identity WHERE singleton = 1"
        }
        Address::ActionRun(_) => "SELECT app_revision FROM action_run_identity WHERE singleton = 1",
        Address::Directory => "SELECT app_revision FROM directory_identity WHERE singleton = 1",
        Address::Organization(_) => {
            "SELECT app_revision FROM organization_identity WHERE singleton = 1"
        }
        Address::Billing => "SELECT app_revision FROM billing_identity WHERE singleton = 1",
        Address::Tenant(_) => "SELECT app_revision FROM tenant_identity WHERE singleton = 1",
        Address::Catalog(_) => return catalog::revision(context),
        Address::XetIndex(_) => return xet_index::revision(context).map_err(Error::from),
        Address::PackageRegistryCatalog => {
            "SELECT app_revision FROM package_registry_catalog_identity WHERE singleton = 1"
        }
        Address::PackageRegistry(_) => {
            "SELECT app_revision FROM registry_identity WHERE singleton = 1"
        }
    };
    let result = context.sql(&SqlBatch {
        statements: vec![SqlStatement {
            sql: sql.into(),
            parameters: vec![],
        }],
    })?;
    match result
        .first()
        .and_then(|set| set.rows.first())
        .and_then(|row| row.first())
    {
        Some(SqlValue::Integer(value)) => {
            u64::try_from(*value).map_err(|_| Error::Invalid("Cell revision is negative"))
        }
        _ => Err(Error::Invalid("Cell revision is missing")),
    }
}
