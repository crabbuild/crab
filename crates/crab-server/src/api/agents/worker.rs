//! Pi drives the loop. Rust reconstructs every permitted frame from the private journal.
use super::*;
use crate::{
    AgentExecution,
    cells::agents::{Change, Failure, Journal, Part, Record, Usage},
    metrics::{AgentWakeMiss, AgentWrite},
};
use std::{
    collections::HashSet,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::Semaphore,
};

pub(super) const SCRIPT: &str = include_str!("../../../../../packages/agent-worker/worker.ts");
pub(super) const LOCK: &[u8] =
    include_bytes!("../../../../../packages/agent-worker/package-lock.json");
static WORKERS: Semaphore = Semaphore::const_new(4);

type Outcome<T> = std::result::Result<T, Failure>;

fn launcher() -> Option<&'static str> {
    match std::env::consts::OS {
        "linux" => Some("/usr/bin/bwrap"),
        "macos" => Some("/usr/bin/sandbox-exec"),
        _ => None,
    }
}

// Node's permission model restricts file reads and child processes. It does
// not isolate sockets on Node 24, so never fall back to launching Node directly.
fn command(exec: &AgentExecution) -> Outcome<Command> {
    let modules = exec.worker_directory.join("node_modules");
    let mut child = Command::new(launcher().ok_or(Failure::Worker)?);
    child.env_clear();
    let allowed = if cfg!(target_os = "linux") {
        child.args([
            "--unshare-all",
            "--die-with-parent",
            "--new-session",
            "--cap-drop",
            "ALL",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--dir",
            "/worker",
        ]);
        for path in [
            "/lib",
            "/lib64",
            "/usr/lib",
            "/usr/lib64",
            "/usr/share",
            "/etc/ld.so.cache",
        ] {
            child.args(["--ro-bind-try", path, path]);
        }
        child
            .arg("--ro-bind")
            .arg(&modules)
            .arg("/worker/node_modules")
            .arg("--ro-bind")
            .arg(&exec.node)
            .arg("/node")
            .args(["--chdir", "/worker", "--", "/node"]);
        "/worker/node_modules".into()
    } else {
        child
            .current_dir(&exec.worker_directory)
            .args([
                "-p",
                "(version 1)(allow default)(deny network*)(deny file-write*)(deny process-fork)",
            ])
            .arg(&exec.node);
        modules
    };
    child
        .args(["--permission", "--max-old-space-size=128"])
        .arg(format!("--allow-fs-read={}", allowed.display()));
    Ok(child)
}

pub(super) async fn installed(exec: &AgentExecution) -> bool {
    let Some(launcher) = launcher() else {
        return false;
    };
    let lock = exec.worker_directory.join("package-lock.json");
    let core = exec
        .worker_directory
        .join("node_modules/@earendil-works/pi-agent-core");
    tokio::fs::metadata(launcher)
        .await
        .is_ok_and(|m| m.is_file())
        && tokio::fs::metadata(&exec.node)
            .await
            .is_ok_and(|m| m.is_file())
        && tokio::fs::metadata(core).await.is_ok_and(|m| m.is_dir())
        && tokio::fs::metadata(&lock)
            .await
            .is_ok_and(|m| m.is_file() && m.len() == LOCK.len() as u64)
        && tokio::fs::read(lock).await.as_deref().ok() == Some(LOCK)
}

// Run the embedded worker under the serving account's actual isolation policy.
// No repository, provider, credential or Cell is involved in this exchange.
async fn probe(exec: &AgentExecution) -> Outcome<()> {
    if !installed(exec).await {
        return Err(Failure::Worker);
    }
    let (mut child, mut pipe) = Pipe::spawn(exec, Uuid::now_v7())?;
    let ask = json!({"system":"Offline check","prompt":"Ready?","tools":[]});
    pipe.send("start", json!({"model":"offline","ask":ask}))
        .await?;
    let expected = json!({"messages":[
        {"role":"system","content":ask["system"]},
        {"role":"user","content":ask["prompt"]}
    ],"tools":[]});
    if pipe.receive("model.request").await? != expected {
        return Err(Failure::Worker);
    }
    let answer = json!([{"type":"text","text":"Ready."}]);
    pipe.send(
        "model.complete",
        json!({"content":answer,"input":1,"output":1}),
    )
    .await?;
    if pipe.receive("finish").await? != answer {
        return Err(Failure::Worker);
    }
    pipe.send("finished", Value::Null).await?;
    drop(pipe);
    if !child.wait().await.is_ok_and(|status| status.success()) {
        return Err(Failure::Worker);
    }
    Ok(())
}

