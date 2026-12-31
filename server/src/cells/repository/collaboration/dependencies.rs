use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::{PREFIX, Subject, SubjectKind, SubjectSummary, Target, activity, next_version};
use crate::cells::{
    Error, Result,
    application::{Mutation, MutationResult, Read, SqlValue, Transaction},
    repository::{
        CLASS, MAX_NUMBER, RepositoryAuthor, advance_revision, integer, result_u64_from_row,
        search, settings, validate_author, validate_number,
    },
};

const LIMIT: usize = 50;
const WALK_LIMIT: usize = 2048;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Direction {
    BlockedBy,
    Blocking,
}

impl Direction {
    pub(crate) fn pair(self, issue: u64, other: u64) -> Pair {
        match self {
            Self::BlockedBy => Pair {
                blocked: issue,
                blocker: other,
            },
            Self::Blocking => Pair {
                blocked: other,
                blocker: issue,
            },
        }
    }

    fn root(self) -> String {
        let name = match self {
            Self::BlockedBy => "blocked-by",
            Self::Blocking => "blocking",
        };
        format!("{PREFIX}/issue-dependencies/{name}/")
    }

    fn prefix(self, issue: u64) -> String {
        format!("{}{issue:016x}/", self.root())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pair {
    blocked: u64,
    blocker: u64,
}

impl Pair {
    fn project(self, context: &Transaction<'_>, active: bool) -> Result<()> {
        let sql = if active {
            "INSERT INTO discussion_index_dependencies(blocked,blocker) VALUES (?,?) ON CONFLICT DO NOTHING"
        } else {
            "DELETE FROM discussion_index_dependencies WHERE blocked=? AND blocker=?"
        };
        context.query(sql, &[integer(self.blocked)?, integer(self.blocker)?])?;
        Ok(())
    }

    fn key(self) -> String {
        format!(
            "{PREFIX}/issue-dependencies/pairs/{:016x}/{:016x}",
            self.blocked, self.blocker
        )
    }

    fn summaries(self, context: &Transaction<'_>) -> Result<Option<[SubjectSummary; 2]>> {
        let Some(blocked) = issue(self.blocked).summary(context)? else {
            return Ok(None);
        };
        let Some(blocker) = issue(self.blocker).summary(context)? else {
            return Ok(None);
        };
        Ok(Some([blocked, blocker]))
    }
}

pub(in crate::cells::repository) fn install_index(context: &Transaction<'_>) -> Result<()> {
    context.delete_document(CURSOR)?;
    context.install_schema(
        "CREATE TABLE IF NOT EXISTS discussion_index_dependencies (
            blocked INTEGER NOT NULL,
            blocker INTEGER NOT NULL,
            PRIMARY KEY(blocked,blocker)
         ) STRICT, WITHOUT ROWID;
         CREATE INDEX IF NOT EXISTS discussion_index_blocking
            ON discussion_index_dependencies(blocker,blocked);",
    )
}

const CURSOR: &str = "discussion-search/v1/dependency-cursor";

pub(in crate::cells::repository) fn clear_index(
    context: &Transaction<'_>,
    batch: usize,
) -> Result<bool> {
    let rows = context.query(
        "SELECT blocked,blocker FROM discussion_index_dependencies ORDER BY blocked,blocker LIMIT ?",
        &[integer(batch as u64)?],
    )?;
    for row in &rows.rows {
        context.query(
            "DELETE FROM discussion_index_dependencies WHERE blocked=? AND blocker=?",
            row,
        )?;
    }
    Ok(rows.rows.len() < batch)
}

pub(in crate::cells::repository) fn backfill(
    context: &Transaction<'_>,
    batch: usize,
) -> Result<bool> {
    // An issue may span multiple batches. Resume from the full edge key and
    // copy only active forward edges, skipping reverse entries and tombstones.
    let after = context.document::<String>(CURSOR)?;
    let prefix = Direction::BlockedBy.root();
    let page = context.documents_after::<Edge>(&prefix, after.as_deref(), batch)?;
    for (key, edge) in &page {
        let blocked = key
            .strip_prefix(&prefix)
            .and_then(|suffix| suffix.split_once('/'))
            .and_then(|(number, _)| u64::from_str_radix(number, 16).ok())
            .ok_or(Error::Invalid("invalid dependency key"))?;
        let pair = Direction::BlockedBy.pair(blocked, edge.number);
        pair.project(context, true)?;
    }
    if page.len() == batch
        && let Some((key, _)) = page.last()
    {
        context.put_document(CURSOR, key)?;
        return Ok(false);
    }
    if after.is_some() {
        context.delete_document(CURSOR)?;
    }
    Ok(true)
}

fn issue(number: u64) -> Subject {
    Subject {
        kind: SubjectKind::Issue,
        number,
    }
}

pub(in crate::cells::repository) fn has_edges(
    context: &Transaction<'_>,
    number: u64,
) -> Result<bool> {
    for direction in [Direction::BlockedBy, Direction::Blocking] {
        if !context
            .documents_after::<Edge>(&direction.prefix(number), None, 1)?
            .is_empty()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

// Preview and notification delivery must agree on the last open blocker.
// Exclude the source explicitly so this works both before and after closure.
fn ready_after(context: &Transaction<'_>, number: u64) -> Result<Vec<u64>> {
    let rows = context.query(
        "SELECT e.blocked FROM discussion_index_dependencies e
                 JOIN repository_issues i ON i.number=e.blocked
                 WHERE e.blocker=? AND i.state=0 AND NOT EXISTS (
                   SELECT 1 FROM discussion_index_dependencies other
                   JOIN repository_issues b ON b.number=other.blocker
                   WHERE other.blocked=e.blocked AND other.blocker!=e.blocker AND b.state=0
                 ) ORDER BY e.blocked",
        &[integer(number)?],
    )?;
    rows.rows
        .iter()
        .map(|row| result_u64_from_row(row, 0))
        .collect()
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Impact {
    nodes: Vec<SubjectSummary>,
    edges: Vec<Pair>,
    ready: Vec<u64>,
    partial: bool,
}

pub(crate) struct GetImpact;

impl Read for GetImpact {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 494;
    type Input = u64;
    type Output = Option<Impact>;

    fn execute(context: &mut Transaction<'_>, root: u64) -> Result<Self::Output> {
        let Some(work) = issue(root).summary(context)? else {
            return Ok(None);
        };
        let open = work.state == super::SubjectState::Open;
        let mut result = Impact {
            nodes: vec![work],
            edges: Vec::new(),
            ready: Vec::new(),
            partial: false,
        };
        if !open {
            return Ok(Some(result));
        }
        search::index::ensure_ready(context)?;
        result.ready = ready_after(context, root)?;
        for direction in [Direction::BlockedBy, Direction::Blocking] {
            result.walk(context, root, direction)?;
        }
        Ok(Some(result))
    }
}

impl Impact {
    fn walk(&mut self, context: &Transaction<'_>, root: u64, direction: Direction) -> Result<()> {
        // Each side can always include all 50 direct neighbors. Expand a
        // breadth level at a time so diamonds consume only one node slot.
        const MAX_NODES: usize = 64;
        const MAX_EDGES: usize = 160;
        const DEPTH: usize = 8;
        let (source, target) = match direction {
            Direction::BlockedBy => ("blocked", "blocker"),
            Direction::Blocking => ("blocker", "blocked"),
        };
        let sql = format!(
            "SELECT e.{source},e.{target},i.title,i.state FROM json_each(?) f
           CROSS JOIN discussion_index_dependencies e ON e.{source}=f.value
           JOIN repository_issues i ON i.number=e.{target}
           WHERE i.state=0 ORDER BY e.{source},e.{target} LIMIT ?"
        );
        let mut visited = BTreeSet::from([root]);
        let mut frontier = vec![root];
        let mut remaining = MAX_EDGES;
        // A final one-row probe distinguishes a complete depth-eight chain
        // from a truncated one without loading the rest of the graph.
        for depth in 0..=DEPTH {
            let limit = if depth == DEPTH { 1 } else { remaining + 1 };
            let rows = context.query(
                &sql,
                &[
                    SqlValue::Text(serde_json::to_string(&frontier)?),
                    integer(limit as u64)?,
                ],
            )?;
            frontier.clear();
            for row in rows.rows {
                let source = result_u64_from_row(&row, 0)?;
                let target = result_u64_from_row(&row, 1)?;
                if depth == DEPTH
                    || remaining == 0
                    || (visited.len() > MAX_NODES && !visited.contains(&target))
                {
                    self.partial = true;
                    return Ok(());
                }
                if visited.insert(target) {
                    self.nodes.push(issue(target).summary_from_row(&row[2..])?);
                    frontier.push(target);
                }
                self.edges.push(direction.pair(source, target));
                remaining -= 1;
            }
            if frontier.is_empty() {
                break;
            }
        }
        Ok(())
    }
}

// Capture transitions in the same snapshot that closed or unlinked the
// blocker. Waiting for notification delivery could miss an intervening reopen.
pub(super) fn newly_unblocked(
    context: &Transaction<'_>,
    source: &activity::Event,
) -> Result<Vec<u64>> {
    let Target::Issue { number } = source.target else {
        return Ok(Vec::new());
    };
    match &source.action {
        activity::Action::IssueClosed { .. } => {
            search::index::ensure_ready(context)?;
            ready_after(context, number)
        }
        activity::Action::DependencyChanged {
            number: blocker,
            active: false,
            ..
        } if issue(*blocker).closed(context)? == Some(false)
            && issue(number).closed(context)? == Some(false)
            && !blocked(context, number, true)? =>
        {
            Ok(vec![number])
        }
        _ => Ok(Vec::new()),
    }
}

pub(in crate::cells::repository) fn blocked(
    context: &Transaction<'_>,
    number: u64,
    open: bool,
) -> Result<bool> {
    if !open {
        return Ok(false);
    }
    let edges =
        context.documents_after::<Edge>(&Direction::BlockedBy.prefix(number), None, LIMIT)?;
    if edges.is_empty() {
        return Ok(false);
    }
    let numbers = edges
        .into_iter()
        .map(|(_, edge)| integer(edge.number))
        .collect::<Result<Vec<_>>>()?;
    let placeholders = std::iter::repeat_n("?", numbers.len())
        .collect::<Vec<_>>()
        .join(",");
    // Read the blocker states in this issue snapshot. Closing a blocker needs no
    // dependent fan-out, and unblocked issues only read their empty edge prefix.
    let rows = context.query(
        &format!(
            "SELECT 1 FROM repository_issues WHERE number IN ({placeholders}) AND state = 0 LIMIT 1"
        ),
        &numbers,
    )?;
    Ok(!rows.rows.is_empty())
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct State {
    pub active: bool,
    pub version: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Edge {
    number: u64,
    version: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Item {
    work: SubjectSummary,
    version: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Page {
    pub items: Vec<Item>,
    pub next: Option<u64>,
    pub archived: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    pub issue: u64,
    pub direction: Direction,
    pub after: Option<u64>,
}

pub(crate) struct List;

impl Read for List {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 315;
    type Input = Query;
    type Output = Option<Page>;

    fn execute(context: &mut Transaction<'_>, query: Query) -> Result<Self::Output> {
        if issue(query.issue).closed(context)?.is_none() {
            return Ok(None);
        }
        let prefix = query.direction.prefix(query.issue);
        let after = query
            .after
            .map(|number| {
                validate_number(number)?;
                Ok::<_, Error>(format!("{prefix}{number:016x}"))
            })
            .transpose()?;
        let rows = context.documents_after::<Edge>(&prefix, after.as_deref(), 31)?;
        let more = rows.len() > 30;
        let mut items = Vec::with_capacity(rows.len().min(30));
        for (_, edge) in rows.into_iter().take(30) {
            let work = issue(edge.number)
                .summary(context)?
                .ok_or(Error::Invalid("dependent issue is missing"))?;
            items.push(Item {
                work,
                version: edge.version,
            });
        }
        let next = items
            .last()
            .filter(|_| more)
            .map(|row| row.work.subject.number);
        Ok(Some(Page {
            items,
            next,
            archived: settings::archived(context)?,
        }))
    }
}

pub(crate) struct Get;

impl Read for Get {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 316;
    type Input = Pair;
    type Output = Option<State>;

    fn execute(context: &mut Transaction<'_>, pair: Pair) -> Result<Self::Output> {
        if pair.blocked == pair.blocker || pair.summaries(context)?.is_none() {
            return Ok(None);
        }
        Ok(Some(context.document(&pair.key())?.unwrap_or_default()))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Edit {
    pub pair: Pair,
    pub active: bool,
    pub version: u64,
    pub actor: RepositoryAuthor,
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Outcome {
    Applied(State),
    NotFound,
    Archived,
    Conflict,
    Cycle,
    DegreeLimit,
    TraversalLimit,
}

fn check_path(context: &Transaction<'_>, pair: Pair) -> Result<Option<Outcome>> {
    let mut visited = BTreeSet::from([pair.blocker]);
    let mut pending = vec![pair.blocker];
    let mut remaining = WALK_LIMIT;
    while let Some(number) = pending.pop() {
        let edges =
            context.documents_after::<Edge>(&Direction::BlockedBy.prefix(number), None, LIMIT)?;
        let Some(left) = remaining.checked_sub(edges.len()) else {
            return Ok(Some(Outcome::TraversalLimit));
        };
        remaining = left;
        for (_, edge) in edges {
            if edge.number == pair.blocked {
                return Ok(Some(Outcome::Cycle));
            }
            if visited.insert(edge.number) {
                pending.push(edge.number);
            }
        }
    }
    Ok(None)
}

pub(crate) struct Set;

impl Mutation for Set {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 315;
    type Input = Edit;
    type Output = Outcome;

    fn execute(context: &mut Transaction<'_>, input: Edit) -> Result<MutationResult<Outcome>> {
        if settings::archived(context)? {
            return Ok(MutationResult::Rejected(Outcome::Archived));
        }
        validate_author(&input.actor)?;
        if input.version > MAX_NUMBER {
            return Err(Error::Invalid("issue dependency version is invalid"));
        }
        let pair = input.pair;
        if pair.blocked == pair.blocker {
            return Ok(MutationResult::Rejected(Outcome::Cycle));
        }
        let Some([blocked, blocker]) = pair.summaries(context)? else {
            return Ok(MutationResult::Rejected(Outcome::NotFound));
        };
        let key = pair.key();
        let prior = context.document::<State>(&key)?.unwrap_or_default();
        if prior.active == input.active
            && (input.version == prior.version || input.version + 1 == prior.version)
        {
            return Ok(MutationResult::Success(Outcome::Applied(prior)));
        }
        if prior.version != input.version {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        }
        let endpoints = [
            (Direction::BlockedBy, &blocked, &blocker),
            (Direction::Blocking, &blocker, &blocked),
        ];
        if input.active {
            for (direction, source, _) in endpoints {
                if context
                    .documents_after::<Edge>(&direction.prefix(source.subject.number), None, LIMIT)?
                    .len()
                    >= LIMIT
                {
                    return Ok(MutationResult::Rejected(Outcome::DegreeLimit));
                }
            }
            if let Some(reason) = check_path(context, pair)? {
                return Ok(MutationResult::Rejected(reason));
            }
        }
        search::index::ensure_ready(context)?;
        let state = State {
            active: input.active,
            version: next_version(prior.version)?,
        };
        // Both directions and the version tombstone share the issue transaction.
        context.put_document(&key, &state)?;
        for (direction, source, other) in endpoints {
            let number = other.subject.number;
            let index = format!("{}{number:016x}", direction.prefix(source.subject.number));
            if state.active {
                context.put_document(
                    &index,
                    &Edge {
                        number,
                        version: state.version,
                    },
                )?;
            } else {
                context.delete_document(&index)?;
            }
        }
        pair.project(context, state.active)?;
        search::index::invalidate_cursors(context)?;
        activity::append(
            context,
            Target::Issue {
                number: pair.blocked,
            },
            &input.actor,
            activity::Action::DependencyChanged {
                number: pair.blocker,
                title: blocker.title,
                active: state.active,
            },
        )?;
        advance_revision(context)?;
        Ok(MutationResult::Success(Outcome::Applied(state)))
    }
}
