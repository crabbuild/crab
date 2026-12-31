//! ActionRun owns page admission and manifests. Repository storage gets only
//! the text that the signed approval lets a log show.
use super::{
    Error, Result,
    action_output::Target,
    actions::{self, Key, Run},
    application::{Read, Transaction},
    executor::LOG_PAGE_BYTES as PAGE_BYTES,
};
use crate::{actions::plan::MAX_STEPS, repository::Repository, server::Server};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

const EXPIRY: &str = "actions/v1/log-expiry";
const OPEN: &str = "actions/v1/log-open/";
// The runner shares these among the steps of a job.
const JOB_PAGES: usize = 64;
const JOB_BYTES: u64 = 16 * 1024 * 1024;
const STREAM_BYTES: u32 = 4 * 1024 * 1024;
const RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// What a log shows of the output of a workflow.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Visible {
    /// Lines that equal one of these. All others are redacted.
    Lines(Vec<String>),
    Text,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Stream {
    bytes: u32,
    // Lines the last page of a step had no room for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    omitted: Option<u32>,
    lines: Vec<Option<Line>>,
    times_ms: Vec<u64>,
}

// The guest reports the number of an approved line. It sends text only if the
// approval lets the log show all output.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
enum Line {
    Approved(u8),
    Text(String),
}

#[derive(Default, Serialize)]
struct Rendered {
    bytes: u32,
    lines: Vec<String>,
    times_ms: Vec<u64>,
}

impl Rendered {
    // Place a line the server wrote itself among the captured ones.
    fn insert(&mut self, at: usize, text: String, time: u64) {
        self.lines.insert(at, text);
        self.times_ms.insert(at, time);
    }
}

// This line explains the output before it. The sandbox clock may run ahead, so
// never let a reader sort it any earlier.
fn explain([stdout, stderr]: &mut [Rendered; 2], message: String, at: Option<i64>) {
    let time = [&*stdout, &*stderr]
        .into_iter()
        .filter_map(|stream| stream.times_ms.last().copied())
        .chain(at.and_then(|at| at.try_into().ok()))
        .max()
        .unwrap_or_default();
    stderr.insert(stderr.lines.len(), message, time);
}

impl Stream {
    // Add lines of the same page that arrived later. The checks of the
    // complete page find a sum that is too large.
    fn extend(&mut self, later: Self) {
        self.bytes = self.bytes.saturating_add(later.bytes);
        self.omitted = later.omitted.or(self.omitted);
        self.lines.extend(later.lines);
        self.times_ms.extend(later.times_ms);
    }

    fn render(&self, visible: &Visible) -> Result<Rendered> {
        if self.bytes > STREAM_BYTES
            || self.lines.len() > 256
            || (self.bytes == 0) != self.lines.is_empty()
        {
            return Err(Error::Invalid("Invalid Actions log size"));
        }
        if self.times_ms.len() != self.lines.len()
            || !self.times_ms.is_sorted()
            || self.times_ms.last() > Some(&253_402_300_799_999)
        {
            return Err(Error::Invalid("Invalid Actions log timestamps"));
        }
        let line = |line: &Option<Line>| match (line, visible) {
            (None, Visible::Lines(_)) => Some("[redacted]".to_owned()),
            (Some(Line::Approved(index)), Visible::Lines(lines)) => {
                lines.get(usize::from(*index)).cloned()
            }
            (Some(Line::Text(text)), Visible::Text)
                if !text.contains(|c: char| c.is_control() && c != '\t') =>
            {
                Some(text.clone())
            }
            _ => None,
        };
        let lines = self.lines.iter().map(line).collect::<Option<_>>();
        let mut rendered = Rendered {
            bytes: self.bytes,
            lines: lines.ok_or(Error::Invalid("Unknown Actions log line"))?,
            times_ms: self.times_ms.clone(),
        };
        if let (Some(count), Some(&time)) = (self.omitted, self.times_ms.first()) {
            rendered.insert(0, format!("[{count} lines not recorded]"), time);
        }
        Ok(rendered)
    }
}

