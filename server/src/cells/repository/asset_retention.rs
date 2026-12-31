use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::cells::{
    Error, Result,
    application::{Read, SqlValue, Transaction},
};

use super::{collaboration::attachments, integer, result_blob, result_text, result_u64_from_row};

const HEAD: &str = "billing/v1/asset-retention/head";
const EVENTS: &str = "billing/v1/asset-retention/events/";
pub(crate) const PAGE_SIZE: usize = 50;

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Asset {
    Release {
        release: u64,
        id: Uuid,
        retained: bool,
    },
    Discussion {
        id: Uuid,
    },
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Receipt {
    pub sequence: i64,
    pub recorded_at_ms: i64,
    pub previous: Option<String>,
    pub asset: Asset,
    pub sha256: String,
    pub size: u64,
}

impl Receipt {
    pub(crate) fn digest(&self) -> Result<String> {
        let mut hash = blake3::Hasher::new_derive_key("crab asset retention receipt v1");
        hash.update(&serde_json::to_vec(self)?);
        Ok(hash.finalize().to_hex().to_string())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Head {
    pub(crate) sequence: i64,
    pub(crate) digest: String,
}

fn key(sequence: i64) -> String {
    format!("{EVENTS}{sequence:016x}")
}

pub(super) fn record(
    context: &Transaction<'_>,
    asset: Asset,
    sha256: &str,
    size: u64,
) -> Result<()> {
    let head = context.document::<Head>(HEAD)?;
    let sequence = head
        .as_ref()
        .map_or(0, |head| head.sequence)
        .checked_add(1)
        .ok_or(Error::Invalid("asset retention sequence exhausted"))?;
    let receipt = Receipt {
        sequence,
        recorded_at_ms: context.now_ms(),
        previous: head.map(|head| head.digest),
        asset,
        sha256: sha256.to_owned(),
        size,
    };
    let head = Head {
        sequence,
        digest: receipt.digest()?,
    };
    // The payload reference and its source position share the native commit.
    context.put_document(&key(sequence), &receipt)?;
    context.put_document(HEAD, &head)
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Page {
    pub anchor: Option<String>,
    pub head: i64,
    pub receipts: Vec<Receipt>,
}

pub(crate) struct List;

impl Read for List {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 505;
    type Input = i64;
    type Output = Page;

    fn execute(context: &mut Transaction<'_>, after: i64) -> Result<Page> {
        if after < 0 {
            return Err(Error::Invalid("invalid asset retention source position"));
        }
        let head = context
            .document::<Head>(HEAD)?
            .map_or(0, |head| head.sequence);
        let anchor_key = (after > 0).then(|| key(after));
        let anchor = anchor_key
            .as_deref()
            .map(|key| context.document::<Receipt>(key))
            .transpose()?
            .flatten()
            .map(|receipt| receipt.digest())
            .transpose()?;
        let receipts = context
            .documents_after(EVENTS, anchor_key.as_deref(), PAGE_SIZE)?
            .into_iter()
            .map(|(_, receipt)| receipt)
            .collect();
        Ok(Page {
            anchor,
            head,
            receipts,
        })
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) enum Cursor {
    Release(u64, Uuid),
    Discussion(Option<Uuid>),
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Continuation {
    pub(crate) head: Option<Head>,
    pub(crate) cursor: Cursor,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Reference {
    pub(crate) asset: Asset,
    pub(crate) sha256: String,
    pub(crate) size: u64,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct BaselinePage {
    pub(crate) head: Option<Head>,
    pub(crate) references: Vec<Reference>,
    pub(crate) next: Option<Cursor>,
}

pub(crate) struct VerifyEmpty;

impl Read for VerifyEmpty {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 599;
    type Input = ();
    type Output = Option<i64>;

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<Self::Output> {
        // Check both sources at one snapshot. Even an empty repository with
        // prior retention events must replay those events instead.
        if context.document::<Head>(HEAD)?.is_some() {
            return Ok(None);
        }
        let (releases, _) = release_page(context, 0, Uuid::nil())?;
        let (attachments, next) = attachments::retained_page(context, None)?;
        Ok(
            (releases.is_empty() && attachments.is_empty() && next.is_none())
                .then(|| context.now_ms()),
        )
    }
}

pub(crate) struct Baseline;

impl Read for Baseline {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 506;
    type Input = Option<Continuation>;
    type Output = Option<BaselinePage>;

    fn execute(context: &mut Transaction<'_>, resume: Self::Input) -> Result<Self::Output> {
        let head = context.document::<Head>(HEAD)?;
        // A committed asset change can affect an earlier page. All pages
        // must therefore match the exact same asset event head.
        if resume.as_ref().is_some_and(|resume| resume.head != head) {
            return Ok(None);
        }
        let (references, next) = match resume.map(|resume| resume.cursor) {
            Some(Cursor::Discussion(after)) => {
                let (references, next) = attachments::retained_page(context, after)?;
                (
                    references,
                    next.map(|after| Cursor::Discussion(Some(after))),
                )
            }
            Some(Cursor::Release(release, id)) => release_page(context, release, id)?,
            None => release_page(context, 0, Uuid::nil())?,
        };
        Ok(Some(BaselinePage {
            head,
            references,
            next,
        }))
    }
}

fn release_page(
    context: &Transaction<'_>,
    release: u64,
    id: Uuid,
) -> Result<(Vec<Reference>, Option<Cursor>)> {
    let rows = context.query(
        "SELECT a.release_number, a.request_id, a.digest, a.size
         FROM repository_release_assets a JOIN repository_releases r ON r.number = a.release_number
         WHERE (a.release_number, a.request_id) > (?, ?) AND NOT r.deleted
         ORDER BY a.release_number, a.request_id LIMIT ?",
        &[
            integer(release)?,
            SqlValue::Blob(id.as_bytes().to_vec()),
            integer(PAGE_SIZE as u64)?,
        ],
    )?;
    let mut next = Cursor::Discussion(None);
    let mut references = Vec::with_capacity(rows.rows.len());
    for row in &rows.rows {
        let release = result_u64_from_row(row, 0)?;
        let id = Uuid::from_slice(result_blob(row, 1)?)
            .map_err(|_| Error::Invalid("invalid retained release asset ID"))?;
        references.push(Reference {
            asset: Asset::Release {
                release,
                id,
                retained: true,
            },
            sha256: result_text(row, 2)?,
            size: result_u64_from_row(row, 3)?,
        });
        if references.len() == PAGE_SIZE {
            next = Cursor::Release(release, id);
        }
    }
    Ok((references, Some(next)))
}
