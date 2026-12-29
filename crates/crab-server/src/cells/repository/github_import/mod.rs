//! Install historical discussions without firing live creation hooks or sending mentions.

use super::*;
use crate::cells::{Error, Result};
use collaboration::{
    Subject, SubjectKind, Target,
    activity::{self, Action, Event},
};
use serde::{Deserialize, Serialize};

mod contributions;
pub(crate) use contributions::{Contribution, Feedback};

pub(crate) const BATCH: usize = 8;
pub(crate) const ISSUER: &str = "urn:crab:github-import";
const PULLS: &str = "github-import/v1/pulls/";

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Counts {
    pub issues: u64,
    pub pulls: u64,
    pub labels: u64,
    pub assignments: u64,
    pub comments: u64,
    pub reviews: u64,
    pub skipped: u64,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Entry {
    Label(Label),
    Discussion(Box<Discussion>),
    Contribution(Contribution),
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Label {
    id: u64,
    name: String,
    color: String,
    description: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Discussion {
    pub number: u64,
    pub author: RepositoryAuthor,
    pub title: String,
    pub labels: Vec<u64>,
    pub assignees: Vec<assignments::Assignee>,
    pub body: String,
    pub created: u64,
    pub updated: u64,
    pub closed: Option<u64>,
    pub reason: Option<issues::lifecycle::Reason>,
    pub pull: Option<Pull>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Pull {
    pub base_ref: String,
    pub head_ref: String,
    pub base_oid: String,
    pub head_oid: String,
    pub draft: bool,
    pub merged: Option<u64>,
}

pub(crate) struct Import;

impl Mutation for Import {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 601;
    type Input = Vec<Entry>;
    type Output = Counts;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        if input.len() > BATCH || settings::archived(context)? {
            return Err(Error::Invalid("GitHub import batch is unavailable"));
        }
        issues::lifecycle::ensure_ready(context)?;
        pulls::lifecycle::ensure_ready(context)?;
        const TOTALS: &str = "github-import/v1/totals";
        let mut counts: Counts = context.document(TOTALS)?.unwrap_or_default();
        let before = counts;
        for item in input {
            // Save each source identity in the same transaction as its records.
            // A lost page checkpoint must never replay over a user's local edits.
            match item {
                Entry::Discussion(item) => {
                    let key = item_key(item.number);
                    if context.document::<Subject>(&key)?.is_some() {
                        continue;
                    }
                    let source = item.number;
                    let subject = item.insert(context, &mut counts)?;
                    context.put_document(&key, &subject)?;
                    match subject.kind {
                        SubjectKind::Issue => counts.issues += 1,
                        SubjectKind::Pull => {
                            counts.pulls += 1;
                            context
                                .put_document(&format!("{PULLS}{:016x}", counts.pulls), &source)?;
                        }
                    }
                }
                Entry::Label(label) => label.install(context, &mut counts)?,
                Entry::Contribution(entry) => entry.install(context, &mut counts)?,
            }
        }
        if counts != before {
            context.put_document(TOTALS, &counts)?;
            advance_revision(context)?;
        }
        Ok(MutationResult::Success(counts))
    }
}

fn item_key(source: u64) -> String {
    format!("github-import/v1/items/{source:016x}")
}

// Only enumerate imported PRs. Concurrent local creations use a different
// number space and must never select a GitHub review endpoint.
pub(crate) struct ReviewSources;

impl Read for ReviewSources {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 601;
    type Input = u64;
    type Output = Vec<u64>;

    fn execute(context: &mut Transaction<'_>, after: u64) -> Result<Vec<u64>> {
        let cursor = format!("{PULLS}{after:016x}");
        let page = context.documents_after::<u64>(PULLS, Some(&cursor), 50)?;
        Ok(page.into_iter().map(|(_, source)| source).collect())
    }
}

fn label_key(id: u64) -> String {
    format!("github-import/v1/labels/{id:016x}")
}

#[derive(Serialize, Deserialize)]
enum LabelMapping {
    Active(u64),
    Skipped,
}

impl Label {
    fn install(self, context: &Transaction<'_>, counts: &mut Counts) -> Result<()> {
        let key = label_key(self.id);
        if context.document::<LabelMapping>(&key)?.is_some() {
            return Ok(());
        }
        let mapping = self.resolve(context)?;
        match mapping {
            LabelMapping::Active(_) => counts.labels += 1,
            LabelMapping::Skipped => counts.skipped += 1,
        }
        context.put_document(&key, &mapping)
    }

    fn resolve(self, context: &Transaction<'_>) -> Result<LabelMapping> {
        let name = self.name.trim();
        let color = self.color.to_ascii_lowercase();
        let description = self
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if labels::validate_label_fields(name, &color, description).is_err() {
            return Ok(LabelMapping::Skipped);
        }
        let name_key = SqlValue::Text(name.to_lowercase());
        let existing = context.query(
            "SELECT number FROM repository_labels WHERE name_key = ? AND deleted_version IS NULL",
            std::slice::from_ref(&name_key),
        )?;
        // Reuse default and locally created labels without replacing local edits.
        let number = if let Some(row) = existing.rows.first() {
            result_u64_from_row(row, 0)?
        } else {
            let seq = context.query(
                "UPDATE repository_sequences SET last = last + 1 WHERE kind = 'label' AND last < ? RETURNING last",
                &[integer(MAX_REPOSITORY_LABELS)?],
            )?;
            let Some(row) = seq.rows.first() else {
                return Ok(LabelMapping::Skipped);
            };
            let number = result_u64_from_row(row, 0)?;
            let now = integer(timestamp(context.now_ms())?)?;
            context.query(
                "INSERT INTO repository_labels(number,name_key,name,color,description,version,created_at_ms,updated_at_ms) VALUES (?,?,?,?,?,1,?,?)",
                &[integer(number)?, name_key, SqlValue::Text(name.into()), SqlValue::Text(color),
                    description.map_or(SqlValue::Null, |d| SqlValue::Text(d.into())), now.clone(), now],
            )?;
            number
        };
        Ok(LabelMapping::Active(number))
    }
}

impl Discussion {
    fn insert(mut self, context: &Transaction<'_>, counts: &mut Counts) -> Result<Subject> {
        validate_number(self.number)?;
        validate_author(&self.author)?;
        validate_title(&self.title)?;
        validate_body(&self.body, false)?;
        if self.updated < self.created || self.closed.is_some_and(|at| at < self.created) {
            return Err(Error::Invalid("GitHub discussion timestamps are invalid"));
        }
        let mut label_ids = Vec::new();
        for source in self.labels.drain(..) {
            if label_ids.len() < MAX_LABELS
                && let Some(LabelMapping::Active(id)) = context.document(&label_key(source))?
                && !context.query("SELECT 1 FROM repository_labels WHERE number=? AND deleted_version IS NULL", &[integer(id)?])?.rows.is_empty()
            {
                label_ids.push(id);
            } else {
                counts.skipped += 1;
            }
        }
        label_ids.sort_unstable();
        label_ids.dedup();
        validate_label_ids(&label_ids)?;
        counts.skipped += self.assignees.len().saturating_sub(10) as u64;
        self.assignees.truncate(10);
        counts.assignments += self.assignees.len() as u64;
        // Local creation and transfers remain available during import. Never
        // reuse a number that a concurrent Crab operation has already reserved.
        let kind = if self.pull.is_some() { "pull" } else { "issue" };
        let rows = context.query(
            "UPDATE repository_sequences SET last = max(last + 1, ?) WHERE kind = ? AND last < ? RETURNING last",
            &[integer(self.number)?, SqlValue::Text(kind.into()), integer(MAX_NUMBER)?],
        )?;
        let number = result_u64_from_row(
            rows.rows
                .first()
                .ok_or(Error::Invalid("Discussion sequence unavailable"))?,
            0,
        )?;
        let target = if let Some(pull) = self.pull.take() {
            pull.insert(context, number, &mut self, label_ids)?;
            Target::Pull { number }
        } else {
            let issue = IssueRecord {
                number,
                author: self.author.clone(),
                title: self.title.clone(),
                body: self.body,
                state: u8::from(self.closed.is_some()),
                label_ids,
                assignees: self.assignees,
                version: 1,
                created_at_ms: self.created,
                updated_at_ms: self.updated,
            };
            insert_issue(context, &issue)?;
            issues::lifecycle::store(
                context,
                number,
                &issues::lifecycle::Lifecycle {
                    state_reason: self.reason,
                    closed_at_ms: self.closed,
                },
            )?;
            Target::Issue { number }
        };
        activity::import(
            context,
            Event {
                number: 0,
                target,
                title: self.title,
                actor: self.author,
                action: Action::Created,
                created_at: self.created,
            },
        )?;
        Ok(target.subject())
    }
}

impl Pull {
    fn insert(
        self,
        context: &Transaction<'_>,
        number: u64,
        item: &mut Discussion,
        label_ids: Vec<u64>,
    ) -> Result<()> {
        let source = item.number;
        pulls::validate_ref(&self.base_ref)?;
        pulls::validate_ref(&self.head_ref)?;
        pulls::validate_oid(&self.base_oid)?;
        pulls::validate_oid(&self.head_oid)?;
        let state = if self.merged.is_some() {
            PullState::Merged
        } else if item.closed.is_some() {
            PullState::Closed
        } else {
            PullState::Open
        };
        let mut head = self.head_ref;
        if state == PullState::Open
            && pulls::branch::open_for_comparison(context, &self.base_ref, &head, None)?.is_some()
        {
            // Preserve the historical PR without competing with a live local comparison.
            head = format!("refs/heads/github:{source}");
        }
        let digest = blake3::derive_key("crab github pull import v1", &source.to_be_bytes());
        let mut submission = [0; 16];
        submission.copy_from_slice(&digest[..16]);
        let record = PullRecord {
            number,
            create_submission_id: submission,
            author: item.author.clone(),
            title: item.title.clone(),
            body: std::mem::take(&mut item.body),
            draft: self.draft,
            state,
            base_ref: self.base_ref,
            head_ref: head,
            base_oid: self.base_oid,
            head_oid: self.head_oid,
            retargeted_base: None,
            head_repository: None,
            label_ids,
            assignees: std::mem::take(&mut item.assignees),
            review_decisions: vec![],
            // A GitHub merge has no Crab publication receipt or known merge method.
            merge_pending: None,
            merge: None,
            version: 1,
            created_at_ms: item.created,
            updated_at_ms: item.updated,
        };
        pulls::insert(context, &record, &digest)?;
        if let Some(at) = self.merged.or(item.closed) {
            pulls::lifecycle::change(context, number, PullState::Open, state, at)?;
        }
        Ok(())
    }
}
