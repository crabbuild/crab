//! ActionRun owns page admission and manifests. Only redacted bytes reach repository storage.
use super::{
    Error, Result,
    action_output::Target,
    actions::{self, Key, Run},
    application::{Read, Transaction},
};
use crate::{repository::Repository, server::Server};
use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const EXPIRY: &str = "actions/v1/log-expiry";
const PAGE_BYTES: u64 = 4096;
const JOB_BYTES: u64 = 16 * 1024 * 1024;
const STREAM_BYTES: u32 = 4 * 1024 * 1024;
#[cfg(not(test))]
const RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1000;
#[cfg(test)]
const RETENTION_MS: i64 = 12_000;

// The guest can report an index or a redaction, never text for display.
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Stream {
    bytes: u32,
    // Lines the last page of a step had no room for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    omitted: Option<u32>,
    lines: Lines,
}

// Retained pages without capture times must keep their exact serialized digest.
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(untagged, deny_unknown_fields)]
enum Lines {
    Plain(Vec<Option<u8>>),
    Timed { epoch: u64, data: String },
}

#[derive(Serialize)]
struct Rendered {
    bytes: u32,
    lines: Vec<String>,
    times_ms: Option<Vec<u64>>,
}

impl Rendered {
    // Place a line the server wrote itself among the captured ones.
    fn insert(&mut self, at: usize, text: String, time: u64) {
        if self.lines.is_empty() {
            self.times_ms = Some(Vec::new());
        }
        self.lines.insert(at, text);
        if let Some(times) = &mut self.times_ms {
            times.insert(at, time);
        }
    }
}