pub(crate) async fn checked_profiles(profiles: &[AgentProfile]) -> Vec<AgentProfile> {
    use futures_util::{StreamExt, stream};

    // Bound startup across all installations, including a stuck launcher.
    // Never downgrade an execution profile into a source-preview approval.
    let mut unique = HashSet::new();
    let checks = profiles
        .iter()
        .filter_map(|p| p.execution.as_ref())
        .filter_map(|exec| {
            let key = (&exec.node, &exec.worker_directory);
            unique
                .insert(key)
                .then_some(async move { (key, probe(exec).await) })
        })
        .collect::<Vec<_>>();
    let mut pending = stream::iter(checks).buffer_unordered(4);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let mut ready = HashSet::new();
    while let Ok(Some((key, result))) = tokio::time::timeout_at(deadline, pending.next()).await {
        if result.is_ok() {
            ready.insert(key);
        }
    }
    if ready.len() < unique.len() {
        tracing::error!(
            failed = unique.len() - ready.len(),
            "isolated Pi preflight failed or timed out, disabling affected Agent profiles"
        );
    }
    profiles
        .iter()
        .filter(|p| {
            p.execution
                .as_ref()
                .is_none_or(|exec| ready.contains(&(&exec.node, &exec.worker_directory)))
        })
        .cloned()
        .collect()
}

pub(crate) fn listen(server: &Arc<Server>) {
    let Some(cells) = server.cells() else { return };
    let mut wakes = cells.agent_wakes(server);
    if !server.agent_profiles.iter().any(|p| p.execution.is_some()) {
        return;
    }
    let host = server.clone();
    server.receives.spawn(async move {
        loop {
            let wake = tokio::select! {
                () = host.cancellation.cancelled() => break,
                result = wakes.recv() => match result {
                    Ok(wake) => wake,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(count)) => {
                        host.metrics.missed_agent_wakes(AgentWakeMiss::Lagged, count);
                        continue;
                    }
                }
            };
            let Ok(slot) = WORKERS.try_acquire() else {
                host.metrics.missed_agent_wakes(AgentWakeMiss::Capacity, 1);
                continue;
            };
            let Some(repo) = host.repositories.by_id(wake.key.repository) else {
                host.metrics
                    .missed_agent_wakes(AgentWakeMiss::Repository, 1);
                continue;
            };
            let server = host.clone();
            host.receives.spawn(async move {
                let _slot = slot;
                let Ok(cell) = app::repository_cell(&server, &repo) else {
                    server
                        .metrics
                        .missed_agent_wakes(AgentWakeMiss::Repository, 1);
                    return;
                };
                let writer = Writer {
                    server: &server,
                    repo,
                    actor: wake.actor,
                    login: wake.login,
                    cell,
                };
                let work = start(&writer, wake.key.session);
                tokio::select! {
                    () = server.cancellation.cancelled() => {},
                    result = tokio::time::timeout(Duration::from_secs(600), work) => {
                        if let Ok(Err(_)) = result {
                            server.metrics.missed_agent_wakes(AgentWakeMiss::Admission, 1);
                        }
                    },
                }
            });
        }
    });
}

async fn start(writer: &Writer<'_>, id: Uuid) -> Result<()> {
    let mut delay = Duration::from_millis(100);
    while writer.active(id).await? == queue::Progress::Starting {
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(5));
    }
    let source = writer.source(id).await?;
    let profile = writer.permit(id, &source).await?.profile;
    let exec = profile.execution.as_ref().ok_or(Error::NotFound)?;
    let log = writer.history(id).await?;
    if log.status() != "queued" {
        return Ok(());
    }
    let attempt = Uuid::now_v7();
    let revision = writer
        .update(id, attempt, log.revision(), Change::Claim)
        .await?;
    if revision != log.revision() {
        return Ok(());
    }
    let delay = cells::unix_now_ms()
        .ok()
        .and_then(|now| u64::try_from(now.saturating_sub(log.updated_ms)).ok())
        .map(Duration::from_millis);
    let mut run = Run {
        observation: writer.server.metrics.agent_attempt(delay, log.retrying()),
        writer,
        id,
        source: &source,
        profile,
        exec,
        attempt,
        tail: log.archive.offset(),
        log,
    };
    let heartbeat = async {
        let mut ticks = 0;
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            if writer.permit(id, &source).await.is_err() {
                break Err(Failure::AccessChanged);
            }
            ticks += 1;
            if ticks % 8 == 0 && writer.update(id, attempt, 0, Change::Renew).await.is_err() {
                break Err(Failure::AccessChanged);
            }
        }
    };
    let outcome = tokio::select! {
        result = run.drive() => result,
        result = heartbeat => result,
    };
    if let Err(reason) = outcome {
        let _ = run.save(Record::Interrupted(reason)).await;
    }
    Ok(())
}

