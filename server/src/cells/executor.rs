//! Cellar child lifecycle shared by the ActionRun alarm and live host probe.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use cellule::sdk::{
    Context, HandlerFuture, Storage,
    containers::{
        SandboxAllocation, SandboxAllocationState, SandboxCatalog, SandboxFailure,
        SandboxFailureKind,
    },
};

pub(super) const OBSERVATION_BYTES: usize = 32 * 1024;
// The last record of a step also holds a log page.
pub(super) const LOG_PAGE_BYTES: usize = 32 * 1024;
const RECORD_BYTES: usize = OBSERVATION_BYTES + LOG_PAGE_BYTES + 4096;
// shell.cjs exits with this code when the lease or the job's time limit ends.
const EXPIRED: i64 = 2;
// Jobs run beside one idle process that keeps their sandbox alive. It outlasts
// the longest job and ends a sandbox that nothing is left to stop.
pub(super) const SANDBOX_LIFE: std::time::Duration =
    std::time::Duration::from_secs((crate::actions::plan::MAX_MINUTES + 10) * 60);
// Each request includes the writer and base64 data inside Cellar's 256 KiB envelope.
pub(super) const CHUNK_BYTES: usize = 128 * 1024;
// A step of 48 KiB, the state of its job and the file table of an artifact.
const STEP_BYTES: usize = 96 * 1024;

// Both the parent and the ledger compare all immutable Cellar fields.
// A name can be reused after deletion and never identifies a generation alone.
pub(super) fn same_child(mut original: SandboxAllocation, current: &SandboxAllocation) -> bool {
    if current.revision < original.revision
        || (current.revision == original.revision && current.state != original.state)
    {
        return false;
    }
    original.revision = current.revision;
    original.state = current.state;
    original == *current
}

// Cellar permits one execution per child generation. Cancellation uses
// the same identity even when the submit reply never reached the parent.
pub(super) fn execution(manifest: &str) -> serde_json::Value {
    serde_json::json!({"execution_id":"job","manifest_digest":manifest})
}

pub(super) fn retire(
    context: &Context,
    original: SandboxAllocation,
    manifest: &str,
) -> HandlerFuture<Option<SandboxAllocation>> {
    let context = context.clone();
    let input = execution(manifest);
    Box::pin(async move {
        let catalog = SandboxCatalog::open(&context)?;
        let Some(child) = catalog
            .get(&context, &original.name)?
            .filter(|current| same_child(original.clone(), current))
        else {
            return Ok(None);
        };
        if child.state == SandboxAllocationState::Ready {
            // Cellar persists cancellation before signalling, fencing a late
            // submit. Even a lost cancel reply must not prevent destruction.
            let _ = catalog
                .execute_child(&context, &child, "container.execution.cancel", input)
                .await;
        }
        // A lost destroy reply can leave the target already deleted. Only
        // the exact catalog tombstone allows the parent to return its slot.
        let deleted = if child.state == SandboxAllocationState::Deleted {
            child
        } else {
            catalog.destroy_child(&context, &child).await?
        };
        Ok(
            (deleted.state == SandboxAllocationState::Deleted && same_child(original, &deleted))
                .then_some(deleted),
        )
    })
}

pub(super) fn command(first: Value, runner: Value, until: i64) -> Value {
    // The first process of the sandbox still has the variables of its image.
    let image = "/proc/1/environ";
    let inbox = slot("");
    let input = json!({"first":first,"runner":runner,"until":until,"inbox":inbox,"image":image});
    job_command(&[
        "/probe/runtime/bin/node",
        "-e",
        include_str!("shell.cjs"),
        &input.to_string(),
    ])
}

// gVisor's sentry and systrap threads share the 1,024-task host cgroup.
// Bound the entire unprivileged job tree before it can starve the runtime.
pub(super) fn job_command(args: &[&str]) -> Value {
    let prefix = [
        "/usr/bin/env",
        "-i",
        "PATH=/usr/bin:/bin",
        "HOME=/tmp/job",
        "TMPDIR=/tmp/job",
        "/usr/bin/prlimit",
        "--nproc=400:400",
        "--",
    ];
    json!([prefix.as_slice(), args].concat())
}

// Consume the exact refusal in the transaction that arms the next open.
// Sync it before calling Cellar so a lost reply cannot reuse a prior refusal.
pub(super) fn take_capacity_retry(
    storage: &Storage,
    name: &str,
) -> <HandlerFuture<Option<SandboxAllocation>> as std::future::Future>::Output {
    let key = format!("actions/v1/capacity/{name}");
    let Some(saved) = storage.get_json(&key)? else {
        return Ok(None);
    };
    let reserved = serde_json::from_value(saved)?;
    storage.delete(&key)?;
    Ok(Some(reserved))
}