impl Stream {
    fn render(&self, approved: &[String]) -> Result<Rendered> {
        let invalid = Error::Invalid("Invalid Actions log timestamps");
        let (indices, times) = match &self.lines {
            Lines::Plain(lines) => (lines.clone(), None),
            Lines::Timed { epoch, data } => {
                if *epoch > 253_402_300_799_999 - u64::from(u32::MAX) || data.len() > 1708 {
                    return Err(invalid);
                }
                let bytes = STANDARD
                    .decode(data)
                    .map_err(|_| Error::Invalid("Invalid Actions log encoding"))?;
                if bytes.is_empty() || !bytes.len().is_multiple_of(5) {
                    return Err(invalid);
                }
                let mut indices = Vec::new();
                let mut times = Vec::new();
                for &[index, a, b, c, d] in bytes.as_chunks::<5>().0 {
                    indices.push((index != 255).then_some(index));
                    times.push(*epoch + u64::from(u32::from_le_bytes([a, b, c, d])));
                }
                if !times.is_sorted() {
                    return Err(invalid);
                }
                (indices, Some(times))
            }
        };
        if self.bytes > STREAM_BYTES
            || indices.len() > 256
            || (self.bytes == 0) != indices.is_empty()
        {
            return Err(Error::Invalid("Invalid Actions log size"));
        }
        let lines = indices
            .iter()
            .map(|line| match line {
                None => Ok("[redacted]".to_owned()),
                Some(i) => approved
                    .get(*i as usize)
                    .cloned()
                    .ok_or(Error::Invalid("Unknown Actions log line")),
            })
            .collect::<Result<Vec<_>>>()?;
        let first = times.as_ref().and_then(|times| times.first().copied());
        let mut rendered = Rendered {
            bytes: self.bytes,
            lines,
            times_ms: times,
        };
        if let (Some(count), Some(time)) = (self.omitted, first) {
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    annotations: Vec<u8>,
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

#[derive(Serialize, Deserialize)]
struct Log {
    approved: Vec<String>,
    pages: Vec<Chunk>,
    pending: Option<Chunk>,
    deleted: usize,
    sealed: bool,
    digest: String,
}

fn key(job: usize) -> String {
    format!("actions/v1/log/{job:02}")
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
            &self.approved,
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
    pub approved: &'a [String],
    pub partial: bool,
    pub seal: bool,
    // Why the server itself ended the step.
    pub error: Option<&'a str>,
}

impl Record<'_> {
    pub(super) fn reserve(&self, ctx: &Transaction<'_>, value: Value) -> Result<Publication> {
        let step: Step =
            serde_json::from_value(value).map_err(|_| Error::Invalid("Invalid Actions log"))?;
        let streams = [
            step.stdout.render(self.approved)?,
            step.stderr.render(self.approved)?,
        ];
        let mut log = Log::load(ctx, self.run, self.job)?.unwrap_or_else(|| Log {
            approved: self.approved.to_vec(),
            pages: vec![],
            pending: None,
            deleted: 0,
            sealed: false,
            digest: String::new(),
        });
        if !actions::permits(ctx)?.contains(&self.job)
            || log.approved != self.approved
            || self.index >= 8
            || step.part >= 8
            || ctx.document::<i64>(EXPIRY)?.is_some()
        {
            return Err(Error::RequestConflict);
        }
        if self.partial
            && (step.exit.is_some()
                || self.seal
                || step.part == 7
                || !matches!(
                    streams.each_ref().map(|s| s.lines.len()),
                    [256, 0] | [0, 256]
                ))
        {
            return Err(Error::Invalid("Invalid Actions log chunk"));
        }
        let body = Bytes::from(serde_json::to_vec(&step)?);
        let bytes = body.len() as u64;
        if bytes > PAGE_BYTES {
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
        let mut stdout = step.stdout.bytes;
        let mut stderr = step.stderr.bytes;
        if let Some(p) = last.filter(|p| p.partial) {
            stdout += p.stdout;
            stderr += p.stderr;
        }
        log.check_bytes(stdout, stderr)?;
        // Index only observed, approved commands. The checked job manifest
        // can then locate diagnostics without downloading every log page.
        let annotations = self
            .approved
            .iter()
            .enumerate()
            .filter_map(|(i, line)| {
                (line.starts_with("::error ") && streams.iter().any(|s| s.lines.contains(line)))
                    .then_some(i as u8)
            })
            .collect();
        let mut chunk = Chunk {
            annotations,
            failed_exit: step.exit.filter(|code| *code != 0),
            message: step.message(self.error),
            recorded_ms: Some(ctx.now_ms()),
            label: self.label.filter(|_| step.part == 0).map(str::to_owned),
            bytes,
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
    approved: Vec<String>,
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
            approved,
        }) = self.object
        else {
            return Ok(self.value);
        };
        if repo.id != key.repository || !(1..=PAGE_BYTES).contains(&chunk.bytes) {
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
        let stdout = step.stdout.render(&approved)?;
        let mut stderr = step.stderr.render(&approved)?;
        if let Some(message) = chunk.message {
            // This line explains the output before it. The sandbox clock may
            // run ahead, so never let a reader sort it any earlier.
            let time = [&stdout, &stderr]
                .into_iter()
                .filter_map(|stream| stream.times_ms.as_ref()?.last().copied())
                .chain(chunk.recorded_ms.and_then(|at| at.try_into().ok()))
                .max()
                .unwrap_or_default();
            stderr.insert(stderr.lines.len(), message, time);
        }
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
        let Some(log) = Log::load(ctx, &page.run, index)? else {
            return Ok(ctx.document(&expired_key(index))?.map(metadata));
        };
        if expires.is_some_and(|at| ctx.now_ms() >= at) {
            return Ok(Some(metadata(expired(&log))));
        }
        if log.pages.is_empty() || page.cursor > log.pages.len() {
            return Ok(None);
        }
        let mut annotations = std::collections::BTreeMap::new();
        for (cursor, chunk) in log.pages.iter().enumerate() {
            for index in &chunk.annotations {
                if let Some(command) = log.approved.get(*index as usize) {
                    annotations.entry(command.clone()).or_insert(cursor);
                }
            }
        }
        let object = log.pages.get(page.cursor).cloned().map(|chunk| StoredPage {
            job: index,
            cursor: page.cursor,
            chunk,
            approved: log.approved,
        });
        let next = page.cursor + usize::from(object.is_some());
        // Step navigation comes from the checked manifest. Do not read log
        // objects until the caller selects a page.
        let mut steps = Vec::new();
        let mut labels = Vec::new();
        let mut failures = std::collections::BTreeMap::new();
        for (cursor, chunk) in log.pages.iter().enumerate() {
            if let Some(exit) = chunk.failed_exit {
                failures.insert(chunk.index, (cursor, exit));
            }
            if steps.last().map(|&(index, _)| index) != Some(chunk.index) {
                steps.push((chunk.index, cursor));
                labels.push(chunk.label.as_deref());
            }
        }
        let value = json!({"job":page.job,"annotations":annotations,"steps":steps,"labels":labels,"failures":failures,"cursor":page.cursor,"step":null,"next":next,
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
    let until = ctx
        .document::<i64>(EXPIRY)?
        .unwrap_or_else(|| ctx.now_ms().saturating_add(RETENTION_MS));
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
    // A command checkpoint can contain a partially consumed log frame.
    let commands = ctx.documents_after::<Value>("actions/v1/command/", None, 4)?;
    for (key, _) in &commands {
        ctx.delete_document(key)?;
    }
    let Some((key, log)) = ctx
        .documents_after::<Log>("actions/v1/log/", None, 1)?
        .pop()
    else {
        return Ok(((commands.len() == 4).then_some(ctx.now_ms()), None));
    };
    let job = key
        .trim_start_matches("actions/v1/log/")
        .parse::<usize>()
        .map_err(Error::sdk)?;
    // A pending PUT may have succeeded before a crash. Its key stays charged
    // until an exact deletion and accounting release have both been confirmed.
    let total = log.pages.len() + usize::from(log.pending.is_some());
    if total > 64 || log.deleted >= total || log.digest != log.digest(run, job)? {
        return Err(Error::Invalid("Actions log cleanup integrity failure"));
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
            approved: vec![],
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

    #[test]
    fn capture_times_preserve_redaction_and_reject_malformed_records() {
        let stream = |data: &[u8]| Stream {
            bytes: 12,
            omitted: None,
            lines: Lines::Timed {
                epoch: 1000,
                data: STANDARD.encode(data),
            },
        };
        let render = |data: &[u8]| stream(data).render(&["ok".into()]);
        let output = render(&[0, 1, 0, 0, 0, 255, 0, 1, 0, 0]).unwrap();
        assert_eq!(output.times_ms, Some(vec![1001, 1256]));
        assert_eq!(output.lines, ["ok", "[redacted]"]);
        let long = Stream {
            omitted: Some(7),
            ..stream(&[0, 1, 0, 0, 0])
        };
        let output = long.render(&["ok".into()]).unwrap();
        assert_eq!(output.times_ms, Some(vec![1001, 1001]));
        assert_eq!(output.lines, ["[7 lines not recorded]", "ok"]);
        assert!(render(&[0; 4]).is_err());
        assert!(render(&[1, 0, 0, 0, 0]).is_err());
        assert!(render(&[0, 2, 0, 0, 0, 0, 1, 0, 0, 0]).is_err());
        let full = || Stream {
            bytes: STREAM_BYTES,
            omitted: Some(STREAM_BYTES),
            ..stream(&[0; 255 * 5])
        };
        let page = Step {
            part: 7,
            exit: Some(255),
            notice: Some(Notice::CacheMiss),
            stdout: full(),
            stderr: full(),
        };
        assert!(serde_json::to_vec(&page).unwrap().len() <= PAGE_BYTES as usize);
    }

    #[test]
    fn a_step_explains_itself_only_through_text_of_the_server() {
        let page = |exit, notice| {
            let stream = json!({"bytes":0,"lines":[]});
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

    #[test]
    fn unapproved_text_cannot_enter_a_log_page() {
        let approved = vec!["build ready".to_owned()];
        assert!(serde_json::from_value::<Stream>(json!({"bytes":3,"lines":["raw"]})).is_err());
        for invalid in [
            (1, vec![Some(1)]),
            (1, vec![]),
            (0, vec![None]),
            (STREAM_BYTES + 1, vec![None]),
            (257, vec![None; 257]),
        ] {
            let stream = Stream {
                bytes: invalid.0,
                omitted: None,
                lines: Lines::Plain(invalid.1),
            };
            assert!(stream.render(&approved).is_err());
        }
    }
}