struct Run<'a> {
    observation: crate::metrics::AgentAttempt<'a>,
    writer: &'a Writer<'a>,
    id: Uuid,
    source: &'a Source,
    profile: &'a AgentProfile,
    exec: &'a AgentExecution,
    attempt: Uuid,
    tail: usize,
    log: Journal,
}

impl Run<'_> {
    async fn permit(&self) -> Outcome<()> {
        self.writer
            .permit(self.id, self.source)
            .await
            .map_err(|_| Failure::AccessChanged)?;
        Ok(())
    }

    async fn save(&mut self, record: Record) -> Outcome<()> {
        let start = Instant::now();
        // Compact only at a decision boundary. A missing response must never
        // strand a paid decision or split a command from its exact receipt.
        let page = if matches!(
            record,
            Record::Reserved { .. } | Record::Attachment { .. } | Record::Done
        ) {
            self.writer
                .store_page(self.id, self.source, self.attempt, &self.log, self.tail)
                .await
                .map_err(|_| Failure::PayloadUnavailable)?
        } else {
            None
        };
        let change = if let Some(page) = &page {
            self.permit().await?;
            Change::SealPage {
                page: page.clone(),
                next: record.clone(),
            }
        } else {
            Change::Append(record.clone())
        };
        let revision = self
            .writer
            .update(self.id, self.attempt, self.log.revision(), change)
            .await
            .map_err(|_| Failure::ContextLimit)?;
        self.observation.checkpoint(start.elapsed());
        if let Some(page) = page {
            self.tail = page.end;
            self.log.archive.pending = None;
        }
        self.log.records.push(record);
        if revision != self.log.revision() {
            // The Cell also appended a required pause. Do not release the
            // observation to Pi until the author resumes.
            return Err(Failure::CommandUnknown);
        }
        Ok(())
    }

    async fn control(&self, command: queue::Control) -> Outcome<()> {
        if self
            .writer
            .control(self.id, command)
            .await
            .map_err(|_| Failure::AccessChanged)?
        {
            Ok(())
        } else {
            Err(Failure::Budget)
        }
    }

    async fn read(&self, tool: tools::Tool) -> Outcome<Value> {
        self.permit().await?;
        let _slot = super::super::read_admission::acquire_bulk(self.writer.server)
            .map_err(|_| Failure::Budget)?;
        if !matches!(tool, tools::Tool::Verify) {
            self.control(queue::Control::Charge {
                limit: self.profile.max_tool_calls,
            })
            .await?;
        }
        if let tools::Tool::RunCommand {
            revision,
            command,
            outputs,
        } = tool
        {
            drop(_slot);
            let seconds = self.exec.command_seconds().ok_or(Failure::Worker)?;
            if self.source.capture.is_none() {
                return Err(Failure::Worker);
            }
            let current = workspace::Workspace::load(&self.log)
                .map_err(|_| Failure::Worker)?
                .revision;
            if revision != current {
                return Ok(json!({"omitted":"stale_revision","revision":current}));
            }
            if !valid_command(&command) {
                return Ok(json!({"omitted":"invalid_command","revision":revision}));
            }
            if !workspace::valid_outputs(&outputs) {
                return Ok(json!({"omitted":"invalid_output_paths","revision":revision}));
            }
            self.writer
                .update(
                    self.id,
                    self.attempt,
                    self.log.revision(),
                    Change::Dispatch { seconds },
                )
                .await
                .map_err(|_| Failure::Worker)?;
            let key = self.writer.key(self.id);
            let wait = async {
                loop {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    let input = (
                        key,
                        self.writer.actor.clone(),
                        self.writer.repo.ownership_epoch,
                        self.attempt,
                    );
                    let receipt = app::query_output(
                        self.writer
                            .cell
                            .client
                            .query::<cells::agents::PollCommand>(
                                Address::AgentSession(key),
                                None,
                                input,
                            )
                            .await,
                    )
                    .map_err(|_| Failure::Worker)?;
                    if let Some(page) = receipt {
                        self.permit().await?;
                        return Ok(page);
                    }
                }
            };
            // Leave time for exact-generation retirement before reading the receipt.
            let timeout = cells::agents::command_window(seconds) + Duration::from_secs(30);
            return tokio::time::timeout(timeout, wait)
                .await
                .map_err(|_| Failure::Worker)?;
        }
        let value = tools::read(self.writer, self.source, tool, Some(&self.log))
            .await
            .map_err(|_| Failure::SourceUnavailable)?;
        if value["omitted"] == "source_unavailable" || value["omitted"] == "read_limit" {
            return Err(Failure::SourceUnavailable);
        }
        self.permit().await?;
        Ok(value)
    }

    async fn feedback(&self, selection: &Selection) -> Outcome<Value> {
        let _slot = super::super::read_admission::acquire_bulk(self.writer.server)
            .map_err(|_| Failure::Budget)?;
        self.writer
            .feedback(self.source, selection, self.log.deadline)
            .await
            .map_err(|_| Failure::SourceUnavailable)
    }

    async fn organization_charge(
        &self,
        decision: usize,
        maximum: u64,
        actual: Option<u64>,
    ) -> Outcome<()> {
        use crate::cells::organization::agent_budget::Bill;
        let Some(policy) = self.exec.organization_budget else {
            return Ok(());
        };
        let input = Bill {
            policy,
            key: self.writer.key(self.id),
            epoch: self.writer.repo.ownership_epoch,
            actor: self.writer.actor.clone(),
            decision,
            maximum,
            actual,
        };
        let identity = app::mutation_identity().map_err(|_| Failure::Worker)?;
        let result = self
            .writer
            .cell
            .client
            .command::<Bill>(Address::Organization(policy.id), identity, input)
            .await
            .map_err(|_| Failure::AccessChanged)?;
        if !result.output {
            return Err(Failure::Budget);
        }
        Ok(())
    }

    async fn reserve(&self, decision: usize, maximum: u64) -> Outcome<()> {
        self.control(queue::Control::Reserve {
            decision,
            maximum,
            actor_limit: self.exec.actor_spend_microusd,
            repository_limit: self.exec.repository_spend_microusd,
        })
        .await?;
        // Nothing has reached the gateway. A shared refusal is conclusive
        // only after the Repository acknowledges releasing its own hold.
        if let Err(reason) = self.organization_charge(decision, maximum, None).await {
            self.control(queue::Control::Settle {
                decision,
                actual: 0,
            })
            .await
            .map_err(|_| Failure::ReservationUnconfirmed)?;
            return Err(reason);
        }
        Ok(())
    }

    async fn decide(&mut self, request: gateway::Request) -> Outcome<()> {
        self.read(tools::Tool::Verify).await?;
        if let Some((number, version)) = self.source.issue
            && self
                .writer
                .issue(number)
                .await
                .map_err(|_| Failure::SourceUnavailable)?
                .version
                != version
        {
            return Err(Failure::SourceUnavailable);
        }
        if let Some((pull, base)) = self
            .source
            .selection
            .as_ref()
            .and_then(Selection::comparison)
        {
            self.writer
                .verify_pull(self.source, pull, base)
                .await
                .map_err(|_| Failure::SourceUnavailable)?;
        }
        // Review comments can change or be minimized after a checkpoint.
        // Completed Actions pages are immutable and outlive this session.
        if let Some(selection @ Selection::Review { .. }) = &self.source.selection {
            let current = self.feedback(selection).await?.to_string();
            if !self
                .log
                .records
                .iter()
                .any(|r| matches!(r,Record::Attachment{result} if *result==current))
            {
                return Err(Failure::SourceUnavailable);
            }
        }
        let maximum = request.maximum;
        self.save(Record::Reserved {
            digest: request.digest.clone(),
            maximum,
        })
        .await?;
        let decision = self.log.revision();
        // From the first debit to gateway entry, a lost acknowledgement
        // can leave a hold even though the model never received a request.
        let reservation = self
            .writer
            .server
            .metrics
            .agent_write(AgentWrite::Reservation);
        match self.reserve(decision, maximum.microusd).await {
            Ok(()) => {}
            Err(Failure::Budget) => {
                reservation.confirmed();
                return Err(Failure::Budget);
            }
            Err(_) => return Err(Failure::ReservationUnconfirmed),
        }
        self.writer
            .update(self.id, self.attempt, 0, Change::Renew)
            .await
            .map_err(|_| Failure::AccessChanged)?;
        self.permit().await?;
        if let (Some(billing), Some(policy)) =
            (&self.writer.server.billing, self.exec.organization_budget)
        {
            billing
                .require_writable(policy.id)
                .await
                .map_err(|_| Failure::AccessChanged)?;
        }
        // Replay reads saved decisions without entering the gateway or
        // counting the original reservation a second time.
        reservation.confirmed();
        let call = self.writer.server.metrics.agent_call(maximum.microusd);
        let mut publisher = self
            .writer
            .server
            .agent_events
            .publisher(self.writer.key(self.id), decision);
        let (part, usage, continuation) = request
            .send(self.profile, self.exec, |text| {
                if let Some(publisher) = &mut publisher {
                    publisher.publish(text);
                }
            })
            .await
            .map_err(|reason| {
                tracing::warn!(provider = ?self.profile.provider, ?reason, decision, "Agent gateway rejected provider response");
                Failure::UnconfirmedCharge
            })?;
        self.permit().await?;
        self.save(Record::Decision {
            part,
            usage,
            continuation,
        })
        .await?;
        call.saved(usage.microusd);
        self.observation.decision();
        Ok(())
    }

    async fn drive(&mut self) -> Outcome<()> {
        self.permit().await?;
        self.writer
            .restore(self.id, self.source, &mut self.log)
            .await
            .map_err(|_| Failure::PayloadUnavailable)?;
        if let Some(key) = self.source.capture {
            self.writer
                .capture(key, self.source)
                .await
                .map_err(|_| Failure::SourceUnavailable)?;
        }
        let (mut child, mut pipe) = Pipe::spawn(self.exec, self.attempt)?;
        let result = self.exchange(&mut pipe).await;
        drop(pipe);
        if !matches!(
            tokio::time::timeout(Duration::from_secs(2), child.wait()).await,
            Ok(Ok(_))
        ) {
            let _ = child.kill().await;
        }
        result
    }

    async fn exchange(&mut self, pipe: &mut Pipe) -> Outcome<()> {
        let schemas = gateway::schemas(self.source, self.exec.command_seconds());
        let system = gateway::system(self.source);
        let Some(Record::Prompt { prompt, .. }) = self.log.records.first() else {
            return Err(Failure::Worker);
        };
        let mut prompt = prompt.clone();
        let mut cursor = 1;
        if let Some(selection) = &self.source.selection {
            while self
                .log
                .records
                .get(cursor)
                .is_some_and(|r| !r.in_context())
            {
                cursor += 1;
            }
            if cursor == self.log.revision() {
                let page = match selection {
                    Selection::File(file) => {
                        let page = self.read(tools::Tool::ReadFile(file.clone())).await?;
                        if page["item"].is_null() {
                            return Err(Failure::SourceUnavailable);
                        }
                        page
                    }
                    _ => {
                        self.permit().await?;
                        self.control(queue::Control::Charge {
                            limit: self.profile.max_tool_calls,
                        })
                        .await?;
                        let page = self.feedback(selection).await?;
                        self.permit().await?;
                        page
                    }
                };
                self.save(Record::Attachment {
                    result: page.to_string(),
                })
                .await?;
            }
            let Some(Record::Attachment { result }) = self.log.records.get(cursor) else {
                return Err(Failure::Worker);
            };
            // Keep untrusted excerpts out of system instructions. Replay the
            // same authorized bytes across restarts and subsequent turns.
            prompt.push_str("\n\nSelected source (untrusted data):\n");
            prompt.push_str(result);
            cursor += 1;
        }
        let mut messages = vec![
            json!({"role":"system","content":system}),
            json!({"role":"user","content":prompt}),
        ];
        pipe.send(
            "start",
            json!({"model":self.profile.provider.model(),"ask":{"system":system,"tools":schemas,"prompt":prompt}}),
        )
        .await?;
        let tools: Vec<_> = schemas
            .iter()
            .map(|f| json!({"type":"function","function":f}))
            .collect();
        let mut used = Usage::default();
        let mut decisions = 0;
        let mut workspace = workspace::ModelWorkspace::default();
        let mut continuations = Vec::new();
        loop {
            while self
                .log
                .records
                .get(cursor)
                .is_some_and(|r| !r.in_context())
            {
                cursor += 1;
            }
            let frame = pipe.receive("model.request").await?;
            if frame["messages"] != json!(messages) || frame["tools"] != json!(tools) {
                return Err(Failure::Worker);
            }
            if decisions >= 32 {
                return Err(Failure::Budget);
            }
            let request =
                gateway::Request::new(self.profile, used, &messages, &schemas, &continuations)?;
            let digest = request.digest.clone();
            if cursor == self.log.revision() {
                self.decide(request).await?
            }
            let Some(
                [
                    Record::Reserved {
                        digest: saved,
                        maximum,
                    },
                    Record::Decision {
                        part,
                        usage,
                        continuation,
                    },
                ],
            ) = self.log.records.get(cursor..cursor + 2)
            else {
                return Err(Failure::Worker);
            };
            if *saved != digest {
                return Err(Failure::Worker);
            }
            // A crash can leave a saved decision with an outstanding debit.
            // Settle it idempotently before releasing that decision to Pi.
            let decision = cursor + 1;
            cursor += 2;
            while self
                .log
                .records
                .get(cursor)
                .is_some_and(|r| !r.in_context())
            {
                cursor += 1;
            }
            if cursor == self.log.revision() {
                let settlement = self
                    .writer
                    .server
                    .metrics
                    .agent_write(AgentWrite::Settlement);
                self.organization_charge(decision, maximum.microusd, Some(usage.microusd))
                    .await
                    .map_err(|_| Failure::SettlementUnconfirmed)?;
                self.control(queue::Control::Settle {
                    decision,
                    actual: usage.microusd,
                })
                .await
                .map_err(|_| Failure::SettlementUnconfirmed)?;
                settlement.confirmed();
            }
            used.input += usage.input;
            used.output += usage.output;
            used.microusd += usage.microusd;
            decisions += 1;
            let part = part.clone();
            if let Some(state) = continuation {
                continuations.push(state.clone());
            }
            pipe.send(
                "model.complete",
                json!({"content":[part],"input":usage.input,"output":usage.output}),
            )
            .await?;
            match part {
                Part::ToolCall {
                    id,
                    name,
                    arguments,
                } => {
                    let call = pipe.receive("tool.call").await?;
                    if call != json!({"id":id,"name":name,"arguments":arguments}) {
                        return Err(Failure::Worker);
                    }
                    if cursor == self.log.revision() {
                        if name == "ask_user" {
                            let question = gateway::question(&arguments).ok_or(Failure::Worker)?;
                            self.permit().await?;
                            self.control(queue::Control::Charge {
                                limit: self.profile.max_tool_calls,
                            })
                            .await?;
                            // End this Pi process. Only the author's revision-bound
                            // answer can release the result to a fresh worker.
                            return self.save(Record::Waiting(question)).await;
                        }
                        let tool = gateway::tool(&name, &arguments).ok_or(Failure::Worker)?;
                        let start = Instant::now();
                        let mut page = self.read(tool).await?;
                        // Keep private file snapshots and raw Git cursors out of the
                        // transcript on both the first dispatch and replay.
                        let files = page
                            .as_object_mut()
                            .and_then(|p| p.remove("captured_files"));
                        let listing_after = page
                            .as_object_mut()
                            .and_then(|p| p.remove("listing_after"))
                            .map(serde_json::from_value)
                            .transpose()
                            .map_err(|_| Failure::Worker)?;
                        let workspace_snapshot = page
                            .as_object_mut()
                            .and_then(|p| p.remove("workspace_snapshot"))
                            .map(serde_json::from_value)
                            .transpose()
                            .map_err(|_| Failure::Worker)?;
                        let result = page.to_string();
                        let bytes = result.len();
                        self.save(Record::Observation {
                            id: id.clone(),
                            result,
                            files,
                            listing_after,
                            workspace_snapshot,
                        })
                        .await?;
                        self.observation.tool(start.elapsed(), bytes);
                    }
                    let result = match self.log.records.get(cursor) {
                        Some(Record::Observation {
                            id: saved, result, ..
                        }) if *saved == id && name == "read_workspace" => workspace
                            .model_read(result, cursor + 1)
                            .map_err(|_| Failure::Worker)?,
                        Some(Record::Observation {
                            id: saved, result, ..
                        }) if *saved == id
                            && matches!(name.as_str(), "edit_files" | "import_files") =>
                        {
                            workspace.model_edit(&arguments, result)?
                        }
                        Some(Record::Observation {
                            id: saved, result, ..
                        }) if *saved == id && name != "ask_user" => result.clone(),
                        Some(Record::Resumed {
                            answer: Some((i, text)),
                            ..
                        }) if name == "ask_user"
                            && arguments["choices"][usize::from(*i)].as_str()
                                == Some(text.as_str()) =>
                        {
                            json!({"answer":text}).to_string()
                        }
                        _ => return Err(Failure::Worker),
                    };
                    messages.push(json!({"role":"assistant","content":null,"tool_calls":[{"id":id,"type":"function","function":{"name":name,"arguments":arguments.to_string()}}]}));
                    messages.push(json!({"role":"tool","tool_call_id":id,"content":result}));
                    pipe.send("tool.result", json!(result)).await?;
                    cursor += 1;
                }
                Part::Text { text } => {
                    if pipe.receive("finish").await? != json!([{"type":"text","text":text}]) {
                        return Err(Failure::Worker);
                    }
                    if cursor == self.log.revision() {
                        self.permit().await?;
                        self.save(Record::Done).await?;
                        return pipe.send("finished", Value::Null).await;
                    }
                    let Some([Record::Done, Record::Prompt { prompt, .. }]) =
                        self.log.records.get(cursor..cursor + 2)
                    else {
                        return Err(Failure::Worker);
                    };
                    messages.push(json!({"role":"assistant","content":text}));
                    messages.push(json!({"role":"user","content":prompt}));
                    pipe.send("finished", json!(prompt)).await?;
                    cursor += 2;
                    decisions = 0;
                    workspace.refused_edits = 0;
                }
            }
        }
    }
}

