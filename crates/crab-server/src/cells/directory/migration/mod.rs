use super::*;

const PROGRESS: &str = "directory/migration/v3";
// Maximum-width qualified identities fit in the native SQL result byte budget.
const BATCH: usize = 100;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    source_format: u64,
    copied: u64,
}

/// Shared Directory preparation state reported by private management.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum DirectoryState {
    Outdated { format: u64, required_format: u64 },
    PriorMigrationPending { format: u64, required_format: u64 },
    Migrating { copied: u64 },
    Ready { format: u64, revision: u64 },
}

pub(crate) struct GetDirectoryState;
impl Read for GetDirectoryState {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 9;
    type Input = ();
    type Output = DirectoryState;
    fn execute(context: &mut Transaction<'_>, _: ()) -> Result<Self::Output> {
        state(context)
    }
}

fn state(context: &Transaction<'_>) -> Result<DirectoryState> {
    let current = format(context)?;
    if current != SCHEMA_FORMAT {
        if context
            .document::<Value>("directory/migration/v2")?
            .is_some()
        {
            return Ok(DirectoryState::PriorMigrationPending {
                format: current,
                required_format: SCHEMA_FORMAT,
            });
        }
        return Ok(match context.document::<Progress>(PROGRESS)? {
            Some(progress) => DirectoryState::Migrating {
                copied: progress.copied,
            },
            None => DirectoryState::Outdated {
                format: current,
                required_format: SCHEMA_FORMAT,
            },
        });
    }
    let rows = context.query(
        "SELECT app_revision FROM directory_identity WHERE singleton = 1",
        &[],
    )?;
    let Some([SqlValue::Integer(revision)]) = rows.rows.first().map(Vec::as_slice) else {
        return Err(Error::Invalid("directory revision is missing"));
    };
    Ok(DirectoryState::Ready {
        format: SCHEMA_FORMAT,
        revision: u64::try_from(*revision)
            .map_err(|_| Error::Invalid("directory revision is negative"))?,
    })
}

pub(crate) struct MigrateDirectory;
impl Mutation for MigrateDirectory {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 10;
    type Input = ();
    type Output = DirectoryState;
    fn execute(context: &mut Transaction<'_>, _: ()) -> Result<MutationResult<Self::Output>> {
        let source_format = format(context)?;
        if source_format == SCHEMA_FORMAT {
            return Ok(MutationResult::Success(state(context)?));
        }
        if !matches!(source_format, 1 | 2) {
            return Err(Error::Invalid("unsupported directory migration source"));
        }
        // The tagged format-2 migrator owns its partially renamed tables.
        // Finish that upgrade with the original binary before preparing format 3.
        if context
            .document::<Value>("directory/migration/v2")?
            .is_some()
        {
            return Ok(MutationResult::Rejected(state(context)?));
        }
        let mut progress = match context.document::<Progress>(PROGRESS)? {
            Some(progress) if progress.source_format == source_format => progress,
            Some(_) => return Err(Error::Invalid("directory migration source changed")),
            None => {
                begin(context, source_format)?;
                Progress {
                    source_format,
                    copied: 0,
                }
            }
        };
        let rows = match source_format {
            1 => context.query(&format!("SELECT id, issuer, subject, handle, name, version, created_at_ms, created_at_ms, updated_at_ms FROM directory_source_actors ORDER BY id LIMIT {BATCH}"), &[])?,
            2 => context.query(&format!("SELECT a.id, a.issuer, a.subject, p.handle, p.name, p.version, a.created_at_ms, p.created_at_ms, p.updated_at_ms FROM directory_source_accounts a LEFT JOIN directory_source_profiles p ON p.id = a.id ORDER BY a.id LIMIT {BATCH}"), &[])?,
            _ => return Err(Error::Invalid("unsupported directory migration source")),
        };
        for row in &rows.rows {
            copy_account(context, source_format, row)?;
            progress.copied = progress.copied.checked_add(1).ok_or(Error::Invalid(
                "directory migration count exceeds its range",
            ))?;
        }
        if rows.rows.len() == BATCH {
            context.put_document(PROGRESS, &progress)?;
            advance(context)?;
            return Ok(MutationResult::Success(state(context)?));
        }
        finish(context, source_format)?;
        Ok(MutationResult::Success(state(context)?))
    }
}

