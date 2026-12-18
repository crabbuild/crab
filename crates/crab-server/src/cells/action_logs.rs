//! Bounded step receipts live in the attempt's private ActionRun Cell.
use super::{
    Error, Result,
    actions::{self, Run},
    application::{Read, Transaction},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

// The guest can report an index or a redaction, never text for display.
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Stream {
    bytes: u32,
    lines: Vec<Option<u8>>,
}

impl Stream {
    fn render(&self, approved: &[String]) -> Result<Value> {
        if self.bytes > 1024 * 1024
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
    exit: Option<u8>,
    stdout: Stream,
    stderr: Stream,
}

impl Step {
    fn render(&self, approved: &[String]) -> Result<Value> {
        let stdout = self.stdout.render(approved)?;
        let stderr = self.stderr.render(approved)?;
        Ok(json!({"exit":self.exit,"stdout":stdout,"stderr":stderr}))
    }
}

#[derive(Serialize, Deserialize)]
struct Log {
    approved: Vec<String>,
    steps: Vec<Step>,
    sealed: bool,
    digest: String,
}

fn key(job: usize) -> String {
    format!("actions/v1/log/{job:02}")
}

impl Log {
    fn digest(&self, run: &Run, job: usize) -> Result<String> {
        let data = serde_json::to_vec(&(
            run.key,
            job,
            &run.enrollment,
            &self.approved,
            &self.steps,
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
    pub seal: bool,
}

impl Record<'_> {
    pub(super) fn append(&self, ctx: &Transaction<'_>, value: Value) -> Result<()> {
        let step: Step = serde_json::from_value(value)?;
        step.render(self.approved)?;
        let mut log = Log::load(ctx, self.run, self.job)?.unwrap_or_else(|| Log {
            approved: self.approved.to_vec(),
            steps: vec![],
            sealed: false,
            digest: String::new(),
        });
        // A lost delivery replays the same step. Neither a replacement nor
        // a gap may be acknowledged as a complete log.
        if log.approved != self.approved || self.index >= 8 || self.index > log.steps.len() {
            return Err(Error::RequestConflict);
        }
        if let Some(prior) = log.steps.get(self.index) {
            if *prior != step || self.index + 1 != log.steps.len() {
                return Err(Error::RequestConflict);
            }
            if log.sealed || !self.seal {
                return Ok(());
            }
        } else if log.sealed {
            return Err(Error::RequestConflict);
        } else {
            log.steps.push(step);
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
        let Some(log) = Log::load(ctx, &page.run, index)? else {
            return Ok(None);
        };
        if page.cursor > log.steps.len() {
            return Ok(None);
        }
        let step = log
            .steps
            .get(page.cursor)
            .map(|s| s.render(&log.approved))
            .transpose()?;
        let next = page.cursor + usize::from(step.is_some());
        Ok(Some(
            json!({"job":page.job,"cursor":page.cursor,"step":step,"next":next,
          "complete":log.sealed,"eof":log.sealed && next==log.steps.len(),"sha256":log.digest}),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
                bytes: 1_048_577,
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
