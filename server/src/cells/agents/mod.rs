//! Private AgentSession authority. Only Repository start delivery creates a session.
use super::{
    Error, Result,
    application::{
        Mutation, MutationResult, Read, SqlValue, Transaction, invoke_mutation, invoke_read,
    },
    directory::IdentityKey,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

pub(super) const POOL: super::sandbox::Pool = super::sandbox::Pool {
    class: "AgentSandbox",
    binding: "AGENT_SANDBOXES",
};

mod archive;
pub(super) use archive::collect;
pub(crate) use archive::{Archive, PAGE_TARGET, Page, path as page_path};
mod command;
pub(super) use command::drive;
pub(crate) use command::{COMMAND_SECONDS, PollCommand, command_window};
mod preview;
pub(crate) use preview::{PreviewAction, PreviewFrame, ReadPreview, preview_path};
mod journal;
pub(crate) use journal::*;

pub(super) const CLASS: &str = "AgentSession";
pub(super) const NAMESPACE: &str = "AGENT_SESSIONS";
const STATE: &str = "agents/v1/session";
pub(crate) const QUEUE_MINUTES: u16 = 10;
pub(crate) const QUEUE_MS: i64 = QUEUE_MINUTES as i64 * 60_000;
pub(crate) const SESSION_MINUTES: std::ops::RangeInclusive<u16> = QUEUE_MINUTES..=7 * 24 * 60;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
pub(crate) struct Key {
    pub repository: Uuid,
    pub session: Uuid,
}

impl Key {
    pub(super) fn name(self) -> String {
        format!("{}:{}", self.repository, self.session)
    }

    pub(super) fn parse(name: &str) -> Result<Self> {
        let invalid = || Error::Invalid("invalid AgentSession address");
        let (repository, session) = name.split_once(':').ok_or_else(invalid)?;
        let key = Self {
            repository: Uuid::parse_str(repository).map_err(|_| invalid())?,
            session: Uuid::parse_str(session).map_err(|_| invalid())?,
        };
        if key.repository.is_nil() || key.session.is_nil() || key.name() != name {
            return Err(invalid());
        }
        Ok(key)
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FileRange {
    pub path: String,
    pub start: usize,
    pub end: usize,
}

impl FileRange {
    pub fn valid(&self) -> bool {
        !self.path.is_empty()
            && self.path.len() <= 1024
            && !self
                .path
                .split('/')
                .any(|part| matches!(part, "" | "." | ".."))
            && !self.path.chars().any(char::is_control)
            && self.start > 0
            && self.end >= self.start
            && self.end - self.start < 100
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LogRange {
    pub start: usize,
    pub end: usize,
}

impl LogRange {
    pub(crate) fn valid(self) -> bool {
        self.start > 0 && self.end >= self.start && self.end - self.start < 100
    }

    // Only omission selects the page. A malformed or null range must
    // never broaden disclosure to include other lines and annotations.
    fn present<'de, D: serde::Deserializer<'de>>(
        input: D,
    ) -> std::result::Result<Option<Self>, D::Error> {
        Self::deserialize(input).map(Some)
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Selection {
    File(FileRange),
    Answer {
        session: Uuid,
        seq: usize,
    },
    Comparison {
        pull: u64,
        base: String,
    },
    Review {
        pull: u64,
        base: String,
        thread: u64,
        version: u64,
    },
    Failure {
        run: Uuid,
        attempt: u32,
        job: String,
        cursor: usize,
        #[serde(skip_serializing_if = "Option::is_none")]
        comparison: Option<TestedPull>,
        #[serde(
            default,
            deserialize_with = "LogRange::present",
            skip_serializing_if = "Option::is_none"
        )]
        range: Option<LogRange>,
    },
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TestedPull {
    pub pull: u64,
    pub base: String,
    pub tested: String,
}

fn hex(s: &str, length: usize) -> bool {
    s.len() == length
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

impl Selection {
    pub(crate) fn valid(&self) -> bool {
        match self {
            Self::File(file) => file.valid(),
            Self::Answer { session, seq } => !session.is_nil() && *seq > 0,
            Self::Comparison { pull, base } => *pull > 0 && hex(base, 40),
            Self::Review {
                pull,
                thread,
                version,
                base,
            } => *pull > 0 && *thread > 0 && *version > 0 && hex(base, 40),
            Self::Failure {
                run,
                attempt,
                job,
                comparison,
                range,
                ..
            } => {
                !run.is_nil()
                    && *attempt > 0
                    && !job.is_empty()
                    && job.len() <= 128
                    && !job.chars().any(char::is_control)
                    && range.is_none_or(LogRange::valid)
                    && comparison
                        .as_ref()
                        .is_none_or(|c| c.pull > 0 && hex(&c.base, 40) && hex(&c.tested, 40))
            }
        }
    }

    // Comparisons and rendered job pages are immutable. A review also needs
    // the comment version and moderation check in the feedback reader.
    pub(crate) fn comparison(&self) -> Option<(u64, &str)> {
        match self {
            Self::Comparison { pull, base } => Some((*pull, base)),
            Self::Failure {
                comparison: Some(c),
                ..
            } => Some((c.pull, &c.base)),
            _ => None,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Ask {
    pub repository: Uuid,
    pub owner_epoch: u32,
    pub actor: IdentityKey,
    pub request_id: Uuid,
    // The auth store's opaque lookup digest, never the browser cookie.
    pub login: [u8; 32],
    pub issue: Option<(u64, u64)>,
    pub selection: Option<Selection>,
    pub branch: String,
    pub expected_head: String,
    pub profile_digest: String,
    pub execute: bool,
    pub develop: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_minutes: Option<u16>,
    pub prompt: String,
}

pub(crate) const PROMPT_BYTES: usize = 16 * 1024;

// A prompt must fit in one 32 KiB replay page with its event envelope.
// An escaped string can be much larger than its UTF-8 input.
pub(crate) fn prompt_fits(prompt: &str) -> serde_json::Result<bool> {
    Ok(prompt.len() <= PROMPT_BYTES && serde_json::to_vec(prompt)?.len() <= 30 * 1024)
}

impl Ask {
    pub(crate) fn validate(&self) -> Result<()> {
        self.actor.validate()?;
        if (self.develop && !self.execute) || self.repository.is_nil()
            || self.session_minutes.is_some_and(|m| !self.execute || !SESSION_MINUTES.contains(&m))
            || self.request_id.is_nil()
            || self.selection.as_ref().is_some_and(|selection| {
                !self.execute || !selection.valid()
                    || (matches!(selection, Selection::Answer { .. }) && (!self.develop || self.issue.is_some()))
            })
            || self.issue.is_some_and(|(number, version)| number == 0 || version == 0)
            || !Source::valid_tip(&self.branch, &self.expected_head)
            || !hex(&self.profile_digest, 64)
            || self.prompt.trim().is_empty()
            || !prompt_fits(&self.prompt)?
            // Leave room for the turn key, scope and digests in the inline record.
            || serde_json::to_vec(self)?.len() > 63 * 1024
        {
            return Err(Error::Invalid("invalid AgentSession input"));
        }
        Ok(())
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FirstTurn {
    pub key: Key,
    pub ask: Ask,
    pub created_ms: i64,
}

impl FirstTurn {
    pub(super) fn queue_deadline(&self) -> i64 {
        self.created_ms.saturating_add(QUEUE_MS)
    }

    pub(super) fn deadline(&self) -> i64 {
        let minutes = self.ask.session_minutes.unwrap_or(QUEUE_MINUTES);
        self.created_ms.saturating_add(i64::from(minutes) * 60_000)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct State {
    format: u8,
    digest: [u8; 32],
    scope: [u8; 32],
    turn: Option<FirstTurn>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Queued,
    Expired,
}

fn scope(key: Key, actor: &IdentityKey, epoch: u32) -> Result<[u8; 32]> {
    Ok(*blake3::hash(&serde_json::to_vec(&(key, actor, epoch))?).as_bytes())
}

fn state(ctx: &Transaction<'_>) -> Result<Option<State>> {
    let saved = ctx.document::<State>(STATE)?;
    if saved.as_ref().is_some_and(|s| s.format != 1) {
        return Err(Error::SchemaUnavailable);
    }
    Ok(saved)
}

pub(super) fn initialize(ctx: &Transaction<'_>, key: Key, create: bool) -> Result<()> {
    if ctx
        .query(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='agent_session_identity'",
            &[],
        )?
        .rows
        .is_empty()
    {
        if !create {
            return Err(Error::NotInitialized);
        }
        ctx.install_schema(include_str!("../agent_session.sql"))?;
        ctx.query(
            "INSERT INTO agent_session_identity(singleton,name) VALUES(1,?)",
            &[SqlValue::Text(key.name())],
        )?;
    }
    if ctx
        .query(
            "SELECT name FROM agent_session_identity WHERE singleton=1",
            &[],
        )?
        .rows
        != [vec![SqlValue::Text(key.name())]]
    {
        return Err(Error::Invalid("AgentSession identity mismatch"));
    }
    Ok(())
}

pub(super) struct Start;

impl Mutation for Start {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 1;
    type Input = FirstTurn;
    type Output = Key;

    fn execute(ctx: &mut Transaction<'_>, input: FirstTurn) -> Result<MutationResult<Key>> {
        let key = input.key;
        input.ask.validate()?;
        if key.repository != input.ask.repository
            || key.session.is_nil()
            || input.created_ms < 0
            || input.created_ms > ctx.now_ms().saturating_add(30_000)
        {
            return Err(Error::Invalid("invalid AgentSession start"));
        }
        let digest = *blake3::hash(&serde_json::to_vec(&input)?).as_bytes();
        // Every delivery gets a fresh transport ID. The original decision
        // survives both transport receipt expiry and prompt erasure.
        if let Some(saved) = state(ctx)? {
            if saved.digest != digest {
                return Err(Error::RequestConflict);
            }
        } else {
            if input.queue_deadline() <= ctx.now_ms() {
                return Err(Error::Expired);
            }
            let wake = if input.ask.execute {
                ctx.now_ms()
            } else {
                input.deadline()
            };
            ctx.set_alarm(Some(wake))?;
            ctx.put_document(
                STATE,
                &State {
                    format: 1,
                    digest,
                    scope: scope(key, &input.ask.actor, input.ask.owner_epoch)?,
                    turn: Some(input),
                },
            )?;
        }
        Ok(MutationResult::Success(key))
    }
}

#[derive(Clone)]
pub(crate) struct Wake {
    pub key: Key,
    pub actor: IdentityKey,
    pub login: [u8; 32],
}

pub(super) fn alarm(ctx: &Transaction<'_>) -> Result<Option<Wake>> {
    let mut saved = state(ctx)?.ok_or(Error::NotInitialized)?;
    let Some(turn) = saved.turn.take() else {
        return Ok(None);
    };
    if turn.deadline() > ctx.now_ms() {
        if turn.ask.execute {
            let mut log = Journal::load(ctx, turn.key, &turn.ask.actor, turn.ask.owner_epoch)?;
            if log.status() == "queued" {
                if log.interrupt_overdue(ctx)? {
                    return Ok(None);
                }
                // Reserve the next wake before handing off. Overload or an owner
                // restart can lose a local notification but never the turn.
                ctx.set_alarm(Some(
                    turn.deadline().min(ctx.now_ms().saturating_add(30_000)),
                ))?;
                return Ok(Some(Wake {
                    key: turn.key,
                    actor: turn.ask.actor,
                    login: turn.ask.login,
                }));
            }
            log.schedule(ctx)?;
        } else {
            ctx.set_alarm(Some(turn.deadline()))?;
        }
        return Ok(None);
    }
    erase(ctx, saved, &turn)?;
    Ok(None)
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Erase {
    pub key: Key,
    pub actor: IdentityKey,
    pub epoch: u32,
}

impl Mutation for Erase {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 3;
    type Input = Self;
    type Output = ();

    fn execute(ctx: &mut Transaction<'_>, input: Self) -> Result<MutationResult<()>> {
        let mut saved = state(ctx)?.ok_or(Error::NotInitialized)?;
        if saved.scope != scope(input.key, &input.actor, input.epoch)? {
            return Err(Error::AccessDenied);
        }
        if let Some(turn) = saved.turn.take() {
            erase(ctx, saved, &turn)?
        }
        Ok(MutationResult::Success(()))
    }
}

fn erase(ctx: &Transaction<'_>, saved: State, turn: &FirstTurn) -> Result<()> {
    // Fence disclosure and transfer all outstanding keys to cleanup atomically.
    archive::retire(ctx, turn)?;
    ctx.delete_document(journal::LOG)?;
    ctx.put_document(STATE, &saved)?;
    ctx.query(
        "UPDATE agent_session_identity SET app_revision=app_revision+1 WHERE singleton=1",
        &[],
    )?;
    command::erase(ctx)
}

pub(crate) struct Inspect;

impl Read for Inspect {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 1;
    type Input = (Key, IdentityKey, u32);
    type Output = Status;

    fn execute(ctx: &mut Transaction<'_>, (key, actor, epoch): Self::Input) -> Result<Status> {
        let saved = state(ctx)?.ok_or(Error::NotInitialized)?;
        if saved.scope != scope(key, &actor, epoch)? {
            return Err(Error::AccessDenied);
        }
        Ok(match saved.turn {
            Some(turn) if turn.deadline() > ctx.now_ms() => Status::Queued,
            _ => Status::Expired,
        })
    }
}

/// Private tool binding. The prompt never enters the browser-facing read path.
#[derive(Serialize, Deserialize)]
pub(crate) struct Source {
    pub capture: Option<Key>,
    pub execute: bool,
    pub login: [u8; 32],
    pub profile_digest: String,
    pub branch: String,
    pub head: String,
    pub issue: Option<(u64, u64)>,
    pub selection: Option<Selection>,
}

pub(crate) struct ReadSource;

impl Read for ReadSource {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 2;
    type Input = (Key, IdentityKey, u32);
    type Output = Source;

    fn execute(ctx: &mut Transaction<'_>, (key, actor, epoch): Self::Input) -> Result<Source> {
        let saved = state(ctx)?.ok_or(Error::NotInitialized)?;
        if saved.scope != scope(key, &actor, epoch)? {
            return Err(Error::AccessDenied);
        }
        let turn = saved
            .turn
            .filter(|t| t.deadline() > ctx.now_ms())
            .ok_or(Error::Expired)?;
        Ok(Source::from_ask(key, turn.ask))
    }
}

impl Source {
    pub(crate) fn valid_tip(branch: &str, head: &str) -> bool {
        branch.starts_with("refs/heads/")
            && branch.len() <= 1024
            && crab_git::validate_push_refname(branch).is_ok()
            && hex(head, 40)
            && head.bytes().any(|b| b != b'0')
    }

    pub(crate) fn from_ask(key: Key, ask: Ask) -> Self {
        Self {
            capture: ask.develop.then_some(key),
            execute: ask.execute,
            login: ask.login,
            profile_digest: ask.profile_digest,
            branch: ask.branch,
            head: ask.expected_head,
            issue: ask.issue,
            selection: ask.selection,
        }
    }
}

pub(super) fn write(
    ctx: &mut Transaction<'_>,
    key: Key,
    id: u32,
    input: Value,
) -> Result<MutationResult<Value>> {
    if input["key"] != serde_json::to_value(key)? {
        return Err(Error::Invalid("invalid AgentSession command"));
    }
    match id {
        Start::ID => invoke_mutation::<Start>(ctx, input),
        Erase::ID => invoke_mutation::<Erase>(ctx, input),
        Update::ID => invoke_mutation::<Update>(ctx, input),
        _ => Err(Error::Invalid("invalid AgentSession command")),
    }
}

pub(super) fn read(ctx: &mut Transaction<'_>, key: Key, id: u32, input: Value) -> Result<Value> {
    if input[0] != serde_json::to_value(key)? {
        return Err(Error::Invalid("invalid AgentSession read"));
    }
    match id {
        ReadPreview::ID => invoke_read::<ReadPreview>(ctx, input),
        PollCommand::ID => invoke_read::<PollCommand>(ctx, input),
        History::ID => invoke_read::<History>(ctx, input),
        Inspect::ID => invoke_read::<Inspect>(ctx, input),
        ReadSource::ID => invoke_read::<ReadSource>(ctx, input),
        _ => Err(Error::Invalid("invalid AgentSession read")),
    }
}
