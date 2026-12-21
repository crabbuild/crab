//! Repository quota and immutable publication. ActionRun owns exact-key cleanup.
use super::*;
use crate::{
    actions::plan::cache::{prefixes, valid_key},
    cells::action_artifacts::{Artifact, MAX_ARCHIVE},
};
use permits::{Assignment, Authority, Evidence};

const INDEX: &str = "actions/v1/cache";
// Keep the whole repository index below the 128 KiB document boundary,
// including quoted UTF-8 keys. No object-store listing on lookup or expiry.
const LIMIT: usize = 96;

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub(in crate::cells) struct Query {
    pub key: String,
    pub version: String,
    pub restore: String,
}

impl Query {
    fn scope(&self, run: &Run) -> Result<String> {
        if !valid_key(&self.key)
            || self.version.len() != 64
            || prefixes(&self.restore).count() > 9
            || !prefixes(&self.restore).all(valid_key)
        {
            return Err(Error::RequestConflict);
        }
        // Scope comes from the verified assignment, never guest environment.
        let bytes = serde_json::to_vec(&(
            run.key.repository,
            run.owner_epoch,
            run.workflow,
            run.trigger(),
            &run.reference,
            &run.enrollment,
            &self.version,
        ))?;
        Ok(blake3::hash(&bytes).to_string())
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub(in crate::cells) struct Entry {
    pub source: Key,
    pub archive: Artifact,
    pub key: String,
    scope: String,
}

fn entries(ctx: &Transaction<'_>) -> Result<Vec<Entry>> {
    let mut entries: Vec<Entry> = ctx.document(INDEX)?.unwrap_or_default();
    entries.retain(|e| e.archive.expires_ms > ctx.now_ms());
    Ok(entries)
}

fn authorize(ctx: &mut Transaction<'_>, assignment: Assignment) -> Result<()> {
    if !matches!(Authority::execute(ctx, assignment)?, Some((Evidence::Catalog(child), _))
        if child.state == cellar::sdk::containers::SandboxAllocationState::Ready)
    {
        return Err(Error::AccessDenied);
    }
    Ok(())
}

fn select(mut entries: Vec<Entry>, scope: &str, query: &Query) -> Option<Entry> {
    entries.retain(|e| e.archive.sealed && e.scope == scope);
    if let Some(i) = entries.iter().position(|e| e.key == query.key) {
        return Some(entries.swap_remove(i));
    }
    for prefix in prefixes(&query.restore) {
        if let Some(i) = entries.iter().rposition(|e| e.key.starts_with(prefix)) {
            return Some(entries.swap_remove(i));
        }
    }
    None
}

pub(in crate::cells) struct Find;

impl Read for Find {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6119;
    type Input = (Assignment, Query);
    type Output = Option<Entry>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (assignment, query): Self::Input,
    ) -> Result<Self::Output> {
        let scope = query.scope(&assignment.run)?;
        authorize(ctx, assignment)?;
        Ok(select(entries(ctx)?, &scope, &query))
    }
}

pub(in crate::cells) struct Reserve;

impl Mutation for Reserve {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 6119;
    type Input = (Assignment, Query, Artifact);
    type Output = bool;

    fn execute(
        ctx: &mut Transaction<'_>,
        (assignment, query, archive): Self::Input,
    ) -> Result<MutationResult<bool>> {
        let run = &assignment.run;
        if run.pull.is_some()
            || archive.job != assignment.job
            || archive.sealed
            || !archive.cache
            || !archive.name.is_empty()
            || archive.expires_ms <= ctx.now_ms()
            || !(1..=MAX_ARCHIVE).contains(&archive.bytes)
        {
            return Err(Error::RequestConflict);
        }
        let entry = Entry {
            source: run.key,
            archive,
            scope: query.scope(run)?,
            key: query.key,
        };
        authorize(ctx, assignment)?;
        let mut all = entries(ctx)?;
        if let Some(old) = all.iter().find(|e| {
            e.archive.id == entry.archive.id
                || (e.archive.sealed && e.scope == entry.scope && e.key == entry.key)
        }) {
            return Ok(MutationResult::Success(old == &entry));
        }
        if all.len() >= LIMIT
            || all.iter().fold(entry.archive.bytes, |n, e| {
                n.saturating_add(e.archive.bytes)
            }) > 5 << 30
        {
            return Ok(MutationResult::Success(false));
        }
        all.push(entry);
        if serde_json::to_vec(&all)?.len() > crate::cells::application::MAX_DOCUMENT_BYTES {
            return Ok(MutationResult::Success(false));
        }
        ctx.put_document(INDEX, &all)?;
        Ok(MutationResult::Success(true))
    }
}

// Called inside the signed success transaction. Failed or expired attempts
// can leave a charged reservation, but never a restorable entry.
pub(super) fn publish(ctx: &Transaction<'_>, source: Key, job: usize, ids: &[Uuid]) -> Result<()> {
    let mut all = entries(ctx)?;
    promote(&mut all, source, job, ids)?;
    ctx.put_document(INDEX, &all)
}

fn promote(all: &mut Vec<Entry>, source: Key, job: usize, ids: &[Uuid]) -> Result<()> {
    for &id in ids {
        let i = all
            .iter()
            .position(|e| {
                e.source == source
                    && e.archive.job == job
                    && e.archive.id == id
                    && !e.archive.sealed
            })
            .ok_or(Error::RequestConflict)?;
        // A lost worker must not lock a key for the full retention window.
        // Competing reservations count against quota. First success wins.
        let entry = &all[i];
        if !all
            .iter()
            .any(|e| e.archive.sealed && e.key == entry.key && e.scope == entry.scope)
        {
            let mut entry = all.remove(i);
            entry.archive.sealed = true;
            all.push(entry);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(key: &str, scope: &str) -> Entry {
        let mut archive = Artifact::new(0, 1, String::new(), 7, b"payload").unwrap();
        archive.cache = true;
        Entry {
            source: Key {
                repository: Uuid::now_v7(),
                run: Uuid::now_v7(),
                attempt: 1,
            },
            archive,
            key: key.to_owned(),
            scope: scope.to_owned(),
        }
    }

    #[test]
    fn pending_and_cross_scope_entries_cannot_displace_the_first_success() {
        let first = entry("deps", "main");
        let second = entry("deps", "main");
        let mut all = vec![first.clone(), second.clone()];
        let query = Query {
            key: "deps".into(),
            version: "a".repeat(64),
            restore: String::new(),
        };
        assert!(select(all.clone(), "main", &query).is_none());
        assert!(promote(&mut all, first.source, 1, &[first.archive.id]).is_err());
        assert!(promote(&mut all, second.source, 0, &[first.archive.id]).is_err());
        for item in [&second, &first] {
            promote(&mut all, item.source, 0, &[item.archive.id]).unwrap();
        }
        assert!(select(all.clone(), "pull", &query).is_none());
        assert_eq!(
            select(all, "main", &query).unwrap().archive.id,
            second.archive.id
        );
    }

    #[test]
    fn exact_then_ordered_prefixes_choose_newest_success_in_scope() {
        let mut rows = Vec::new();
        for key in ["linux-1", "linux-2", "other-1"] {
            let mut item = entry(key, "main");
            item.archive.sealed = true;
            rows.push(item);
        }
        let mut query = Query {
            key: "linux-1".into(),
            version: "a".repeat(64),
            restore: "missing-\nlinux-\nother-".into(),
        };
        assert_eq!(select(rows.clone(), "main", &query).unwrap().key, "linux-1");
        query.key = "linux-3".into();
        assert_eq!(select(rows, "main", &query).unwrap().key, "linux-2");
    }
}
