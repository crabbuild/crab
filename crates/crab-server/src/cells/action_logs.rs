//! Bounded step receipts live in the attempt's private ActionRun Cell.
use super::{
    Error, Result,
    actions::{self, Run},
    application::{Read, Transaction},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const EXPIRY: &str = "actions/v1/log-expiry";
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
    lines: Vec<Option<u8>>,
}

impl Stream {
    fn render(&self, approved: &[String]) -> Result<Value> {
        if self.bytes > STREAM_BYTES
            || self.lines.len() > 256
            || (self.bytes == 0) != self.lines.is_empty()
        {
            return Err(Error::Invalid("Invalid Actions log size"));
        }
        let lines = self
            .lines
            .iter()
            .map(|line| match line {
                None => Ok("[redacted]"),
                Some(i) => approved
                    .get(*i as usize)
                    .map(String::as_str)
                    .ok_or(Error::Invalid("Unknown Actions log line")),
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(json!({"bytes":self.bytes,"lines":lines}))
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

#[derive(Serialize, Deserialize)]
struct Chunk {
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
    sealed: bool,
    digest: String,
}

fn key(job: usize) -> String {
    format!("actions/v1/log/{job:02}")
}

fn chunk_key(job: usize, cursor: usize) -> String {
    format!("actions/v1/chunk/{job:02}/{cursor:02}")
}

fn expired_key(job: usize) -> String {
    format!("actions/v1/log-expired/{job:02}")
}

fn checksum(step: &Step) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(step)?)))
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
    pub approved: &'a [String],
    pub partial: bool,
    pub seal: bool,
}

impl Record<'_> {
    pub(super) fn append(&self, ctx: &Transaction<'_>, value: Value) -> Result<()> {
        let step: Step = serde_json::from_value(value)?;
        step.render(self.approved)?;
        let mut log = Log::load(ctx, self.run, self.job)?.unwrap_or_else(|| Log {
            approved: self.approved.to_vec(),
            pages: vec![],
            sealed: false,
            digest: String::new(),
        });
        if log.approved != self.approved
            || self.index >= 8
            || step.part >= 8
            || ctx.document::<i64>(EXPIRY)?.is_some()
        {
            return Err(Error::RequestConflict);
        }
        let sizes = (step.stdout.lines.len(), step.stderr.lines.len());
        if self.partial
            && (step.exit.is_some()
                || self.seal
                || step.part == 7
                || !matches!(sizes, (256, 0) | (0, 256)))
        {
            return Err(Error::Invalid("Invalid Actions log chunk"));
        }
        let digest = checksum(&step)?;
        // A lost delivery may replay only the last immutable page. Sealing
        // is separate because termination can arrive after the final line.
        let last = log.pages.last();
        if let Some(prior) = last.filter(|p| (p.index, p.part) == (self.index, step.part)) {
            if prior.digest != digest || prior.partial != self.partial {
                return Err(Error::RequestConflict);
            }
            if log.sealed || !self.seal {
                return Ok(());
            }
        } else {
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
            ctx.put_document(&chunk_key(self.job, log.pages.len()), &step)?;
            log.pages.push(Chunk {
                index: self.index,
                part: step.part,
                partial: self.partial,
                digest,
                stdout,
                stderr,
            });
        }
        log.sealed = self.seal;
        log.digest = log.digest(self.run, self.job)?;
        ctx.put_document(&key(self.job), &log)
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
    type Output = Option<Value>;

    fn execute(ctx: &mut Transaction<'_>, page: Self) -> Result<Option<Value>> {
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
            return ctx.document(&expired_key(index));
        };
        if expires.is_some_and(|at| ctx.now_ms() >= at) {
            return Ok(Some(expired(&log)));
        }
        if page.cursor > log.pages.len() {
            return Ok(None);
        }
        let step = if let Some(chunk) = log.pages.get(page.cursor) {
            let step = ctx
                .document::<Step>(&chunk_key(index, page.cursor))?
                .ok_or(Error::Invalid("Missing Actions log chunk"))?;
            if checksum(&step)? != chunk.digest {
                return Err(Error::Invalid("Actions log chunk integrity failure"));
            }
            let mut value = step.render(&log.approved)?;
            value["index"] = json!(chunk.index);
            value["partial"] = json!(chunk.partial);
            Some(value)
        } else {
            None
        };
        let next = page.cursor + usize::from(step.is_some());
        Ok(Some(
            json!({"job":page.job,"cursor":page.cursor,"step":step,"next":next,
            "complete":log.sealed,"eof":log.sealed && next==log.pages.len(),"sha256":log.digest,
            "expires_ms":expires}),
        ))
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

pub(super) fn cleanup(ctx: &Transaction<'_>, run: &Run) -> Result<Option<i64>> {
    let Some(until) = ctx.document::<i64>(EXPIRY)? else {
        return Ok(None);
    };
    if ctx.now_ms() < until {
        return Ok(Some(until));
    }
    // A command checkpoint can contain a partially consumed log frame.
    // Delete it too. Bound each transaction to one job and four checkpoints.
    let commands = ctx.documents_after::<Value>("actions/v1/command/", None, 4)?;
    for (key, _) in &commands {
        ctx.delete_document(key)?;
    }
    let logs = ctx.documents_after::<Log>("actions/v1/log/", None, 2)?;
    if let Some((key, log)) = logs.first() {
        let job = key
            .trim_start_matches("actions/v1/log/")
            .parse::<usize>()
            .map_err(Error::sdk)?;
        if log.pages.len() > 64 || log.digest != log.digest(run, job)? {
            return Err(Error::Invalid("Actions log cleanup integrity failure"));
        }
        for cursor in 0..log.pages.len() {
            ctx.delete_document(&chunk_key(job, cursor))?;
        }
        let mut receipt = expired(log);
        receipt["purged"] = json!(true);
        ctx.put_document(&expired_key(job), &receipt)?;
        ctx.delete_document(key)?;
    }
    let pending = logs.len() > 1 || commands.len() == 4;
    Ok(pending.then_some(ctx.now_ms()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_budget_counts_completed_steps_and_each_partial_byte_once() {
        let page = |index, part, partial| Chunk {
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
            pages: vec![page(0, 0, true), page(0, 1, false), page(1, 0, true)],
        };
        log.check_bytes(STREAM_BYTES, STREAM_BYTES).unwrap();
        log.pages.push(page(1, 1, false));
        log.check_bytes(0, 0).unwrap();
        assert!(log.check_bytes(0, 1).is_err());
        assert!(log.check_bytes(1, 0).is_err());
    }

    #[test]
    fn unapproved_text_cannot_enter_a_log_page() {
        let approved = vec!["build ready".to_owned()];
        assert!(serde_json::from_value::<Stream>(json!({"bytes":3,"lines":["raw"]})).is_err());
        for invalid in [
            Stream {
                bytes: 1,
                lines: vec![Some(1)],
            },
            Stream {
                bytes: 1,
                lines: vec![],
            },
            Stream {
                bytes: 0,
                lines: vec![None],
            },
            Stream {
                bytes: STREAM_BYTES + 1,
                lines: vec![None],
            },
            Stream {
                bytes: 257,
                lines: vec![None; 257],
            },
        ] {
            assert!(invalid.render(&approved).is_err());
        }
    }
}