/// Why a step failed or warned, beyond its own output. The guest reports only
/// the code, so it cannot place text in a log.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Notice {
    Timeout,
    Output,
    Commands,
    State,
    Directory,
    Program,
    Node,
    Spawn,
    Disk,
    Checkout,
    Restore,
    Invalid,
    Missing,
    Duplicate,
    Empty,
    CacheMiss,
}

impl Notice {
    fn text(self) -> &'static str {
        match self {
            Self::Timeout => "The step reached its time limit.",
            Self::Output => {
                "The step stopped because its output exceeds 4 MiB per stream or 16 MiB per job."
            }
            Self::Commands => {
                "GITHUB_OUTPUT, GITHUB_ENV or GITHUB_PATH has an entry that Crab cannot use or exceeds 16 KiB."
            }
            Self::State => "Step outputs and environment values exceed 16 KiB for this job.",
            Self::Directory => "The working directory does not exist in the workspace.",
            Self::Program => {
                "The program of this action does not exist. Commit the built files of a JavaScript action."
            }
            Self::Node => {
                "Node.js could not be set up. The runner image has version 22. Others need a connection that the approval of this workflow allows, for example to nodejs.org."
            }
            Self::Spawn => {
                "The command could not start. The job may have reached its limit of 400 processes."
            }
            Self::Disk => "The job has used all of its disk space.",
            Self::Checkout => "Git could not check out the commit.",
            Self::Restore => {
                "The files could not be restored. A destination may be a link or a folder."
            }
            Self::Invalid => {
                "The files cannot be stored. Check for links and special files, more than 1,024 files or more than 16 MiB."
            }
            Self::Missing => "This run has no artifact with that name.",
            Self::Duplicate => "This run already has an artifact with that name.",
            Self::Empty => "No files were found at the given path.",
            Self::CacheMiss => "No cache entry matches the key.",
        }
    }
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Step {
    part: usize,
    exit: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notice: Option<Notice>,
    stdout: Stream,
    stderr: Stream,
}

impl Step {
    fn render(&self, visible: &Visible) -> Result<[Rendered; 2]> {
        Ok([self.stdout.render(visible)?, self.stderr.render(visible)?])
    }

