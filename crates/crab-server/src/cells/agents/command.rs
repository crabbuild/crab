//! The AgentSession alarm owns one disposable allocation per command.
//! Completion is visible to Pi only after exact-generation retirement.
use super::*;
use crate::cells::{
    checkout::{AgentGrant, Delivery},
    enrollment::AgentHost,
    executor::{self, Turn},
    unix_now_ms,
};
use cellule::sdk::{
    Context,
    containers::{SandboxAllocationState, SandboxCatalog, SandboxFailure, SandboxFailureKind},
};
use serde_json::json;
use sha2::{Digest, Sha256};

pub(super) const COMMAND: &str = "agents/v1/command";
const GUEST: &str = include_str!("guest.py");

#[derive(Serialize, Deserialize)]
pub(super) struct Intent {
    name: String,
    pub(super) attempt: Uuid,
    pub(super) decision: usize,
    pub(super) revision: u32,
    pub(super) deadline: i64,
    manifest: Option<String>,
    files: Option<Value>,
    pub(super) result: Option<Value>,
    retired: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) preview: Option<preview::Browser>,
    #[serde(skip)]
    remainder: Option<(String, Value)>,
}

fn manifest(cmd: &Value) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(cmd)?)))
}

pub(super) fn schedule(ctx: &Transaction<'_>, next: i64) -> Result<()> {
    if ctx
        .document::<Intent>(COMMAND)?
        .is_some_and(|intent| !intent.retired)
    {
        return ctx.set_alarm(Some(ctx.now_ms().min(next)));
    }
    ctx.set_alarm(Some(next))
}

pub(super) fn erase(ctx: &Transaction<'_>) -> Result<()> {
    if let Some(mut intent) = ctx.document::<Intent>(COMMAND)?
        && !intent.retired
    {
        // Forget content immediately but retain the identity that owns cleanup.
        intent.files = None;
        intent.preview = None;
        intent.result = Some(json!({"omitted":"cancelled"}));
        ctx.put_document(COMMAND, &intent)?;
        return ctx.set_alarm(Some(ctx.now_ms()));
    }
    ctx.delete_document(COMMAND)?;
    archive::after_command(ctx)
}

pub(super) fn stop_preview(ctx: &Transaction<'_>) -> Result<()> {
    if let Some(mut intent) = ctx
        .document::<Intent>(COMMAND)?
        .filter(|i| i.preview.is_some())
    {
        intent.result = Some(json!({"omitted":"closed"}));
        intent.files = None;
        intent.preview = Some(Default::default());
        ctx.put_document(COMMAND, &intent)?;
    }
    Ok(())
}

// Keep room in the ten-minute turn for checkout, observation and retirement.
pub(crate) const COMMAND_SECONDS: std::ops::RangeInclusive<u16> = 1..=480;

pub(crate) fn command_window(seconds: u16) -> std::time::Duration {
    std::time::Duration::from_secs(u64::from(seconds) + 60)
}

pub(super) fn dispatch(
    ctx: &Transaction<'_>,
    log: &Journal,
    attempt: Uuid,
    seconds: u16,
) -> Result<()> {
    let decision = log
        .records
        .iter()
        .rposition(Record::in_context)
        .ok_or(Error::RequestConflict)?;
    let Record::Decision {
        part: Part::ToolCall {
            name, arguments, ..
        },
        ..
    } = &log.records[decision]
    else {
        return Err(Error::RequestConflict);
    };
    let revision = serde_json::from_value(arguments["revision"].clone())?;
    if !COMMAND_SECONDS.contains(&seconds)
        || name != "run_command"
        || !state(ctx)?
            .and_then(|s| s.turn)
            .is_some_and(|t| t.ask.develop)
    {
        return Err(Error::AccessDenied);
    }
    let decision = log.archive.offset() + decision;
    if let Some(existing) = ctx.document::<Intent>(COMMAND)? {
        // A later worker can consume the prior receipt, never launch this decision again.
        return (existing.decision == decision)
            .then_some(())
            .ok_or(Error::RequestConflict);
    }
    ctx.put_document(
        COMMAND,
        &Intent {
            name: format!("agent-{}", Uuid::now_v7()),
            attempt,
            decision,
            revision,
            deadline: log.deadline.min(
                ctx.now_ms()
                    .saturating_add(command_window(seconds).as_millis() as i64),
            ),
            manifest: None,
            files: None,
            result: None,
            retired: false,
            preview: None,
            remainder: None,
        },
    )
}

