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
    lines: Lines,
}

// Retained pages without capture times must keep their exact serialized digest.
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(untagged, deny_unknown_fields)]
enum Lines {
    Plain(Vec<Option<u8>>),
    Timed { epoch: u64, data: String },
}

impl Stream {
    fn render(&self, approved: &[String]) -> Result<Value> {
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
                None => Ok("[redacted]"),
                Some(i) => approved
                    .get(*i as usize)
                    .map(String::as_str)
                    .ok_or(Error::Invalid("Unknown Actions log line")),
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(json!({"bytes":self.bytes,"lines":lines,"times_ms":times}))
    }
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Step {
    part: usize,
    exit: Option<u8>,
    stdout: Stream,
    stderr: Stream,
}

impl Step {
    fn render(&self, approved: &[String]) -> Result<Value> {
        let stdout = self.stdout.render(approved)?;
        let stderr = self.stderr.render(approved)?;
        Ok(json!({"part":self.part,"exit":self.exit,"stdout":stdout,"stderr":stderr}))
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

pub(super) struct Record<'a> {
    pub run: &'a Run,
    pub job: usize,
    pub index: usize,
    pub label: Option<&'a str>,
    pub approved: &'a [String],
    pub partial: bool,
    pub seal: bool,
}

impl Record<'_> {
    pub(super) fn reserve(&self, ctx: &Transaction<'_>, value: Value) -> Result<Publication> {
        let step: Step = serde_json::from_value(value)?;
        let rendered = step.render(self.approved)?;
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
        let count = |stream: &str| rendered[stream]["lines"].as_array().map_or(0, Vec::len);
        let sizes = (count("stdout"), count("stderr"));
        if self.partial
            && (step.exit.is_some()
                || self.seal
                || step.part == 7
                || !matches!(sizes, (256, 0) | (0, 256)))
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
        let expected = match last {
            None => (0, 0),
            Some(p) if p.partial => (p.index, p.part + 1),
            Some(p) => (p.index + 1, 0),
        };
        if log.sealed || expected != (self.index, step.part) {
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
                (line.starts_with("::error ")
                    && ["stdout", "stderr"].iter().any(|stream| {
                        rendered[*stream]["lines"].as_array().is_some_and(|lines| {
                            lines.iter().any(|v| v.as_str() == Some(line.as_str()))
                        })
                    }))
                .then_some(i as u8)
            })
            .collect();
        let mut chunk = Chunk {
            annotations,
            failed_exit: step.exit.filter(|code| *code != 0),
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
        let mut value = step.render(&approved)?;
        value["index"] = json!(chunk.index);
        value["partial"] = json!(chunk.partial);
        value["recorded_ms"] = json!(chunk.recorded_ms);
        self.value["step"] = value;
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
            lines: Lines::Timed {
                epoch: 1000,
                data: STANDARD.encode(data),
            },
        };
        let render = |data: &[u8]| stream(data).render(&["ok".into()]);
        let output = render(&[0, 1, 0, 0, 0, 255, 0, 1, 0, 0]).unwrap();
        assert_eq!(output["times_ms"], json!([1001, 1256]));
        assert_eq!(output["lines"], json!(["ok", "[redacted]"]));
        assert!(render(&[0; 4]).is_err());
        assert!(render(&[1, 0, 0, 0, 0]).is_err());
        assert!(render(&[0, 2, 0, 0, 0, 0, 1, 0, 0, 0]).is_err());
        let full = [0; 255 * 5];
        let page = Step {
            part: 7,
            exit: Some(255),
            stdout: stream(&full),
            stderr: stream(&full),
        };
        assert!(serde_json::to_vec(&page).unwrap().len() <= PAGE_BYTES as usize);
    }

    #[test]
    fn unapproved_text_cannot_enter_a_log_page() {
        let approved = vec!["build ready".to_owned()];
        assert!(serde_json::from_value::<Stream>(json!({"bytes":3,"lines":["raw"]})).is_err());
        for invalid in [
            Stream {
                bytes: 1,
                lines: Lines::Plain(vec![Some(1)]),
            },
            Stream {
                bytes: 1,
                lines: Lines::Plain(vec![]),
            },
            Stream {
                bytes: 0,
                lines: Lines::Plain(vec![None]),
            },
            Stream {
                bytes: STREAM_BYTES + 1,
                lines: Lines::Plain(vec![None]),
            },
            Stream {
                bytes: 257,
                lines: Lines::Plain(vec![None; 257]),
            },
        ] {
            assert!(invalid.render(&approved).is_err());
        }
    }
}