    // Why the step failed, or a warning if it succeeded.
    fn message(&self, error: Option<&str>) -> Option<String> {
        let text = error.or_else(|| self.notice.map(Notice::text))?;
        let failed = error.is_some() || self.exit.is_some_and(|code| code != 0);
        let level = if failed { "Error" } else { "Warning" };
        Some(format!("{level}: {text}"))
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Chunk {
    // Errors with a source position that no page before it has.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    annotations: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recorded_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failed_exit: Option<u8>,
    // The server writes this text. A page body never supplies it.
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    bytes: u64,
    index: usize,
    part: usize,
    partial: bool,
    digest: String,
    stdout: u32,
    stderr: u32,
}

/// The lines of a page that is not complete. They stay here after the page is
/// stored, because a replay of its last record joins them again.
#[derive(Serialize, Deserialize)]
struct Open {
    index: usize,
    label: Option<String>,
    recorded_ms: i64,
    page: Step,
}

#[derive(Serialize, Deserialize)]
struct Log {
    visible: Visible,
    pages: Vec<Chunk>,
    pending: Option<Chunk>,
    deleted: usize,
    sealed: bool,
    digest: String,
}

fn key(job: usize) -> String {
    format!("actions/v1/log/{job:02}")
}

fn open_key(job: usize) -> String {
    format!("{OPEN}{job:02}")
}

pub(super) fn path(
    repo: &Repository,
    key: Key,
    job: usize,
    cursor: usize,
) -> object_store::path::Path {
    repo.layout.repo_path(&format!(
        "actions/logs/v1/{}/{}/{}/{job}/{cursor}",
        key.repository, key.run, key.attempt
    ))
}

fn expired_key(job: usize) -> String {
    format!("actions/v1/log-expired/{job:02}")
}

impl Log {
    fn new(visible: Visible) -> Self {
        Self {
            visible,
            pages: vec![],
            pending: None,
            deleted: 0,
            sealed: false,
            digest: String::new(),
        }
    }

    // Each step's final chunk includes its earlier partial counts. Use
    // only those totals and the current cumulative pair, never page sums.
    fn check_bytes(&self, stdout: u32, stderr: u32) -> Result<()> {
        if stdout > STREAM_BYTES || stderr > STREAM_BYTES {
            return Err(Error::Invalid("Actions log stream limit"));
        }
        let prior: u64 = self
            .pages
            .iter()
            .filter(|page| !page.partial)
            .map(|page| u64::from(page.stdout) + u64::from(page.stderr))
            .sum();
        if prior + u64::from(stdout) + u64::from(stderr) > JOB_BYTES {
            return Err(Error::Invalid("Actions job output limit"));
        }
        Ok(())
    }

    // The step and part that follow the last page.
    fn next(&self) -> (usize, usize) {
        match self.pages.last() {
            None => (0, 0),
            Some(page) if page.partial => (page.index, page.part + 1),
            Some(page) => (page.index + 1, 0),
        }
    }

    fn digest(&self, run: &Run, job: usize) -> Result<String> {
        let data = serde_json::to_vec(&(
            run.key,
            job,
            &run.enrollment,
            &self.visible,
            &self.pages,
            self.sealed,
        ))?;
        Ok(format!("{:x}", Sha256::digest(data)))
    }

    fn load(ctx: &Transaction<'_>, run: &Run, job: usize) -> Result<Option<Self>> {
        let log = ctx.document::<Self>(&key(job))?;
        if let Some(log) = &log
            && log.digest != log.digest(run, job)?
        {
            return Err(Error::Invalid("Actions log integrity failure"));
        }
        Ok(log)
    }
}

/// The step and part where a failure belongs. None once the log is complete.
pub(super) fn position(
    ctx: &Transaction<'_>,
    run: &Run,
    job: usize,
) -> Result<Option<(usize, usize)>> {
    Ok(match Log::load(ctx, run, job)? {
        None => Some((0, 0)),
        Some(log) => (!log.sealed).then(|| log.next()),
    })
}

pub(super) struct Record<'a> {
    pub run: &'a Run,
    pub job: usize,
    pub index: usize,
    pub label: Option<&'a str>,
    pub visible: &'a Visible,
    pub partial: bool,
    pub seal: bool,
    // Why the server itself ended the step.
    pub error: Option<&'a str>,
}

impl Record<'_> {
    fn log(&self, ctx: &Transaction<'_>) -> Result<Log> {
        let log =
            Log::load(ctx, self.run, self.job)?.unwrap_or_else(|| Log::new(self.visible.clone()));
        if !actions::permits(ctx)?.contains(&self.job)
            || log.visible != *self.visible
            || self.index >= MAX_STEPS
            || ctx.document::<i64>(EXPIRY)?.is_some()
        {
            return Err(Error::RequestConflict);
        }
        Ok(log)
    }

    // The page with the lines that arrived before these.
    fn page(&self, ctx: &Transaction<'_>, value: Value) -> Result<Step> {
        let page: Step =
            serde_json::from_value(value).map_err(|_| Error::Invalid("Invalid Actions log"))?;
        if let Some(open) = ctx.document::<Open>(&open_key(self.job))?
            && (open.index, open.page.part) == (self.index, page.part)
        {
            let Step {
                mut stdout,
                mut stderr,
                ..
            } = open.page;
            stdout.extend(page.stdout);
            stderr.extend(page.stderr);
            return Ok(Step {
                stdout,
                stderr,
                ..page
            });
        }
        Ok(page)
    }

