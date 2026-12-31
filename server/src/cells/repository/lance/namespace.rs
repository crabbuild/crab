//! The small-table path commits a sealed Lance file, head and replay receipt
//! in one Repository Cell transaction. No object can outlive a rejected write.
use super::*;
use crate::cells::Error;
use base64::{Engine as _, engine::general_purpose::STANDARD};

pub(crate) const MAX_FILE: usize = 1 << 20;
pub(super) const ROOT: &str = "lance/namespace/v1";

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Subject {
    pub scope: Scope,
    pub identity: IdentityKey,
    pub admin: bool,
}

#[derive(Clone, Serialize, Deserialize, Eq, PartialEq)]
pub(crate) struct Intent {
    pub request: Uuid,
    pub expected: u64,
    pub right: Right,
    pub digest: [u8; 32],
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Receipt {
    pub table: Uuid,
    pub version: u64,
    pub rows: usize,
    pub affected: usize,
    pub segments: Vec<Segment>,
    pub created_ms: i64,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Segment {
    pub version: u64,
    pub rows: usize,
    pub bytes: usize,
    pub digest: [u8; 32],
}

impl Receipt {
    pub(crate) fn delta(&self, right: Right) -> bool {
        right == Right::Insert && self.rows != 0 && self.segments.len() < 8
    }
}

#[derive(Serialize, Deserialize)]
struct Record {
    intent: Intent,
    actor: IdentityKey,
    scope: Scope,
    name: [String; 2],
    receipt: Receipt,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Snapshot {
    Vacant,
    Current(Receipt, Vec<String>),
    Applied(Receipt),
    Forbidden,
    Missing,
    Conflict,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Open {
    pub subject: Subject,
    pub name: [String; 2],
    pub version: Option<u64>,
    pub intent: Option<Intent>,
}

impl Open {
    pub(super) fn head(name: &[String; 2]) -> Result<String> {
        let digest = blake3::hash(&serde_json::to_vec(name)?);
        Ok(format!("{ROOT}/head/{digest}"))
    }

    fn check(&self, cx: &mut Transaction<'_>, read: bool) -> Result<Snapshot> {
        let subject = &self.subject;
        subject.scope.validate(cx)?;
        subject.identity.validate()?;
        let head = cx.document::<Receipt>(&Self::head(&self.name)?)?;
        let right = self
            .intent
            .as_ref()
            .map_or(Right::Select, |intent| intent.right);
        let create = self
            .intent
            .as_ref()
            .is_some_and(|intent| intent.expected == 0);
        if !subject.admin {
            let Some(head) = &head else {
                return Ok(Snapshot::Forbidden);
            };
            if create
                || !Permissions::execute(cx, (subject.scope, head.table))?
                    .is_some_and(|policy| policy.allows(&subject.identity, right))
            {
                return Ok(Snapshot::Forbidden);
            }
        }
        if let Some(intent) = &self.intent {
            if intent.request.is_nil()
                || intent.right == Right::Select
                || self.version.is_some()
                || (create && intent.right != Right::Insert)
            {
                return Ok(Snapshot::Conflict);
            }
            if let Some(record) =
                cx.document::<Record>(&format!("{ROOT}/request/{}", intent.request))?
            {
                return Ok(
                    if record.actor == subject.identity
                        && record.scope == subject.scope
                        && record.intent == *intent
                        && record.name == self.name
                    {
                        Snapshot::Applied(record.receipt)
                    } else {
                        Snapshot::Conflict
                    },
                );
            }
            if head.as_ref().map_or(0, |h| h.version) != intent.expected {
                return Ok(Snapshot::Conflict);
            }
            if create {
                return Ok(Snapshot::Vacant);
            }
        }
        let Some(mut receipt) = head else {
            return Ok(Snapshot::Missing);
        };
        if let Some(version) = self.version {
            let Some(prior) =
                cx.document::<Receipt>(&format!("{ROOT}/version/{}/{version}", receipt.table))?
            else {
                return Ok(Snapshot::Missing);
            };
            receipt = prior;
        }
        let mut files = Vec::new();
        if read {
            // Delta appends need just the original schema. Updates, deletes
            // and every eighth append compact one exact, bounded snapshot.
            let count = if receipt.delta(right) {
                1
            } else {
                receipt.segments.len()
            };
            for segment in receipt.segments.iter().take(count) {
                let key = format!("{ROOT}/file/{}/{}/", receipt.table, segment.version);
                let (_, file) = cx
                    .bytes(&key)?
                    .next()
                    .transpose()?
                    .ok_or(Error::Invalid("Missing Lance segment"))?;
                if file.len() != segment.bytes || *blake3::hash(&file).as_bytes() != segment.digest
                {
                    return Err(Error::Invalid("Invalid Lance segment"));
                }
                files.push(STANDARD.encode(file));
            }
        }
        Ok(Snapshot::Current(receipt, files))
    }
}

pub(crate) struct Load;

impl Read for Load {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 548;
    type Input = Open;
    type Output = Snapshot;

    fn execute(cx: &mut Transaction<'_>, open: Open) -> Result<Snapshot> {
        open.check(cx, true)
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Write {
    pub open: Open,
    pub file: String,
    pub rows: usize,
    pub affected: usize,
}

pub(crate) struct Commit;

impl Mutation for Commit {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 549;
    type Input = Write;
    type Output = Snapshot;

    fn execute(cx: &mut Transaction<'_>, write: Write) -> Result<MutationResult<Snapshot>> {
        use MutationResult::{Rejected, Success};
        let open = write.open;
        let Some(intent) = &open.intent else {
            return Ok(Rejected(Snapshot::Conflict));
        };
        // The request can wait for the sandbox. Recheck grants and expected
        // version in the transaction that makes the new head visible.
        let (table, mut segments) = match open.check(cx, false)? {
            Snapshot::Vacant => (intent.request, vec![]),
            Snapshot::Current(previous, _) if previous.delta(intent.right) => {
                (previous.table, previous.segments)
            }
            Snapshot::Current(previous, _) => (previous.table, vec![]),
            applied @ Snapshot::Applied(_) => return Ok(Success(applied)),
            denied => return Ok(Rejected(denied)),
        };
        let file = STANDARD
            .decode(&write.file)
            .map_err(|_| Error::Invalid("Invalid Lance file encoding"))?;
        ledger::migrate(cx)?;
        let total = ledger::used(cx)? + file.len() as u64;
        if !(1..=MAX_FILE).contains(&file.len())
            || write.rows > 16384
            || total > QUOTA
            || (intent.expected == 0 && ledger::registered(cx, table)?)
        {
            return Ok(Rejected(Snapshot::Conflict));
        }
        let version = intent
            .expected
            .checked_add(1)
            .ok_or(Error::Invalid("Lance version exhausted"))?;
        segments.push(Segment {
            version,
            bytes: file.len(),
            rows: write.rows,
            digest: *blake3::hash(&file).as_bytes(),
        });
        let rows = segments.iter().map(|s| s.rows).sum::<usize>();
        if rows > 16384 || segments.iter().map(|s| s.bytes).sum::<usize>() > MAX_FILE {
            return Ok(Rejected(Snapshot::Conflict));
        }
        let receipt = Receipt {
            table,
            version,
            rows,
            affected: write.affected,
            segments,
            created_ms: cx.now_ms(),
        };
        let head = Open::head(&open.name)?;
        let request = format!("{ROOT}/request/{}", intent.request);
        ledger::charge(cx, total)?;
        if version == 1 {
            cx.put_document(&format!("{ROOT}/name/{table}"), &open.name)?;
            cx.put_document(&ledger::table(table), &open.name)?;
            cx.put_document(&format!("{ROOT}/managed/{table}"), &true)?;
        }
        cx.put_bytes(&format!("{ROOT}/file/{table}/{version}/"), file)?;
        cx.put_document(&format!("{ROOT}/version/{table}/{version}"), &receipt)?;
        cx.put_document(&head, &receipt)?;
        cx.put_document(
            &request,
            &Record {
                actor: open.subject.identity,
                scope: open.subject.scope,
                name: open.name,
                intent: intent.clone(),
                receipt: receipt.clone(),
            },
        )?;
        Ok(Success(Snapshot::Applied(receipt)))
    }
}