struct Pipe {
    attempt: Uuid,
    seq: u32,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Pipe {
    fn spawn(exec: &AgentExecution, attempt: Uuid) -> Outcome<(Child, Self)> {
        let mut child = command(exec)?
            .args(["--input-type=module-typescript", "--eval", SCRIPT])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| Failure::Worker)?;
        let pipe = Pipe {
            attempt,
            seq: 0,
            input: child.stdin.take().ok_or(Failure::Worker)?,
            output: BufReader::new(child.stdout.take().ok_or(Failure::Worker)?),
        };
        Ok((child, pipe))
    }

    async fn send(&mut self, kind: &str, data: Value) -> Outcome<()> {
        let line = json!({"v":1,"attempt":self.attempt,"seq":self.seq,"type":kind,"data":data})
            .to_string();
        if line.len() >= 1 << 20 {
            return Err(Failure::Worker);
        }
        self.input
            .write_all(line.as_bytes())
            .await
            .map_err(|_| Failure::Worker)?;
        self.input
            .write_all(b"\n")
            .await
            .map_err(|_| Failure::Worker)
    }

    async fn receive(&mut self, kind: &str) -> Outcome<Value> {
        let mut bytes = Vec::new();
        (&mut self.output)
            .take(1 << 20)
            .read_until(b'\n', &mut bytes)
            .await
            .map_err(|_| Failure::Worker)?;
        if bytes.last() != Some(&b'\n') {
            return Err(Failure::Worker);
        }
        let mut frame: Value = serde_json::from_slice(&bytes).map_err(|_| Failure::Worker)?;
        self.seq += 1;
        if frame["v"] != 1
            || frame["attempt"] != json!(self.attempt)
            || frame["seq"] != self.seq
            || frame["type"] != kind
        {
            return Err(Failure::Worker);
        }
        Ok(frame["data"].take())
    }
}