    /// Lets readers follow lines whose page is not complete.
    pub(super) fn append(&self, ctx: &Transaction<'_>, value: Value) -> Result<()> {
        let page = self.page(ctx, value)?;
        page.render(self.visible)?;
        let mut log = self.log(ctx)?;
        if log.sealed || log.pending.is_some() || log.next() != (self.index, page.part) {
            return Err(Error::RequestConflict);
        }
        if page.exit.is_some()
            || page.notice.is_some()
            || serde_json::to_vec(&page)?.len() > PAGE_BYTES
        {
            return Err(Error::Invalid("Invalid Actions log lines"));
        }
        let open = Open {
            index: self.index,
            label: self.label.map(str::to_owned),
            recorded_ms: ctx.now_ms(),
            page,
        };
        ctx.put_document(&open_key(self.job), &open)?;
        if log.digest.is_empty() {
            log.digest = log.digest(self.run, self.job)?;
            ctx.put_document(&key(self.job), &log)?;
        }
        Ok(())
    }

    pub(super) fn reserve(&self, ctx: &Transaction<'_>, value: Value) -> Result<Publication> {
        let step = self.page(ctx, value)?;
        let streams = step.render(self.visible)?;
        let mut log = self.log(ctx)?;
        if self.partial
            && (step.exit.is_some() || self.seal || streams.iter().all(|s| s.lines.is_empty()))
        {
            return Err(Error::Invalid("Invalid Actions log chunk"));
        }
        let body = Bytes::from(serde_json::to_vec(&step)?);
        if body.len() > PAGE_BYTES {
            return Err(Error::Invalid("Actions log page limit"));
        }
        let digest = format!("{:x}", Sha256::digest(&body));
        // A lost delivery may replay only the last immutable page. Sealing
        // is separate because termination can arrive after the final line.
        let last = log.pages.last();
        if let Some(prior) = last.filter(|p| (p.index, p.part) == (self.index, step.part)) {
            if prior.digest != digest || prior.partial != self.partial || log.pending.is_some() {
                return Err(Error::RequestConflict);
            }
            return Ok(Publication {
                cursor: log.pages.len() - 1,
                chunk: prior.clone(),
                body: None,
            });
        }
        if log.sealed || log.next() != (self.index, step.part) {
            return Err(Error::RequestConflict);
        }
        // Another page must follow a partial one.
        if log.pages.len() + usize::from(self.partial) >= JOB_PAGES {
            return Err(Error::Invalid("Actions log page limit"));
        }
        let mut stdout = step.stdout.bytes;
        let mut stderr = step.stderr.bytes;
        if let Some(p) = last.filter(|p| p.partial) {
            stdout += p.stdout;
            stderr += p.stderr;
        }
        log.check_bytes(stdout, stderr)?;
        // The checked job manifest can then locate diagnostics without
        // downloading every log page. Bound their size in the manifest.
        let mut known: BTreeSet<_> = log.pages.iter().flat_map(|p| &p.annotations).collect();
        let mut annotations = Vec::new();
        for line in streams.iter().flat_map(|stream| &stream.lines) {
            let found = line.starts_with("::error ") && line.len() <= 512;
            if found && known.len() < 50 && known.insert(line) {
                annotations.push(line.clone());
            }
        }
        let mut chunk = Chunk {
            annotations,
            failed_exit: step.exit.filter(|code| *code != 0),
            message: step.message(self.error),
            recorded_ms: Some(ctx.now_ms()),
            label: self.label.filter(|_| step.part == 0).map(str::to_owned),
            bytes: body.len() as u64,
            index: self.index,
            part: step.part,
            partial: self.partial,
            digest,
            stdout,
            stderr,
        };
        if let Some(prior) = &log.pending {
            // On a lost write, preserve the first reservation's display data.
            // The digest comparison below still verifies the full step body.
            chunk.recorded_ms = prior.recorded_ms;
            chunk.label.clone_from(&prior.label);
            chunk.message.clone_from(&prior.message);
            chunk.failed_exit = prior.failed_exit;
            if *prior != chunk {
                return Err(Error::RequestConflict);
            }
        } else {
            log.pending = Some(chunk.clone());
            // Pending writes stay invisible and cannot change the digest of a live read.
            log.digest = log.digest(self.run, self.job)?;
            ctx.put_document(&key(self.job), &log)?;
        }
        Ok(Publication {
            cursor: log.pages.len(),
            chunk,
            body: Some(body),
        })
    }

