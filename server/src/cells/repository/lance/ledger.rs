//! Each intent, claim and receipt is a point lookup in the same Cell transaction.
use super::*;
use crate::cells::Error;

const LEGACY: &str = "lance/managed/v1";
const ROOT: &str = "lance/managed/v2";
const USED: &str = "lance/managed/v2/bytes";
const QUEUE: &str = "lance/managed/v2/queue/";
const HISTORY: &str = "lance/managed/v2/history/";
const PAGE: usize = 32;

fn claim(plan: &Plan) -> String {
    let branch = blake3::hash(plan.branch.as_bytes());
    format!("{ROOT}/claim/{branch}/{}", plan.parent)
}

fn receipt(table: Uuid, commit: &str) -> String {
    format!("{ROOT}/receipt/{table}/{commit}")
}

pub(super) fn table(id: Uuid) -> String {
    format!("{ROOT}/table/{id}")
}

pub(super) fn registered(cx: &Transaction<'_>, id: Uuid) -> Result<bool> {
    Ok(cx.document::<(String, String)>(&table(id))?.is_some()
        || cx
            .document::<Vec<Entry>>(LEGACY)?
            .is_some_and(|entries| entries.iter().any(|e| e.plan.table == id)))
}

fn request(id: Uuid) -> String {
    format!("{ROOT}/request/{id}")
}

pub(super) fn bytes(plan: &Plan) -> u64 {
    plan.parts().map(|part| part.bytes as u64).sum()
}

pub(super) fn used(cx: &Transaction<'_>) -> Result<u64> {
    Ok(cx.document(USED)?.unwrap_or_default())
}

pub(super) fn charge(cx: &Transaction<'_>, value: u64) -> Result<()> {
    cx.put_document(USED, &value)
}

pub(super) fn append(cx: &Transaction<'_>, plan: &Plan) -> Result<()> {
    let key = format!("{ROOT}/count");
    let seq = cx
        .document::<u64>(&key)?
        .unwrap_or_default()
        .checked_add(1)
        .ok_or(Error::Invalid("Managed history exhausted"))?;
    cx.put_document(&key, &seq)?;
    cx.put_document(&format!("{HISTORY}{seq:020}"), &plan.request_id)?;
    cx.put_document(&table(plan.table), &(&plan.config, &plan.split))
}

pub(super) fn claimed(cx: &Transaction<'_>, plan: &Plan) -> Result<bool> {
    Ok(cx
        .document::<Uuid>(&claim(plan))?
        .is_some_and(|id| id != plan.request_id))
}

pub(super) fn save(cx: &Transaction<'_>, entry: &Entry) -> Result<()> {
    let plan = &entry.plan;
    if matches!(entry.state, State::Publishing | State::Published) {
        cx.put_document(&claim(plan), &plan.request_id)?;
        // A lost HTTP response cannot orphan an uncertain ref update. Only
        // the transition to a verified receipt removes this recovery item.
        let key = format!("{QUEUE}{}", plan.request_id);
        if entry.state == State::Publishing {
            cx.put_document(&key, &plan.request_id)?;
        } else {
            cx.delete_document(&key)?;
        }
    }
    if entry.state == State::Published {
        let oid = entry
            .commit
            .as_deref()
            .ok_or(Error::Invalid("Missing managed receipt"))?;
        cx.put_document(&receipt(plan.table, oid), &plan.request_id)?;
    }
    cx.put_document(&request(plan.request_id), entry)
}

// The old ledger had at most 32 entries and 120 KiB. Convert the entire
// document with the first write so no reader can observe a partial index.
pub(super) fn migrate(cx: &Transaction<'_>) -> Result<()> {
    let Some(entries) = cx.document::<Vec<Entry>>(LEGACY)? else {
        return Ok(());
    };
    let mut total = 0;
    for entry in entries {
        append(cx, &entry.plan)?;
        save(cx, &entry)?;
        if entry.state != State::Reclaimed {
            total += bytes(&entry.plan);
        }
    }
    charge(cx, total)?;
    cx.delete_document(LEGACY)?;
    Ok(())
}

pub(super) fn lookup(cx: &Transaction<'_>, id: Uuid) -> Result<Option<Entry>> {
    if let Some(entry) = cx.document(&request(id))? {
        return Ok(Some(entry));
    }
    Ok(cx
        .document::<Vec<Entry>>(LEGACY)?
        .unwrap_or_default()
        .into_iter()
        .find(|e| e.plan.request_id == id))
}

pub(super) fn lineage(
    cx: &Transaction<'_>,
    plan: &Plan,
    scope: Option<Scope>,
) -> Result<Option<Vec<Entry>>> {
    if let Some(entries) = cx.document::<Vec<Entry>>(LEGACY)? {
        return Ok(ancestors(&entries, plan, scope));
    }
    let mut parents = Vec::new();
    let mut oid = plan.parent.clone();
    while let Some(id) = cx.document::<Uuid>(&receipt(plan.table, &oid))? {
        if parents.len() == 32 {
            return Ok(None);
        }
        let entry = cx
            .document::<Entry>(&request(id))?
            .filter(|e| {
                e.state == State::Published
                    && e.plan.table == plan.table
                    && e.commit.as_ref() == Some(&oid)
            })
            .ok_or(Error::Invalid("Broken managed parent receipt"))?;
        oid.clone_from(&entry.plan.parent);
        parents.push(entry);
    }
    Ok(ancestors(&parents, plan, scope))
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Page {
    pub requests: Vec<Uuid>,
    pub next: Option<u64>,
}

pub(crate) struct History;

impl Read for History {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 555;
    type Input = (Scope, u64);
    type Output = Page;

    fn execute(cx: &mut Transaction<'_>, (scope, after): Self::Input) -> Result<Page> {
        scope.validate(cx)?;
        let mut requests = if let Some(entries) = cx.document::<Vec<Entry>>(LEGACY)? {
            entries
                .into_iter()
                .skip(after as usize)
                .map(|e| e.plan.request_id)
                .collect::<Vec<_>>()
        } else {
            cx.documents_after::<Uuid>(HISTORY, Some(&format!("{HISTORY}{after:020}")), PAGE + 1)?
                .into_iter()
                .map(|(_, id)| id)
                .collect()
        };
        let next = (requests.len() > PAGE).then(|| after.saturating_add(PAGE as u64));
        requests.truncate(PAGE);
        Ok(Page { requests, next })
    }
}

pub(crate) struct Unsettled;

impl Read for Unsettled {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 556;
    type Input = (Scope, Option<Uuid>);
    type Output = Vec<Uuid>;

    fn execute(cx: &mut Transaction<'_>, (scope, cursor): Self::Input) -> Result<Self::Output> {
        scope.validate(cx)?;
        let after = cursor.map(|id| format!("{QUEUE}{id}"));
        Ok(cx
            .documents_after::<Uuid>(QUEUE, after.as_deref(), PAGE)?
            .into_iter()
            .map(|(_, id)| id)
            .collect())
    }
}