pub(super) fn open(
    context: &Context,
    name: &str,
    approval: &str,
    binding: &'static str,
    retry: Option<SandboxAllocation>,
) -> HandlerFuture<SandboxAllocation> {
    let context = context.clone();
    let name = name.to_owned();
    let labels = super::sandbox::approved(approval);
    Box::pin(async move {
        let catalog = SandboxCatalog::open(&context)?;
        let current = catalog.get(&context, &name)?;
        if let Some(retry) = retry {
            if retry.generation != 1
                || retry.binding != binding
                || retry.state != SandboxAllocationState::Reserved
                || current.as_ref() != Some(&retry)
            {
                return Err(std::io::Error::other("Sandbox capacity reservation changed").into());
            }
        } else if let Some(current) = current {
            // Without proof of pre-submission refusal, only inspect the
            // original reservation. Never repeat an ambiguous create.
            return Ok(current);
        }
        let idle = ["/bin/sleep", &SANDBOX_LIFE.as_secs().to_string()];
        let result = catalog
            .start_child(
                &context,
                &name,
                binding,
                json!({"options":{"enable_internet":false,"entrypoint":idle,"labels":labels}}),
            )
            .await;
        let Err(error) = result else {
            return result;
        };
        if error.downcast_ref::<SandboxFailure>().map(|f| f.kind)
            != Some(SandboxFailureKind::Capacity)
        {
            return Err(error);
        }
        // Cellar proves no provider submission only for this specific start.
        // A dropped or uncheckpointed response must fall back to inspection.
        if let Some(reserved) = catalog.get(&context, &name)?.filter(|child| {
            child.state == SandboxAllocationState::Reserved && child.generation == 1
        }) {
            context.storage()?.put_json(
                &format!("actions/v1/capacity/{name}"),
                &serde_json::to_value(reserved)?,
            )?;
        }
        Err(error)
    })
}