    pub(super) fn commit(&self, ctx: &Transaction<'_>, Verified(page): Verified) -> Result<()> {
        let mut log = Log::load(ctx, self.run, self.job)?.ok_or(Error::RequestConflict)?;
        if !actions::permits(ctx)?.contains(&self.job) || ctx.document::<i64>(EXPIRY)?.is_some() {
            return Err(Error::RequestConflict);
        }
        if page.body.is_some() {
            if log.pages.len() != page.cursor || log.pending.as_ref() != Some(&page.chunk) {
                return Err(Error::RequestConflict);
            }
            log.pending = None;
            log.pages.push(page.chunk);
        } else {
            if log.pages.last() != Some(&page.chunk) || log.pending.is_some() {
                return Err(Error::RequestConflict);
            }
            if log.sealed || !self.seal {
                return Ok(());
            }
        }
        log.sealed = self.seal;
        log.digest = log.digest(self.run, self.job)?;
        ctx.put_document(&key(self.job), &log)
    }
}

pub(super) struct Publication {
    cursor: usize,
    chunk: Chunk,
    body: Option<Bytes>,
}

// Only a successful storage operation or an exact committed replay can
// authorize the manifest transaction.
pub(super) struct Verified(Publication);

impl Publication {
    pub(super) async fn store(self, server: &Server, run: &Run, job: usize) -> Result<Verified> {
        let Some(body) = &self.body else {
            return Ok(Verified(self));
        };
        let repo = server
            .repositories
            .by_id(run.key.repository)
            .filter(|r| r.ownership_epoch == run.owner_epoch)
            .ok_or(Error::AccessDenied)?;
        let target = path(&repo, run.key, job, self.cursor);
        server
            .reserve_asset_storage(&repo, &target, self.chunk.bytes)
            .await
            .map_err(Error::sdk)?;
        // Lost PUT replies replay a strict create. Never overwrite a different page.
        if let crab_storage::ImmutableCreateOutcome::Existing { bytes, .. } = repo
            .store
            .create_or_read_immutable(&target, body.clone(), self.chunk.bytes)
            .await
            .map_err(Error::sdk)?
            && bytes != *body
        {
            return Err(Error::RequestConflict);
        }
        Ok(Verified(self))
    }
}