pub(super) fn consume(
    ctx: &Transaction<'_>,
    result: &str,
    files: Option<&Value>,
) -> Result<Option<Failure>> {
    let Some(intent) = ctx.document::<Intent>(COMMAND)? else {
        if files.is_some() {
            return Err(Error::RequestConflict);
        }
        return Ok(None);
    };
    let mut page = intent
        .result
        .filter(|_| intent.retired)
        .ok_or(Error::RequestConflict)?;
    let captured = page
        .as_object_mut()
        .and_then(|p| p.remove("captured_files"));
    if captured.as_ref() != files || serde_json::to_string(&page)? != result {
        return Err(Error::RequestConflict);
    }
    ctx.delete_document(COMMAND)?;
    Ok((page["omitted"] == "command_unknown").then_some(Failure::CommandUnknown))
}

pub(crate) struct PollCommand;

impl Read for PollCommand {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 4;
    type Input = (Key, IdentityKey, u32, Uuid);
    type Output = Option<Value>;

    fn execute(
        ctx: &mut Transaction<'_>,
        (key, actor, epoch, attempt): Self::Input,
    ) -> Result<Self::Output> {
        let log = Journal::load(ctx, key, &actor, epoch)?;
        if log.lease.is_none_or(|(id, _)| id != attempt) {
            return Err(Error::AccessDenied);
        }
        let intent = ctx
            .document::<Intent>(COMMAND)?
            .ok_or(Error::RequestConflict)?;
        Ok(if intent.retired { intent.result } else { None })
    }
}

fn result(observation: &Value, exit: i64) -> Value {
    if exit == 125
        && let Some(reason @ ("checkout_refused" | "checkout_space")) =
            observation["omitted"].as_str()
    {
        return json!({"omitted":reason});
    }
    // The managed execution is the only source of exit status. Never merge
    // other fields from a guest into a tool receipt or a browser citation.
    let output = observation["log"]
        .as_str()
        .and_then(crate::api::agents::command_output);
    json!({"exit":exit,"output":output,"timeout":observation["timeout"]==true,
        "truncated":observation["truncated"]==true,"omitted":output.is_none().then_some("output_withheld")})
}

impl Intent {
    pub(super) fn browser(id: Uuid, log: &Journal, revision: u32, path: String, now: i64) -> Self {
        Self {
            name: format!("agent-{}", Uuid::now_v7()),
            attempt: id,
            decision: log.revision() - 1,
            revision,
            deadline: log.deadline.min(now.saturating_add(60_000)),
            manifest: None,
            files: None,
            result: None,
            retired: false,
            remainder: None,
            preview: Some(preview::Browser {
                path,
                ..Default::default()
            }),
        }
    }