// A lost start reply leaves the parent Reserved. Inspecting the exact
// child lets Cellar reconcile Starting without issuing another create.
pub(super) fn reconcile_open(
    context: &Context,
    reserved: SandboxAllocation,
    binding: &'static str,
) -> HandlerFuture<Option<SandboxAllocation>> {
    let context = context.clone();
    Box::pin(async move {
        let catalog = SandboxCatalog::open(&context)?;
        let Some(current) = catalog.get(&context, &reserved.name)? else {
            return Ok(None);
        };
        if reserved.state != SandboxAllocationState::Reserved
            || reserved.generation != 1
            || reserved.binding != binding
            || !same_child(reserved, &current)
        {
            return Ok(None);
        }
        if !matches!(
            current.state,
            SandboxAllocationState::Reserved | SandboxAllocationState::Ready
        ) {
            return Ok(None);
        }
        // Even a checkpointed Ready can outlive the provider on owner loss.
        let observed = catalog.inspect_child(&context, &current).await?;
        if observed["state"] != "ready" || observed["provider"]["state"] != "running" {
            return Ok(None);
        }
        if current.state == SandboxAllocationState::Ready {
            return Ok(Some(current));
        }
        catalog.confirm_ready(&context, &current).await.map(Some)
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Launch {
    Prepare,
    Retry,
    Observe,
}

fn launch_state(checkpoint: Option<&Value>) -> Launch {
    match checkpoint {
        None => Launch::Prepare,
        Some(saved) if saved.get("retry").is_some() => Launch::Retry,
        Some(_) => Launch::Observe,
    }
}

pub(super) fn launch(
    context: &Context,
    child: &SandboxAllocation,
) -> <HandlerFuture<Launch> as std::future::Future>::Output {
    let key = format!("actions/v1/command/{}", child.execution_scope);
    Ok(launch_state(context.storage()?.get_json(&key)?.as_ref()))
}

/// Why a job ended before its runner completed it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum End {
    /// The host had no room for the sandbox.
    Capacity,
    /// The sandbox did not start.
    Unstarted,
    /// The runner failed.
    Failed,
    /// The runner stopped at the end of its lease or of the job's time.
    Expired,
    /// The sandbox stopped.
    Stopped,
    /// The sandbox stopped at its memory limit.
    Memory,
    /// Nothing can tell how the runner is doing.
    Lost,
    /// The commit of the job did not reach the sandbox.
    Source,
}

impl End {
    /// What the log of the job says.
    pub fn text(self) -> &'static str {
        match self {
            Self::Capacity => "The server had no capacity to start the sandbox.",
            Self::Unstarted => "The sandbox did not start. The server log has the cause.",
            Self::Failed => "The runner stopped before this step finished.",
            Self::Expired => "The job reached its time limit.",
            Self::Stopped => "The sandbox stopped before this step finished.",
            Self::Memory => "The sandbox stopped because the job used all of its memory.",
            Self::Lost => "The runner lost its connection to Crab.",
            Self::Source => {
                "The commit did not reach the sandbox in time. The server log has the cause."
            }
        }
    }

    pub fn of(exit: i64) -> Self {
        if exit == EXPIRED {
            Self::Expired
        } else {
            Self::Failed
        }
    }
}

/// Why the sandbox of a job does not run, if that is final.
pub(super) fn gone(context: &Context, child: &SandboxAllocation) -> HandlerFuture<Option<End>> {
    let (context, child) = (context.clone(), child.clone());
    Box::pin(async move {
        let catalog = SandboxCatalog::open(&context)?;
        Ok(end(&catalog.inspect_child(&context, &child).await?))
    })
}

// Cellar inspects a sandbox only between two operations. One that is still
// starting then had its only start fail.
fn end(sandbox: &Value) -> Option<End> {
    let provider = &sandbox["provider"];
    match sandbox["state"].as_str() {
        _ if provider["state"] != "stopped" => None,
        Some("starting") => Some(End::Unstarted),
        Some("ready") if provider["memory"] == true => Some(End::Memory),
        Some("ready") => Some(End::Stopped),
        _ => None,
    }
}

#[test]
fn only_a_final_state_of_the_sandbox_ends_its_job() {
    let end = |state, provider| end(&json!({"state":state,"provider":provider}));
    let stopped = json!({"state":"stopped","generation":null});
    let memory = json!({"state":"stopped","generation":null,"memory":true});
    let running = json!({"state":"running","generation":null});
    assert_eq!(end("ready", stopped.clone()), Some(End::Stopped));
    assert_eq!(end("ready", memory), Some(End::Memory));
    assert_eq!(end("starting", stopped.clone()), Some(End::Unstarted));
    // The start can still arrive, or the job is ending already.
    assert_eq!(end("unstarted", stopped.clone()), None);
    assert_eq!(end("deleting", stopped), None);
    assert_eq!(end("ready", running), None);
}

pub(super) enum Turn {
    /// Nothing to record yet.
    Wait,
    /// The command started, or one more frame is safe.
    Moved,
    Page(Progress),
    /// The process ended and every complete line it wrote was consumed.
    Stopped(End),
    /// Cellar cannot tell any more what became of the command.
    Lost,
}

pub(super) struct Progress {
    pub index: usize,
    pub observation: Value,
    // Live previews must close even if a terminated command left queued output.
    pub running: bool,
    // Why the server failed this step without running it.
    pub error: Option<String>,
    // The exit code, once the process ended and no frame remains.
    pub exit: Option<i64>,
    // Consume only in the transaction appending this page. The same
    // checkpoint can contain several records or a partial next record.
    pub remainder: Option<(String, Value)>,
}

/// Where the runner finds a delivery. Shared memory still has room for it when
/// a step has filled the disk of the job.
pub(super) fn slot(name: &str) -> String {
    format!("/dev/shm/crab-{name}")
}

fn delivery_request(path: &str, bytes: &[u8]) -> Value {
    // Docker archive writes land below the mounts of runsc.
    // Publish inside the sandbox with fixed code. Workflow data is a
    // separate argument, never executable text in the delivery helper.
    let writer = r#"const fs=require("node:fs"); const slot=process.argv[1]; const tmp=slot+"."+process.pid; fs.writeFileSync(tmp,Buffer.concat(process.argv.slice(2).map(s=>Buffer.from(s,"base64"))),{flag:"wx"}); fs.renameSync(tmp,slot)"#;
    // Split before encoding to keep each argument below MAX_ARG_STRLEN.
    // A lease ticket always fits one argument, inspected by the host guard.
    let mut cmd = vec![
        "/usr/bin/env",
        "-i",
        "/probe/runtime/bin/node",
        "-e",
        writer,
        path,
    ]
    .into_iter()
    .map(str::to_owned)
    .collect::<Vec<_>>();
    cmd.extend(bytes.chunks(64 * 1024).map(|part| STANDARD.encode(part)));
    json!({"options":{"cmd":cmd},"max_bytes":1024})
}

#[test]
fn full_chunk_fits_the_sandbox_message_and_each_linux_argument() {
    use cellule::sdk::containers::MAX_SANDBOX_MESSAGE_BYTES;

    let request = delivery_request(&slot("artifact-7-128"), &vec![0xff; CHUNK_BYTES]);
    assert!(serde_json::to_vec(&request).unwrap().len() <= MAX_SANDBOX_MESSAGE_BYTES);
    for arg in request["options"]["cmd"].as_array().unwrap() {
        assert!(arg.as_str().unwrap().len() < 128 * 1024);
    }
}

pub(super) async fn publish(
    ctx: &Context,
    child: &SandboxAllocation,
    name: &str,
    bytes: &[u8],
) -> <HandlerFuture<Value> as std::future::Future>::Output {
    let request = delivery_request(&slot(name), bytes);
    let delivery = SandboxCatalog::open(ctx)?
        .execute_child(ctx, child, "container.exec_output", request)
        .await?;
    if delivery["exit_code"] != 0 || (name == "lease" && delivery["armed"] != true) {
        return Err(std::io::Error::other("Actions sandbox delivery failed").into());
    }
    Ok(delivery)
}

// A reply can be lost after the process consumes its input. Retry only
// the same numbered file. The running command reads each slot just once.
pub(super) fn resume(
    context: &Context,
    child: SandboxAllocation,
    index: usize,
    step: Value,
) -> HandlerFuture<()> {
    let ctx = context.clone();
    Box::pin(async move {
        let storage = ctx.storage()?;
        let key = format!("actions/v1/command/{}", child.execution_scope);
        let mut saved = storage
            .get_json(&key)?
            .ok_or_else(|| std::io::Error::other("Missing Actions command"))?;
        let mut bytes = serde_json::to_vec(&step)?;
        bytes.push(b'\n');
        if saved["index"] != index || bytes.len() > STEP_BYTES {
            return Err(std::io::Error::other("Invalid Actions step").into());
        }
        let next = index + 1;
        publish(&ctx, &child, &format!("step-{next}"), &bytes).await?;
        saved["index"] = json!(next);
        saved["error"] = step["error"].clone();
        saved["data"] = json!("");
        storage.put_json(&key, &saved)?;
        storage.sync().await?;
        Ok(())
    })
}

// One managed execution per generation. Only Cellar's typed capacity
// refusal proves submission never reached the provider.
pub(super) fn advance(
    context: &Context,
    child: SandboxAllocation,
    manifest: &str,
    launch: Launch,
    cmd: Value,
    error: Value,
) -> HandlerFuture<Turn> {
    let ctx = context.clone();
    let input = execution(manifest);
    Box::pin(async move {
        let storage = ctx.storage()?;
        let catalog = SandboxCatalog::open(&ctx)?;
        let key = format!("actions/v1/command/{}", child.execution_scope);
        let checkpoint = storage.get_json(&key)?;
        // Authority checks and staging can yield. Never turn an observation
        // into a launch or reuse another turn's consumed retry permission.
        if launch_state(checkpoint.as_ref()) != launch {
            return Ok(Turn::Wait);
        }
        if checkpoint
            .as_ref()
            .is_some_and(|saved| saved["input"] != input)
        {
            return Err(std::io::Error::other("Actions execution identity changed").into());
        }
        let mut saved = match checkpoint {
            Some(saved) if launch == Launch::Observe => saved,
            pending => {
                // Consume a proven refusal before crossing the launch gate. Losing
                // the reply after sync must leave only an observation intent.
                let (argv, error) = match pending {
                    Some(mut saved) => (saved["retry"].take(), saved["error"].take()),
                    None => (cmd, error),
                };
                let mut intent = json!({
                    "input":input,"cursor":0,"data":"","index":0,"bytes":0,"error":error
                });
                storage.put_json(&key, &intent)?;
                storage.sync().await?;
                let mut request = input;
                request["cmd"] = argv.clone();
                let Err(error) = catalog
                    .execute_child(&ctx, &child, "container.execution.submit", request)
                    .await
                else {
                    return Ok(Turn::Moved);
                };
                if error.downcast_ref::<SandboxFailure>().map(|f| f.kind)
                    != Some(SandboxFailureKind::Capacity)
                {
                    return Err(error);
                }
                // Cellar refused before creating the execution. Preserve the
                // exact staged inputs and deadline without repeating transfers.
                intent["retry"] = argv;
                storage.put_json(&key, &intent)?;
                storage.sync().await?;
                return Ok(Turn::Wait);
            }
        };
        let status = catalog
            .execute_child(&ctx, &child, "container.execution.observe", input.clone())
            .await?;
        let invalid = || std::io::Error::other("Invalid Actions observation");
        let exit = match status["state"].as_str() {
            _ if status["cancel_requested"] != false => return Ok(Turn::Wait),
            Some("running") => None,
            Some("terminated") => Some(status["exit_code"].as_i64().ok_or_else(invalid)?),
            // Without a revision the command never reached the sandbox.
            Some("unknown") if status["revision"] != 0 => return Ok(Turn::Lost),
            _ => return Ok(Turn::Wait),
        };
        let mut data = STANDARD.decode(saved["data"].as_str().ok_or_else(invalid)?)?;
        let position = status["position"]
            .as_u64()
            .filter(|v| *v <= 2048)
            .ok_or_else(invalid)?;
        let cursor = status["cursor"]
            .as_u64()
            .filter(|v| *v <= position)
            .ok_or_else(invalid)?;
        if let Some(end) = data
            .iter()
            .position(|b| *b == b'\n')
            .filter(|_| saved["cursor"] == cursor)
        {
            let index = saved["index"]
                .as_u64()
                .filter(|v| *v < crate::actions::plan::MAX_STEPS as u64)
                .ok_or_else(invalid)? as usize;
            let observation: Value = serde_json::from_slice(&data[..end])?;
            let error = saved["error"].as_str().map(str::to_owned);
            // Only the last record of a step has other fields than its page.
            let partial = observation.get("log").is_none();
            let single = observation.as_object().is_some_and(|o| o.len() == 1);
            if end > RECORD_BYTES || (partial && !single) || (!partial && end + 1 != data.len()) {
                return Err(invalid().into());
            }
            let remainder = partial.then(|| {
                saved["data"] = json!(STANDARD.encode(&data[end + 1..]));
                (key, saved)
            });
            return Ok(Turn::Page(Progress {
                index,
                observation,
                error,
                running: exit.is_none(),
                exit: exit.filter(|_| cursor == position),
                remainder,
            }));
        }
        if cursor == position {
            return Ok(exit.map_or(Turn::Wait, |exit| Turn::Stopped(End::of(exit))));
        }
        let sequence = cursor + 1;
        if saved["cursor"] == cursor {
            let mut request = input.clone();
            request["cursor"] = json!(cursor);
            let frame = catalog
                .execute_child(&ctx, &child, "container.execution.read", request)
                .await?;
            let bytes = STANDARD.decode(frame["data"].as_str().ok_or_else(invalid)?)?;
            let digest = format!("{:x}", Sha256::digest(&bytes));
            if frame["channel"] != "stdout"
                || frame["sequence"] != sequence
                || frame["chunk_digest"] != digest
                || data.len() > RECORD_BYTES
                || bytes.len() > 64 * 1024
            {
                return Err(invalid().into());
            }
            // The observations and pages of a job share a checkpoint budget.
            // Only a new frame is charged, including on lost ack.
            let total = saved["bytes"]
                .as_u64()
                .and_then(|n| n.checked_add(bytes.len() as u64))
                .filter(|n| *n <= 4 * 1024 * 1024)
                .ok_or_else(invalid)?;
            saved["bytes"] = json!(total);
            data.extend(bytes);
            saved["data"] = json!(STANDARD.encode(&data));
            saved["cursor"] = json!(sequence);
            saved["chunk_digest"] = json!(digest);
            // A lost acknowledgement must replay the same durable receipt.
            storage.put_json(&key, &saved)?;
            storage.sync().await?;
        }
        if saved["cursor"] != sequence || sequence > position {
            return Err(invalid().into());
        }
        let mut ack = input;
        ack["sequence"] = json!(sequence);
        ack["chunk_digest"] = saved["chunk_digest"].clone();
        ack["commit_digest"] = json!(format!("{:x}", Sha256::digest(serde_json::to_vec(&saved)?)));
        let receipt = catalog
            .execute_child(&ctx, &child, "container.execution.ack", ack)
            .await?;
        if receipt["sequence"] != sequence {
            return Err(invalid().into());
        }
        Ok(Turn::Moved)
    })
}
