//! The small-table path commits a sealed Lance file, head and replay receipt
//! in one Repository Cell transaction. No object can outlive a rejected write.
use super::*;
use crate::cells::Error;
use base64::{Engine as _, engine::general_purpose::STANDARD};

pub(crate) const MAX_FILE: usize = 1 << 20;
const ROOT: &str = "lance/namespace/v1";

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
    pub digest: [u8; 32],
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
    Current(Receipt, String),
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
    fn head(&self) -> Result<String> {
        let digest = blake3::hash(&serde_json::to_vec(&self.name)?);
        Ok(format!("{ROOT}/head/{digest}"))
    }

    fn check(&self, cx: &mut Transaction<'_>, read: bool) -> Result<Snapshot> {
        let subject = &self.subject;
        subject.scope.validate(cx)?;
        subject.identity.validate()?;
        let head = cx.document::<Receipt>(&self.head()?)?;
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
        if !read {
            return Ok(Snapshot::Current(receipt, String::new()));
        }
        let key = format!("{ROOT}/file/{}/{}/", receipt.table, receipt.version);
        let (_, file) = cx
            .bytes(&key)?
            .next()
            .transpose()?
            .ok_or(Error::Invalid("Missing Lance version"))?;
        if file.len() > MAX_FILE || *blake3::hash(&file).as_bytes() != receipt.digest {
            return Err(Error::Invalid("Invalid Lance version"));
        }
        Ok(Snapshot::Current(receipt, STANDARD.encode(file)))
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
        let table = match open.check(cx, false)? {
            Snapshot::Vacant => intent.request,
            Snapshot::Current(previous, _) => previous.table,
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
        let receipt = Receipt {
            table,
            version,
            rows: write.rows,
            affected: write.affected,
            digest: *blake3::hash(&file).as_bytes(),
        };
        let head = open.head()?;
        let request = format!("{ROOT}/request/{}", intent.request);
        ledger::charge(cx, total)?;
        if version == 1 {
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