    async fn advance(
        &mut self,
        context: &Context,
        host: &AgentHost,
        turn: &FirstTurn,
        log: &mut Journal,
    ) -> Result<Option<Value>> {
        let now = unix_now_ms()?;
        let end = if self.preview.is_some() {
            if log.status() != "completed" || log.approval.is_some() {
                return Err(Error::Expired);
            }
            self.deadline
        } else {
            log.lease
                .filter(|(id, _)| *id == self.attempt)
                .ok_or(Error::Expired)?
                .1
        };
        let until = end
            .min(self.deadline)
            .min(host.expires_ms)
            .min(now.saturating_add(15_000));
        if until <= now || host.closing.is_cancelled() || self.decision + 1 != log.revision() {
            return Err(Error::Expired);
        }
        let server = host
            .server
            .get()
            .and_then(std::sync::Weak::upgrade)
            .ok_or(Error::Unavailable)?;
        let archived = !log.archive.pages.is_empty();
        let spec = crate::api::agents::command_input(
            &server,
            turn.key,
            &turn.ask,
            log,
            self.files.as_ref(),
            &host.digest,
            self.preview
                .as_ref()
                .map(|b| (self.revision, b.path.as_str(), self.attempt)),
        )
        .await
        .map_err(|_| Error::AccessDenied)?;
        let cmd = executor::job_command(&[
            "/usr/bin/python3",
            "-I",
            "-S",
            "-c",
            GUEST,
            &spec.to_string(),
        ]);
        let digest = manifest(&cmd)?;
        if let Some(saved) = &self.manifest {
            if *saved != digest {
                return Err(Error::RequestConflict);
            }
        } else {
            // Persist the execution identity before any provider request.
            self.manifest = Some(digest);
            if archived {
                self.files = Some(spec["files"].clone());
            }
            return Ok(None);
        }
        context.invocation_authority().map_err(Error::sdk)?;
        let child =
            match executor::open(context, &self.name, &host.digest, POOL.binding, None).await {
                Ok(child) => child,
                Err(error)
                    if error
                        .downcast_ref::<SandboxFailure>()
                        .is_some_and(|f| f.kind == SandboxFailureKind::Capacity) =>
                {
                    return Ok(Some(json!({"omitted":"sandbox_capacity"})));
                }
                Err(error) => return Err(Error::sdk(error)),
            };
        if child.binding != POOL.binding || child.generation != 1 {
            return Err(Error::RequestConflict);
        }
        let child = match child.state {
            SandboxAllocationState::Ready => child,
            SandboxAllocationState::Reserved => {
                executor::reconcile_open(context, child, POOL.binding)
                    .await
                    .map_err(Error::sdk)?
                    .ok_or(Error::Unavailable)?
            }
            _ => return Err(Error::Unavailable),
        };
        let grant = AgentGrant {
            key: turn.key,
            epoch: turn.ask.owner_epoch,
            attempt: self.attempt,
            commit: turn.ask.expected_head.clone(),
            manifest: digest.clone(),
            click: self.preview.as_ref().and_then(preview::Browser::click),
            until,
        };
        let ticket = grant.sign(&child.execution_scope, &host.key)?;
        let mut reply = executor::publish(context, &child, "agent", &ticket)
            .await
            .map_err(Error::sdk)?;
        match serde_json::from_value(reply["source"].take())? {
            Delivery::Pending => return Ok(None),
            Delivery::Refused(_) => return Ok(Some(json!({"omitted":"checkout_refused"}))),
            Delivery::Ready => {}
        }
        if let Some(browser) = &mut self.preview {
            browser.delivered = true;
        }
        if unix_now_ms()? >= until {
            return Err(Error::Expired);
        }
        // Cellar submits managed commands directly to the provider. Use the
        // exact argv authorized by the grant and never send it on observation.
        let launch = executor::launch(context, &child).map_err(Error::sdk)?;
        let cmd = if launch == executor::Launch::Prepare {
            cmd
        } else {
            Value::Null
        };
        let progress = executor::advance(context, child, &digest, launch, cmd, Value::Null)
            .await
            .map_err(Error::sdk)?;
        match progress {
            Turn::Page(page) if self.preview.is_some() => {
                let browser = self.preview.as_mut().ok_or(Error::RequestConflict)?;
                if !page.running
                    || page.remainder.is_none()
                    || browser.observe(&page.observation, unix_now_ms()?).is_err()
                {
                    return Err(Error::Expired);
                }
                self.remainder = page.remainder;
                Ok(None)
            }
            Turn::Page(page) => {
                let Some(exit) = page.exit else {
                    return Ok(None);
                };
                let mut receipt = result(&page.observation, exit);
                if exit == 0 && receipt["timeout"] == false {
                    crate::api::agents::workspace::capture(
                        &mut receipt,
                        &spec["outputs"],
                        &page.observation["files"],
                        log,
                    )?;
                }
                Ok(Some(receipt))
            }
            Turn::Stopped(_) | Turn::Lost => Ok(Some(json!({"omitted":"command_unknown"}))),
            Turn::Wait | Turn::Moved => Ok(None),
        }
    }

