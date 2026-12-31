//! Only private Cell-backed versions are eligible. Git roots, releases and
//! in-flight file commands own a separate storage namespace.
use super::namespace::{Open, ROOT, Receipt};
use super::*;
use crate::cells::Error;

#[derive(Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Inventory {
    table: Uuid,
    scope: Scope,
    head: u64,
    first: u64,
    until: u64,
    files: Vec<u64>,
    bytes: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    keep: u64,
    confirm: Option<Inventory>,
}

fn plan(
    cx: &Transaction<'_>,
    scope: Scope,
    table: Uuid,
    head: u64,
    keep: u64,
    now: i64,
) -> Result<Inventory> {
    let first = cx
        .document::<u64>(&format!("{ROOT}/oldest/{table}"))?
        .unwrap_or(1);
    let mut inventory = Inventory {
        scope,
        table,
        head,
        first,
        until: first,
        files: Vec::new(),
        bytes: 0,
    };
    let load = |version| {
        cx.document::<Receipt>(&format!("{ROOT}/version/{table}/{version}"))?
            .ok_or(Error::Invalid("Incomplete managed version chain"))
    };
    let mut current = load(first)?;
    while inventory.until - first < 32 && inventory.until <= head.saturating_sub(keep) {
        let next = load(inventory.until + 1)?;
        if next.created_ms.saturating_add(DAY) > now {
            break;
        }
        // A version may inherit only its predecessor's segments. Once a
        // compacted successor drops one, no later version can resurrect it.
        for segment in &current.segments {
            if !next.segments.iter().any(|s| s.version == segment.version) {
                inventory.files.push(segment.version);
                inventory.bytes += segment.bytes as u64;
            }
        }
        inventory.until += 1;
        current = next;
    }
    Ok(inventory)
}

pub(crate) struct Retire;

impl Mutation for Retire {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 551;
    type Input = (Scope, Uuid, IdentityKey, Request);
    type Output = Option<Inventory>;

    fn execute(
        cx: &mut Transaction<'_>,
        (scope, table, actor, request): Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        scope.validate(cx)?;
        actor.validate()?;
        let Some(name) = cx.document::<[String; 2]>(&format!("{ROOT}/name/{table}"))? else {
            return Ok(MutationResult::Rejected(None));
        };
        let Some(head) = cx
            .document::<Receipt>(&Open::head(&name)?)?
            .filter(|h| h.table == table && request.keep > 0)
        else {
            return Ok(MutationResult::Rejected(None));
        };
        let inventory = plan(cx, scope, table, head.version, request.keep, cx.now_ms())?;
        if let Some(confirm) = request.confirm {
            if confirm != inventory || inventory.until == inventory.first {
                return Ok(MutationResult::Rejected(None));
            }
            // Load copies the complete read snapshot in one transaction.
            // Trimming cannot invalidate an already admitted sandbox request.
            for version in inventory.first..inventory.until {
                cx.delete_document(&format!("{ROOT}/version/{table}/{version}"))?;
            }
            for file in &inventory.files {
                if !cx.delete_document(&format!("{ROOT}/file/{table}/{file}/"))? {
                    return Err(Error::Invalid("Missing managed segment"));
                }
            }
            let used = ledger::used(cx)?
                .checked_sub(inventory.bytes)
                .ok_or(Error::Invalid("Managed quota underflow"))?;
            ledger::charge(cx, used)?;
            cx.put_document(&format!("{ROOT}/oldest/{table}"), &inventory.until)?;
            cx.put_document(
                &format!("{ROOT}/retired/{table}/{}", inventory.first),
                &(actor, cx.now_ms(), &inventory),
            )?;
        }
        Ok(MutationResult::Success(Some(inventory)))
    }
}
