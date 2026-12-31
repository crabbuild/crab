//! The private journal is the replay authority. Transport receipts only contain a sequence.
use super::*;

pub(super) const LOG: &str = "agents/v1/journal";
const LEASE_MS: i64 = 60_000;
const MAX_TURNS: usize = 20;

// Cellar discovers cold alarms by minute. A scan just before the expiry
// minute can otherwise leave a handed-off turn asleep for another scan.
// Healthy renewals replace this check. Only the full lease permits takeover.
fn lease_alarm(now: i64, end: i64) -> i64 {
    let check = end.saturating_sub(LEASE_MS / 2);
    if check > now { check } else { end }
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(rename = "AgentUsage"))]
pub(crate) struct Usage {
    pub input: u32,
    pub output: u32,
    pub microusd: u64,
}

impl Usage {
    pub(super) fn add(&mut self, usage: Self) {
        self.input += usage.input;
        self.output += usage.output;
        self.microusd += usage.microusd;
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum Part {
    Text {
        text: String,
    },
    ToolCall {
        id: String,
        name: String,
        arguments: Value,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Question {
    pub question: String,
    pub choices: Vec<String>,
}

impl Question {
    pub fn valid(&self) -> bool {
        let clean = |s: &str| !s.is_empty() && s.trim() == s && !s.chars().any(char::is_control);
        self.question.len() <= 512
            && clean(&self.question)
            && (2..=5).contains(&self.choices.len())
            && self.choices.iter().enumerate().all(|(i, text)| {
                text.len() <= 160 && clean(text) && !self.choices[..i].contains(text)
            })
    }
}

// Private provider state accompanies the decision but never the tool
// arguments, Pi transcript, browser events or the copied Ask answer.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct CodexContinuation {
    pub item_id: String,
    pub reasoning: Option<(String, String)>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) enum Record {
    Prompt {
        request_id: Uuid,
        prompt: String,
    },
    Reserved {
        digest: String,
        maximum: Usage,
    },
    Decision {
        part: Part,
        usage: Usage,
        #[serde(skip_serializing_if = "Option::is_none")]
        continuation: Option<CodexContinuation>,
    },
    Attachment {
        result: String,
    },
    Observation {
        id: String,
        result: String,
        // Part of the immutable receipt, never part of the model transcript.
        #[serde(skip_serializing_if = "Option::is_none")]
        files: Option<Value>,
        // A seek boundary may be a filtered or non-UTF-8 Git path.
        #[serde(skip_serializing_if = "Option::is_none")]
        listing_after: Option<String>,
        // Retain the screened file for exact passage replay. Only the
        // selected window in result may cross the model boundary.
        #[serde(skip_serializing_if = "Option::is_none")]
        workspace_snapshot: Option<String>,
    },
    Done,
    Waiting(Question),
    Interrupted(Failure),
    Resumed {
        request_id: Uuid,
        answer: Option<(u8, String)>,
    },
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS), ts(rename = "AgentFailure"))]
pub(crate) enum Failure {
    Budget,
    ContextLimit,
    SourceUnavailable,
    PayloadUnavailable,
    ReservationUnconfirmed,
    UnconfirmedCharge,
    SettlementUnconfirmed,
    Worker,
    QueueTimeout,
    AccessChanged,
    CommandUnknown,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Approval {
    pub request_id: Uuid,
    pub digest: String,
    pub branch_id: Uuid,
    pub pull_id: Uuid,
    pub commit: Option<String>,
    pub pull: Option<u64>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Journal {
    #[serde(default)]
    pub archive: Archive,
    pub approval: Option<Approval>,
    pub records: Vec<Record>,
    pub deadline: i64,
    pub updated_ms: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) previews: Vec<Uuid>,
    #[serde(skip)]
    queue_elapsed: bool,
    attempts: u8,
    pub(super) lease: Option<(Uuid, i64)>,
}

// Retirement also reads sealed receipts. An interrupted turn can
// have a receipt with no answer field.
#[derive(Clone, Copy, Serialize, Deserialize)]
pub(super) struct ResumeReceipt(Uuid, usize, #[serde(default)] Option<u8>);

impl Record {
    pub(super) fn resume_receipt(&self, seq: usize) -> Option<ResumeReceipt> {
        let Self::Resumed { request_id, answer } = self else {
            return None;
        };
        Some(ResumeReceipt(
            *request_id,
            seq,
            answer.as_ref().map(|(i, _)| *i),
        ))
    }

    // Pause boundaries remain visible to event subscribers, but are not model
    // messages and never split a decision from its observation during replay.
    pub fn in_context(&self) -> bool {
        !matches!(
            self,
            Self::Interrupted(_) | Self::Waiting(_) | Self::Resumed { answer: None, .. }
        )
    }
}

impl Journal {
    pub fn retrying(&self) -> bool {
        self.attempts > 0
    }

    pub fn resumable(&self) -> bool {
        self.attempts < 3
            && matches!(
                self.records.last(),
                Some(Record::Interrupted(
                    Failure::Worker
                        | Failure::QueueTimeout
                        | Failure::SourceUnavailable
                        | Failure::SettlementUnconfirmed
                        | Failure::CommandUnknown
                        | Failure::PayloadUnavailable
                ))
            )
            && !matches!(
                self.records.iter().rfind(|r| r.in_context()),
                Some(Record::Reserved { .. })
            )
    }

    pub fn revision(&self) -> usize {
        self.archive.offset() + self.records.len()
    }

    pub fn remaining_turns(&self) -> usize {
        // A sealed prompt moves to the receipt index. Answering a question
        // or resuming a worker continues the current turn.
        let inline = self
            .records
            .iter()
            .filter(|record| matches!(record, Record::Prompt { .. }))
            .count();
        MAX_TURNS.saturating_sub(self.archive.prompts.len() + inline)
    }

    pub fn status(&self) -> &'static str {
        match self.records.last() {
            Some(Record::Done) => "completed",
            Some(Record::Waiting(_)) => "waiting",
            Some(Record::Interrupted(_)) => "interrupted",
            _ if self.lease.is_some() => "running",
            _ => "queued",
        }
    }

    pub fn usage(&self) -> Usage {
        let mut total = self.archive.usage;
        for r in &self.records {
            if let Record::Decision { usage, .. } = r {
                total.add(*usage);
            }
        }
        total
    }

    pub(super) fn schedule(&self, ctx: &Transaction<'_>) -> Result<()> {
        let next = match self.status() {
            "queued" => ctx.now_ms(),
            "running" => self
                .lease
                .map_or(self.deadline, |(_, end)| lease_alarm(ctx.now_ms(), end)),
            _ => self.deadline,
        };
        command::schedule(ctx, next.min(self.deadline))
    }

    pub(super) fn load(
        ctx: &Transaction<'_>,
        key: Key,
        actor: &IdentityKey,
        epoch: u32,
    ) -> Result<Self> {
        let saved = state(ctx)?.ok_or(Error::NotInitialized)?;
        if saved.scope != scope(key, actor, epoch)? {
            return Err(Error::AccessDenied);
        }
        let turn = saved
            .turn
            .filter(|t| t.deadline() > ctx.now_ms())
            .ok_or(Error::Expired)?;
        if !turn.ask.execute {
            return Err(Error::AccessDenied);
        }
        let mut log = ctx.document::<Self>(LOG)?.unwrap_or_else(|| Self {
            archive: Archive::default(),
            deadline: turn.deadline(),
            updated_ms: turn.created_ms,
            approval: None,
            previews: Vec::new(),
            queue_elapsed: false,
            attempts: 0,
            lease: None,
            records: vec![Record::Prompt {
                request_id: turn.ask.request_id,
                prompt: turn.ask.prompt,
            }],
        });
        // A replacement's queue wait starts at lease expiry, not at the
        // last message before a potentially long offline command.
        let since = log.lease.map_or(log.updated_ms, |(_, end)| end);
        log.queue_elapsed = since.saturating_add(QUEUE_MS) <= ctx.now_ms();
        log.lease = log.lease.filter(|(_, end)| *end > ctx.now_ms());
        Ok(log)
    }

    // Both a cold alarm and an already dispatched wake can arrive past the
    // queue deadline. Neither may grant a new attempt without explicit resume.
    pub(super) fn interrupt_overdue(&mut self, ctx: &Transaction<'_>) -> Result<bool> {
        if !self.queue_elapsed {
            return Ok(false);
        }
        let reason = if matches!(self.records.last(), Some(Record::Reserved { .. })) {
            Failure::UnconfirmedCharge
        } else {
            self.attempts = self.attempts.saturating_add(1);
            Failure::QueueTimeout
        };
        self.append(Record::Interrupted(reason))?;
        self.updated_ms = ctx.now_ms();
        self.save(ctx)?;
        Ok(true)
    }

    fn save(&self, ctx: &Transaction<'_>) -> Result<()> {
        self.schedule(ctx)?;
        ctx.put_document(LOG, self)?;
        ctx.query(
            "UPDATE agent_session_identity SET app_revision=app_revision+1 WHERE singleton=1",
            &[],
        )?;
        Ok(())
    }

    fn append(&mut self, record: Record) -> Result<()> {
        use Record::*;
        let valid = match (self.records.iter().rfind(|r| r.in_context()), &record) {
            (Some(Prompt { .. }), Attachment { .. }) => {
                self.archive.pages.is_empty()
                    && self.records.iter().filter(|r| r.in_context()).count() == 1
            }
            (
                Some(
                    Prompt { .. }
                    | Attachment { .. }
                    | Observation { .. }
                    | Resumed {
                        answer: Some(_), ..
                    },
                ),
                Reserved { .. },
            ) => true,
            (Some(Reserved { maximum, .. }), Decision { usage, .. }) => {
                usage.input > 0
                    && usage.output > 0
                    && usage.input <= maximum.input
                    && usage.output <= maximum.output
                    && usage.microusd <= maximum.microusd
            }
            (
                Some(Decision {
                    part: Part::ToolCall { id, name, .. },
                    ..
                }),
                Observation { id: call, .. },
            ) => name != "ask_user" && id == call,
            (
                Some(Decision {
                    part:
                        Part::ToolCall {
                            name, arguments, ..
                        },
                    ..
                }),
                Waiting(question),
            ) => {
                name == "ask_user"
                    && question.valid()
                    && serde_json::to_value(question)? == *arguments
            }
            (
                Some(Decision {
                    part: Part::Text { .. },
                    ..
                }),
                Done,
            ) => true,
            // Only a saved decision has the exact usage required to
            // retry settlement without repeating the provider request.
            (last, Interrupted(Failure::SettlementUnconfirmed)) => {
                matches!(last, Some(Decision { .. }))
            }
            (last, Interrupted(Failure::ReservationUnconfirmed)) => {
                matches!(last, Some(Reserved { .. }))
            }
            (_, Interrupted(_)) => true,
            _ => false,
        };
        if !valid {
            return Err(Error::RequestConflict);
        }
        if matches!(record, Waiting(_)) {
            // Returning the worker for a human decision is not a failed attempt.
            self.attempts = self.attempts.checked_sub(1).ok_or(Error::RequestConflict)?;
        }
        if matches!(record, Done | Interrupted(_) | Waiting(_)) {
            self.lease = None
        }
        self.records.push(record);
        Ok(())
    }
}

pub(crate) struct History;

impl Read for History {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 3;
    type Input = (Key, IdentityKey, u32);
    type Output = Journal;