    async fn retire(&self, context: &Context) -> Result<()> {
        // No open can occur until the digest has been checkpointed.
        let Some(digest) = self.manifest.as_deref() else {
            return Ok(());
        };
        let catalog = SandboxCatalog::open(context).map_err(Error::sdk)?;
        let Some(child) = catalog.get(context, &self.name).map_err(Error::sdk)? else {
            return Ok(());
        };
        if child.binding != POOL.binding || child.generation != 1 {
            return Err(Error::RequestConflict);
        }

        let deleted = executor::retire(context, child, digest)
            .await
            .map_err(Error::sdk)?
            .ok_or(Error::Unavailable)?;
        let storage = context.storage().map_err(Error::sdk)?;
        storage
            .delete(&format!("actions/v1/command/{}", deleted.execution_scope))
            .map_err(Error::sdk)?;
        executor::take_capacity_retry(&storage, &self.name).map_err(Error::sdk)?;
        Ok(())
    }
}

pub(in crate::cells) async fn drive(context: &Context, host: Option<&AgentHost>) -> Result<bool> {
    let storage = context.storage().map_err(Error::sdk)?;
    let now = unix_now_ms()?;
    let tx = Transaction::alarm(&storage, now);
    let Some(mut intent) = tx.document::<Intent>(COMMAND)?.filter(|i| !i.retired) else {
        return Ok(false);
    };
    // Cleanup must keep waking even after logout, revocation or session erasure.
    tx.set_alarm(Some(now.saturating_add(3000)))?;
    storage.sync().await.map_err(Error::sdk)?;
    if intent.result.is_some() {
        intent.retire(context).await?;
        if let Some(page) = intent.result.as_mut() {
            page["command_revision"] = json!(intent.revision);
        }
        intent.files = None;
        intent.retired = true;
    } else {
        let turn = state(&tx)?.and_then(|s| s.turn);
        let log = tx.document::<Journal>(journal::LOG)?;
        let outcome = match (host, turn, log) {
            (Some(host), Some(turn), Some(mut log)) if now < intent.deadline => {
                Box::pin(intent.advance(context, host, &turn, &mut log)).await
            }
            _ => Err(Error::Expired),
        };
        intent.result = match outcome {
            Ok(receipt) => receipt,
            Err(Error::AccessDenied | Error::Expired) if intent.manifest.is_some() => {
                Some(json!({"omitted":"command_unknown"}))
            }
            Err(Error::AccessDenied | Error::Expired) => {
                Some(json!({"omitted":"command_interrupted"}))
            }
            // An ambiguous launch has an observation checkpoint. A lost open
            // has its catalog reservation. Retry inspection until the deadline.
            Err(_) if unix_now_ms()? < intent.deadline => None,
            Err(_) => Some(json!({"omitted":"command_unknown"})),
        };
    }
    storage
        .transaction_sync(|storage| {
            let tx = Transaction::alarm(storage, unix_now_ms()?);
            let saved = tx
                .document::<Intent>(COMMAND)?
                .ok_or(Error::RequestConflict)?;
            if saved.name != intent.name {
                return Err(Error::RequestConflict.into());
            }
            if state(&tx)?.is_none_or(|s| s.turn.is_none()) {
                if intent.retired {
                    tx.delete_document(COMMAND)?;
                    archive::after_command(&tx)?;
                }
                return Ok(());
            }
            if let Some(browser) = &intent.preview {
                // Never restore a frame after close or lose a newer click
                // while awaiting the provider. The next alarm rereads it.
                if intent.retired {
                    tx.delete_document(COMMAND)?;
                    return Ok(tx.set_alarm(Some(tx.now_ms()))?);
                }
                if saved.result.is_some()
                    || saved
                        .preview
                        .as_ref()
                        .is_none_or(|b| b.step != browser.step)
                {
                    return Ok(tx.set_alarm(Some(tx.now_ms()))?);
                }
                if let Some((key, page)) = intent.remainder.take() {
                    storage.put_json(&key, &page)?;
                }
            }
            let next = if intent.result.is_some() || saved.manifest.is_none() {
                0
            } else if intent.preview.as_ref().is_some_and(|b| b.jpeg.is_none()) {
                250
            } else {
                1000
            };
            tx.put_document(COMMAND, &intent)?;
            tx.set_alarm(Some(tx.now_ms().saturating_add(next)))?;
            Ok(())
        })
        .map_err(Error::sdk)?;
    Ok(true)
}

#[cfg(test)]
#[path = "command_tests.rs"]
mod tests;