#[derive(Deserialize, Serialize)]
struct StoredPage {
    job: usize,
    cursor: usize,
    chunk: Chunk,
    visible: Visible,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Receipt {
    value: Value,
    object: Option<StoredPage>,
}

impl Receipt {
    pub(crate) async fn read(mut self, repo: &Repository, key: Key) -> Result<Value> {
        let Some(StoredPage {
            job,
            cursor,
            chunk,
            visible,
        }) = self.object
        else {
            return Ok(self.value);
        };
        if repo.id != key.repository || !(1..=PAGE_BYTES as u64).contains(&chunk.bytes) {
            return Err(Error::RequestConflict);
        }
        let (body, _) = repo
            .store
            .get_with_etag_bounded(&path(repo, key, job, cursor), chunk.bytes)
            .await
            .map_err(Error::sdk)?;
        if body.len() as u64 != chunk.bytes
            || format!("{:x}", Sha256::digest(&body)) != chunk.digest
        {
            return Err(Error::Invalid("Actions log chunk integrity failure"));
        }
        let step: Step = serde_json::from_slice(&body)?;
        let mut streams = step.render(&visible)?;
        if let Some(message) = chunk.message {
            explain(&mut streams, message, chunk.recorded_ms);
        }
        let [stdout, stderr] = streams;
        self.value["step"] = json!({
            "index":chunk.index,"part":step.part,"partial":chunk.partial,"exit":step.exit,
            "stdout":stdout,"stderr":stderr,"recorded_ms":chunk.recorded_ms,
        });
        Ok(self.value)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Page {
    pub run: Run,
    pub job: String,
    pub cursor: usize,
}

impl Read for Page {
    const RETRY_UNAVAILABLE: bool = true;
    const CLASS: &'static str = actions::CLASS;
    const ID: u32 = 3;
    type Input = Self;
    type Output = Option<Receipt>;

    fn execute(ctx: &mut Transaction<'_>, page: Self) -> Result<Option<Receipt>> {
        let metadata = |value| Receipt {
            value,
            object: None,
        };
        if ctx.document::<Run>(actions::STATE)?.as_ref() != Some(&page.run) {
            return Err(Error::RequestConflict);
        }
        let Some(index) = ctx
            .documents_after::<crate::actions::plan::Job>("actions/v1/jobs/", None, 32)?
            .into_iter()
            .position(|(_, job)| job.id == page.job)
        else {
            return Ok(None);
        };
        let expires = ctx.document::<i64>(EXPIRY)?;
        let retained = expires.is_none_or(|at| ctx.now_ms() < at);
        // The host that ran the job can be gone without a word in its log.
        let lost = actions::lost(ctx, index)?.filter(|_| retained);
        let log = match Log::load(ctx, &page.run, index)? {
            Some(log) => log,
            None if lost.is_some() => Log::new(Visible::Lines(vec![])),
            None => return Ok(ctx.document(&expired_key(index))?.map(metadata)),
        };
        if !retained {
            return Ok(Some(metadata(expired(&log))));
        }
        // The page after the last stored one can already have lines.
        let mut open = Value::Null;
        if page.cursor == log.pages.len() && !log.sealed {
            let (step, part) = log.next();
            let lines = ctx
                .document::<Open>(&open_key(index))?
                .filter(|lines| (lines.index, lines.page.part) == (step, part));
            let (mut streams, label, recorded) = match lines {
                Some(l) => (l.page.render(&log.visible)?, l.label, Some(l.recorded_ms)),
                None => (Default::default(), None, lost.map(|(at, _)| at)),
            };
            if let Some((at, end)) = lost {
                explain(&mut streams, format!("Error: {}", end.text()), Some(at));
            }
            if let Some(recorded_ms) = recorded {
                let [stdout, stderr] = streams;
                open = json!({
                    "index":step,"label":label,"part":part,"partial":true,
                    "exit":null,"stdout":stdout,"stderr":stderr,"recorded_ms":recorded_ms,
                });
            }
        }
        if page.cursor > log.pages.len() || (log.pages.is_empty() && open.is_null()) {
            return Ok(None);
        }
        let mut annotations = BTreeMap::new();
        for (cursor, chunk) in log.pages.iter().enumerate() {
            for command in &chunk.annotations {
                annotations.insert(command.clone(), cursor);
            }
        }
        let object = log.pages.get(page.cursor).cloned().map(|chunk| StoredPage {
            job: index,
            cursor: page.cursor,
            chunk,
            visible: log.visible,
        });
        let next = page.cursor + usize::from(object.is_some());
        // Step navigation comes from the checked manifest. Do not read log
        // objects until the caller selects a page.
        let mut steps = Vec::new();
        let mut labels = Vec::new();
        let mut failures = BTreeMap::new();
        for (cursor, chunk) in log.pages.iter().enumerate() {
            if let Some(exit) = chunk.failed_exit {
                failures.insert(chunk.index, (cursor, exit));
            }
            if steps.last().map(|&(index, _)| index) != Some(chunk.index) {
                steps.push((chunk.index, cursor));
                labels.push(chunk.label.as_deref());
            }
        }
        let value = json!({"job":page.job,"annotations":annotations,"steps":steps,"labels":labels,"failures":failures,"cursor":page.cursor,"step":null,"open":open,"next":next,
            "complete":log.sealed,"eof":log.sealed && next==log.pages.len(),"sha256":log.digest,
            "expires_ms":expires});
        Ok(Some(Receipt { value, object }))
    }
}

fn expired(log: &Log) -> Value {
    json!({"expired":true,"complete":log.sealed,"sha256":log.digest,"pages":log.pages.len()})
}

// The Repository has acknowledged retirement. From here the attempt owns
// its log deadline independently of source GC or a later owner change.
pub(super) fn schedule(ctx: &Transaction<'_>) -> Result<()> {
    let run = ctx
        .document::<Run>(actions::STATE)?
        .ok_or(Error::NotInitialized)?;
    if run.enrollment.is_none() {
        return ctx.set_alarm(None);
    }
    // Accelerate the branch log expiry fixtures only. PR investigations
    // exercise the production deadline across a complete AgentSession.
    let retention = if cfg!(test) && run.pull.is_none() {
        12_000
    } else {
        RETENTION_MS
    };
    let until = ctx
        .document::<i64>(EXPIRY)?
        .unwrap_or_else(|| ctx.now_ms().saturating_add(retention));
    ctx.put_document(EXPIRY, &until)?;
    // An unfinished upload can be collected now. Sealed artifacts can
    // expire before or after the log deadline on the same ActionRun alarm.
    if super::action_artifacts::schedule(ctx, Some(until))?.is_some() {
        ctx.set_alarm(Some(ctx.now_ms()))?;
    }
    Ok(())
}

pub(super) fn cleanup(ctx: &Transaction<'_>, run: &Run) -> Result<(Option<i64>, Option<Target>)> {
    let Some(until) = ctx.document::<i64>(EXPIRY)? else {
        return Ok((None, None));
    };
    if ctx.now_ms() < until {
        return Ok((Some(until), None));
    }
    // Both can hold lines that no stored page has.
    let mut more = false;
    for prefix in ["actions/v1/command/", OPEN] {
        more |= ctx.delete_first(prefix, 4)? == 4;
    }
    let Some((key, log)) = ctx
        .documents_after::<Log>("actions/v1/log/", None, 1)?
        .pop()
    else {
        return Ok((more.then_some(ctx.now_ms()), None));
    };
    let job = key
        .trim_start_matches("actions/v1/log/")
        .parse::<usize>()
        .map_err(Error::sdk)?;
    // A pending PUT may have succeeded before a crash. Its key stays charged
    // until an exact deletion and accounting release have both been confirmed.
    let total = log.pages.len() + usize::from(log.pending.is_some());
    if total > JOB_PAGES || log.deleted > total || log.digest != log.digest(run, job)? {
        return Err(Error::Invalid("Actions log cleanup integrity failure"));
    }
    if total == 0 {
        // The job ended before its first page was complete.
        collected(ctx, job, 0, 0)?;
        return Ok((Some(ctx.now_ms()), None));
    }
    let batch = Target::Logs {
        job,
        start: log.deleted,
        end: total.min(log.deleted + 8),
    };
    Ok((Some(ctx.now_ms().saturating_add(60_000)), Some(batch)))
}

pub(super) fn collected(ctx: &Transaction<'_>, job: usize, start: usize, end: usize) -> Result<()> {
    let mut log = ctx
        .document::<Log>(&key(job))?
        .ok_or(Error::RequestConflict)?;
    let total = log.pages.len() + usize::from(log.pending.is_some());
    if start != log.deleted || end != total.min(start + 8) {
        return Err(Error::RequestConflict);
    }
    if end == total {
        let mut receipt = expired(&log);
        receipt["purged"] = json!(true);
        ctx.put_document(&expired_key(job), &receipt)?;
        ctx.delete_document(&key(job))?;
    } else {
        log.deleted = end;
        ctx.put_document(&key(job), &log)?;
    }
    ctx.set_alarm(Some(ctx.now_ms()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_budget_counts_completed_steps_and_each_partial_byte_once() {
        let page = |index, part, partial| Chunk {
            label: None,
            message: None,
            failed_exit: None,
            annotations: Vec::new(),
            recorded_ms: None,
            bytes: 1,
            index,
            part,
            partial,
            digest: String::new(),
            stdout: STREAM_BYTES,
            stderr: if partial { 0 } else { STREAM_BYTES },
        };
        let mut log = Log {
            visible: Visible::Text,
            sealed: false,
            digest: String::new(),
            pending: None,
            deleted: 0,
            pages: vec![page(0, 0, true), page(0, 1, false), page(1, 0, true)],
        };
        log.check_bytes(STREAM_BYTES, STREAM_BYTES).unwrap();
        log.pages.push(page(1, 1, false));
        log.check_bytes(0, 0).unwrap();
        assert!(log.check_bytes(0, 1).is_err());
        assert!(log.check_bytes(1, 0).is_err());
    }

    fn stream(lines: Value, times_ms: &[u64]) -> Stream {
        serde_json::from_value(json!({"bytes":12,"lines":lines,"times_ms":times_ms})).unwrap()
    }

    #[test]
    fn a_page_shows_only_what_the_approval_allows() {
        let lines = Visible::Lines(vec!["ok".into()]);
        let show = |line: Value, visible| {
            let rendered = stream(json!([line]), &[1]).render(visible);
            rendered.ok().map(|r| r.lines.concat())
        };
        assert_eq!(show(json!(0), &lines).as_deref(), Some("ok"));
        assert_eq!(show(json!(null), &lines).as_deref(), Some("[redacted]"));
        // Neither a changed runner nor a workflow can add other text.
        assert_eq!(show(json!("raw"), &lines), None);
        assert_eq!(show(json!(1), &lines), None);
        assert_eq!(
            show(json!("raw\ttext"), &Visible::Text).as_deref(),
            Some("raw\ttext")
        );
        for line in [
            json!("a\u{1b}[1m"),
            json!("a\nb"),
            json!("\u{9b}"),
            json!(0),
            json!(null),
        ] {
            assert_eq!(show(line, &Visible::Text), None);
        }
    }

    #[test]
    fn a_page_counts_its_lines_and_keeps_their_order() {
        let text = |stream: Stream| stream.render(&Visible::Text);
        let output = text(Stream {
            omitted: Some(7),
            ..stream(json!(["a", "b"]), &[1001, 1256])
        })
        .unwrap();
        assert_eq!(output.times_ms, [1001, 1001, 1256]);
        assert_eq!(output.lines, ["[7 lines not recorded]", "a", "b"]);
        let many = |count| stream(json!(vec!["a"; count]), &vec![1; count]);
        assert!(text(many(256)).is_ok());
        for invalid in [
            many(257),
            many(0),
            stream(json!(["a"]), &[]),
            stream(json!(["a", "b"]), &[2, 1]),
            stream(json!(["a"]), &[u64::MAX]),
            Stream {
                bytes: 0,
                ..many(1)
            },
            Stream {
                bytes: STREAM_BYTES + 1,
                ..many(1)
            },
        ] {
            assert!(text(invalid).is_err());
        }
        // The lines of an open page cannot hide how much there is.
        let mut page = many(200);
        page.extend(Stream {
            bytes: u32::MAX,
            ..many(1)
        });
        assert_eq!((page.bytes, page.lines.len()), (u32::MAX, 201));
        assert!(text(page).is_err());
    }

    #[test]
    fn a_step_explains_itself_only_through_text_of_the_server() {
        let page = |exit, notice| {
            let stream = json!({"bytes":0,"lines":[],"times_ms":[]});
            json!({"part":0,"exit":exit,"notice":notice,"stdout":stream,"stderr":stream})
        };
        assert!(serde_json::from_value::<Step>(page(json!(1), json!("any text"))).is_err());
        for (exit, notice, error, expected) in [
            (json!(0), json!(null), None, None),
            (
                json!(1),
                json!("timeout"),
                None,
                Some("Error: The step reached its time limit."),
            ),
            (
                json!(0),
                json!("cache_miss"),
                None,
                Some("Warning: No cache entry matches the key."),
            ),
            (
                json!(null),
                json!("timeout"),
                Some("The runner stopped."),
                Some("Error: The runner stopped."),
            ),
        ] {
            let step: Step = serde_json::from_value(page(exit, notice)).unwrap();
            assert_eq!(step.message(error).as_deref(), expected);
        }
    }
}