fn begin(context: &Transaction<'_>, source_format: u64) -> Result<()> {
    // Renaming fences old serving code. Only explicit preparation reads these
    // source tables; destination tables never become a serving fallback.
    match source_format {
        1 => {
            context.query("ALTER TABLE actors RENAME TO directory_source_actors", &[])?;
            context.query(
                "ALTER TABLE actor_submissions RENAME TO directory_source_submissions",
                &[],
            )?;
        }
        2 => {
            context.query(
                "ALTER TABLE accounts RENAME TO directory_source_accounts",
                &[],
            )?;
            context.query(
                "ALTER TABLE profiles RENAME TO directory_source_profiles",
                &[],
            )?;
            context.query(
                "ALTER TABLE profile_submissions RENAME TO directory_source_submissions",
                &[],
            )?;
        }
        _ => return Err(Error::Invalid("unsupported directory migration source")),
    }
    context.install_schema(include_str!("../accounts/schema.sql"))?;
    context.install_schema(include_str!("../profiles/schema.sql"))?;
    Ok(())
}

fn copy_account(context: &Transaction<'_>, source_format: u64, row: &[SqlValue]) -> Result<()> {
    let [
        SqlValue::Blob(id),
        SqlValue::Text(issuer),
        SqlValue::Text(subject),
        handle,
        name,
        version,
        SqlValue::Integer(created),
        profile_created,
        updated,
    ] = row
    else {
        return Err(Error::Invalid(
            "directory migration source account is invalid",
        ));
    };
    let actor = Uuid::from_slice(id).map_err(Error::sdk)?;
    if actor.is_nil() {
        return Err(Error::Invalid("directory migration actor ID is nil"));
    }
    IdentityKey {
        issuer: issuer.clone(),
        subject: subject.clone(),
    }
    .validate()?;
    context.query(
        "INSERT INTO accounts(id, created_at_ms) VALUES (?, ?)",
        &[SqlValue::Blob(id.clone()), SqlValue::Integer(*created)],
    )?;
    context.query(
        "INSERT INTO account_origins(account_id, issuer, subject) VALUES (?, ?, ?)",
        &[
            SqlValue::Blob(id.clone()),
            SqlValue::Text(issuer.clone()),
            SqlValue::Text(subject.clone()),
        ],
    )?;
    match (handle, name, version, profile_created, updated) {
        (
            SqlValue::Text(handle),
            SqlValue::Text(name),
            SqlValue::Integer(version),
            SqlValue::Integer(profile_created),
            SqlValue::Integer(updated),
        ) => {
            validate_profile(handle, name).map_err(Error::Invalid)?;
            context.query("INSERT INTO profiles(id, handle, name, version, created_at_ms, updated_at_ms) VALUES (?, ?, ?, ?, ?, ?)", &[
                SqlValue::Blob(id.clone()), SqlValue::Text(handle.clone()), SqlValue::Text(name.clone()),
                SqlValue::Integer(*version), SqlValue::Integer(*profile_created), SqlValue::Integer(*updated),
            ])?;
            context.query("INSERT INTO profile_submissions(request_id, digest, actor_id) SELECT request_id, digest, actor_id FROM directory_source_submissions WHERE actor_id = ?", &[SqlValue::Blob(id.clone())])?;
            context.query(
                "DELETE FROM directory_source_submissions WHERE actor_id = ?",
                &[SqlValue::Blob(id.clone())],
            )?;
        }
        (SqlValue::Null, SqlValue::Null, SqlValue::Null, SqlValue::Null, SqlValue::Null)
            if source_format == 2 => {}
        _ => {
            return Err(Error::Invalid(
                "directory migration source profile is invalid",
            ));
        }
    }
    // Drain copied children before their parent. Final DROP only sees empty
    // source tables, keeping each preparation frame bounded even for large directories.
    if source_format == 2 {
        context.query(
            "DELETE FROM directory_source_profiles WHERE id = ?",
            &[SqlValue::Blob(id.clone())],
        )?;
        context.query(
            "DELETE FROM directory_source_accounts WHERE id = ?",
            &[SqlValue::Blob(id.clone())],
        )?;
    } else {
        context.query(
            "DELETE FROM directory_source_actors WHERE id = ?",
            &[SqlValue::Blob(id.clone())],
        )?;
    }
    Ok(())
}

fn finish(context: &Transaction<'_>, source_format: u64) -> Result<()> {
    context.query("DROP TABLE directory_source_submissions", &[])?;
    if source_format == 2 {
        context.query("DROP TABLE directory_source_profiles", &[])?;
        context.query("DROP TABLE directory_source_accounts", &[])?;
    } else {
        context.query("DROP TABLE directory_source_actors", &[])?;
    }
    context.query(
        "ALTER TABLE directory_identity RENAME TO directory_source_identity",
        &[],
    )?;
    context.install_schema(include_str!("../identity.sql"))?;
    context.query("UPDATE directory_identity SET app_revision = (SELECT app_revision + 1 FROM directory_source_identity WHERE singleton = 1) WHERE singleton = 1", &[])?;
    context.query("DROP TABLE directory_source_identity", &[])?;
    context.delete_document(PROGRESS)?;
    Ok(())
}

#[cfg(test)]
pub(super) mod tests;