    fn execute(ctx: &mut Transaction<'_>, (key, actor, epoch): Self::Input) -> Result<Journal> {
        Journal::load(ctx, key, &actor, epoch)
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Change {
    Continue {
        request_id: Uuid,
        prompt: String,
    },
    Approve {
        request_id: Uuid,
        digest: String,
    },
    Committed {
        request_id: Uuid,
        commit: String,
    },
    Opened {
        request_id: Uuid,
        pull: u64,
    },
    Resume {
        request_id: Uuid,
        choice: Option<u8>,
    },
    Claim,
    Renew,
    Dispatch {
        seconds: u16,
    },
    Preview(PreviewAction),
    ReservePage(Page),
    SealPage {
        page: Page,
        next: Record,
    },
    Append(Record),
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Update {
    pub key: Key,
    pub actor: IdentityKey,
    pub epoch: u32,
    pub revision: usize,
    pub attempt: Uuid,
    pub change: Change,
}

impl Mutation for Update {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 2;
    type Input = Self;
    type Output = Option<usize>;

    fn execute(ctx: &mut Transaction<'_>, input: Self) -> Result<MutationResult<Self::Output>> {
        let mut log = Journal::load(ctx, input.key, &input.actor, input.epoch)?;
        let reject = MutationResult::Rejected(None);
        let lease = (input.attempt, ctx.now_ms().saturating_add(LEASE_MS));
        let current = log.revision() == input.revision;
        let owner = log.lease.is_some_and(|(id, _)| id == input.attempt);
        match input.change {
            Change::Continue { request_id, prompt } => {
                for (id, i, digest) in &log.archive.prompts {
                    if *id == request_id {
                        return Ok(
                            if *i > 0
                                && *i == input.revision
                                && *digest == blake3::hash(prompt.as_bytes()).to_string()
                            {
                                MutationResult::Success(Some(i + 1))
                            } else {
                                reject
                            },
                        );
                    }
                }
                for (i, r) in log.records.iter().enumerate() {
                    let i = log.archive.offset() + i;
                    if let Record::Prompt {
                        request_id: id,
                        prompt: original,
                    } = r
                        && *id == request_id
                    {
                        return Ok(if i > 0 && i == input.revision && *original == prompt {
                            MutationResult::Success(Some(i + 1))
                        } else {
                            reject
                        });
                    }
                }
                if !current
                    || log.status() != "completed"
                    || log.approval.is_some()
                    || log.remaining_turns() == 0
                    || request_id.is_nil()
                    || prompt.trim().is_empty()
                    || !prompt_fits(&prompt)?
                {
                    return Ok(reject);
                }
                command::stop_preview(ctx)?;
                log.records.push(Record::Prompt { request_id, prompt });
                log.attempts = 0;
            }
            Change::Resume { request_id, choice } if !request_id.is_nil() => {
                let inline = log
                    .records
                    .iter()
                    .enumerate()
                    .filter_map(|(i, r)| r.resume_receipt(log.archive.offset() + i));
                if let Some(ResumeReceipt(_, i, original)) = log
                    .archive
                    .resumes
                    .iter()
                    .copied()
                    .chain(inline)
                    .find(|ResumeReceipt(id, _, _)| *id == request_id)
                {
                    return Ok(if i == input.revision && original == choice {
                        MutationResult::Success(Some(i + 1))
                    } else {
                        reject
                    });
                }
                if !current {
                    return Ok(reject);
                }
                // Only the Cell resolves an index into text. No browser can
                // supply a tool result or answer a superseded question.
                let answer = match (log.records.last(), choice) {
                    (Some(Record::Waiting(q)), Some(i)) => {
                        let Some(text) = q.choices.get(usize::from(i)) else {
                            return Ok(reject);
                        };
                        Some((i, text.clone()))
                    }
                    (_, None) if log.resumable() => None,
                    _ => return Ok(reject),
                };
                log.records.push(Record::Resumed { request_id, answer });
            }
            Change::Preview(action)
                if current && log.status() == "completed" && log.approval.is_none() =>
            {
                if !preview::control(ctx, &mut log, input.attempt, action)? {
                    return Ok(reject);
                }
            }
            Change::Approve { request_id, digest }
                if current && log.status() == "completed" && !request_id.is_nil() =>
            {
                if let Some(approval) = &log.approval {
                    if approval.request_id != request_id || approval.digest != digest {
                        return Ok(reject);
                    }
                } else {
                    command::stop_preview(ctx)?;
                    log.approval = Some(Approval {
                        request_id,
                        digest,
                        branch_id: Uuid::now_v7(),
                        pull_id: Uuid::now_v7(),
                        commit: None,
                        pull: None,
                    });
                }
            }
            Change::Committed { request_id, commit } if current => {
                let Some(approval) = log.approval.as_mut().filter(|a| a.request_id == request_id)
                else {
                    return Ok(reject);
                };
                if approval.commit.as_ref().is_some_and(|c| c != &commit) {
                    return Ok(reject);
                }
                approval.commit = Some(commit);
            }
            Change::Opened { request_id, pull } if current => {
                let Some(approval) = log
                    .approval
                    .as_mut()
                    .filter(|a| a.request_id == request_id && a.commit.is_some())
                else {
                    return Ok(reject);
                };
                if approval.pull.is_some_and(|p| p != pull) {
                    return Ok(reject);
                }
                approval.pull = Some(pull);
            }
            Change::Claim if current && log.status() == "queued" && !input.attempt.is_nil() => {
                // A lost reply has no safe retry on this provider. Keep the full debit.
                if log.interrupt_overdue(ctx)? {
                    return Ok(MutationResult::Success(Some(log.revision())));
                }
                if matches!(log.records.last(), Some(Record::Reserved { .. })) {
                    log.append(Record::Interrupted(Failure::UnconfirmedCharge))?;
                } else if log.attempts >= 3 {
                    log.append(Record::Interrupted(Failure::Worker))?;
                } else {
                    log.attempts += 1;
                    log.lease = Some(lease);
                }
            }
            Change::Renew if owner => log.lease = Some(lease),
            Change::Dispatch { seconds } if current && owner => {
                command::dispatch(ctx, &log, input.attempt, seconds)?
            }
            Change::ReservePage(page) if current && owner => {
                log.archive.reserve(page, &log.records, ctx.now_ms())?;
            }
            Change::SealPage { page, next }
                if current
                    && owner
                    && matches!(
                        &next,
                        Record::Reserved { .. } | Record::Done | Record::Attachment { .. }
                    ) =>
            {
                // Validate the transition while its predecessor is still inline.
                log.append(next)?;
                log.archive.seal(page, &mut log.records)?;
            }
            Change::Append(record) if current && owner => {
                let pause = match &record {
                    Record::Observation { result, files, .. } => {
                        command::consume(ctx, result, files.as_ref())?
                    }
                    _ => None,
                };
                log.append(record)?;
                // A lost append reply must never let a new worker issue another
                // command after an unconfirmed exit without explicit resume.
                if let Some(reason) = pause {
                    log.append(Record::Interrupted(reason))?;
                }
            }
            _ => return Ok(reject),
        }
        // Leave space for a terminal decision even at the inline payload ceiling.
        let limit = if log.approval.is_some() {
            64 * 1024 - 128
        } else {
            63 * 1024
        };
        if serde_json::to_vec(&log)?.len() > limit && log.status() != "interrupted" {
            return Ok(reject);
        }
        if log.revision() != input.revision && input.revision > 0 {
            log.updated_ms = ctx.now_ms();
        }
        log.save(ctx)?;
        Ok(MutationResult::Success(Some(log.revision())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cold_discovery_precedes_expiry_without_rescheduling_a_past_alarm() {
        // The replacement started at 59s. Its first scan at 119s misses
        // the minute containing this lease's 121s expiry.
        let claimed = 61_000;
        let end = claimed + LEASE_MS;
        let first = lease_alarm(claimed, end);
        assert!(first > claimed + 16_000 && first < 120_000);
        for now in [first, 119_000, end - 1] {
            assert_eq!(lease_alarm(now, end), end);
        }
        let renewed = claimed + 16_000;
        assert_eq!(lease_alarm(renewed, renewed + LEASE_MS), first + 16_000);
    }
}
