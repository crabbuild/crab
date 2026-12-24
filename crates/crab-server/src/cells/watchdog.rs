//! The container owner enforces the committed lease even if the guest stops responding.
use super::{Error, Result, sandbox::CLASS, unix_now_ms};
use base64::{Engine, engine::general_purpose::STANDARD};
use cellar::{
    engine_api::RequestBody,
    host_channels::{CallChains, CallOrder, DoCallReq, submit_do_call},
    http_streams::RequestBodyGuard,
    sdk::{
        Context, HandlerFuture,
        containers::{SandboxExecutor, SandboxFailure, SandboxFailureKind},
    },
};
use ed25519_dalek::{Signature, VerifyingKey};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, Command},
    sync::{Mutex, oneshot},
    task::{AbortHandle, Id, JoinHandle},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

fn engine() -> Result<reqwest::Client> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3));
    #[cfg(unix)]
    let client = client.unix_socket("/var/run/docker.sock");
    if !cfg!(target_os = "linux") {
        return Err(Error::Invalid(
            "Actions require a local Linux container engine",
        ));
    }
    client.build().map_err(Error::sdk)
}

async fn signal(docker: &reqwest::Client, id: &str) -> bool {
    let response = docker
        .post(format!("http://localhost/containers/{id}/kill?signal=9"))
        .send()
        .await;
    matches!(response, Ok(r) if matches!(r.status().as_u16(), 204 | 404 | 409))
}

// The pipe has one writer, owned by the serving worker. Losing the entire
// process closes it even if the worker never runs a destructor or alarm.
async fn guard(id: &str) -> Result<(ChildStdin, JoinHandle<()>)> {
    use std::process::Stdio;
    let mut command = Command::new("/proc/self/exe");
    #[cfg(not(test))]
    command.arg("--actions-guard");
    // Parallel libtest writes progress after 60 seconds. Its stdout is
    // the readiness pipe, which the parent closes after the handshake.
    #[cfg(test)]
    command.args([
        "--test-threads=1",
        "--exact",
        "cells::watchdog::tests::guard_process",
        "--ignored",
        "--nocapture",
    ]);
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(Error::sdk)?;
    let mut pipe = child.stdin.take().ok_or(Error::Unavailable)?;
    let mut ready = BufReader::new(child.stdout.take().ok_or(Error::Unavailable)?);
    let monitor = tokio::spawn(async move {
        if !child.wait().await.is_ok_and(|status| status.success()) {
            tracing::error!("Actions crash guard exited abnormally");
        }
    });
    pipe.write_all(id.as_bytes()).await.map_err(Error::sdk)?;
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), ready.read_until(6, &mut response))
        .await
        .map_err(Error::sdk)?
        .map_err(Error::sdk)?;
    if response.last() != Some(&6) {
        return Err(Error::Unavailable);
    }
    Ok((pipe, monitor))
}

/// Run the private Actions worker-loss guard without loading server credentials.
#[doc(hidden)]
pub fn actions_guard() -> std::process::ExitCode {
    use std::io::{Read, Write};
    let run = || -> Result<()> {
        let mut stdin = std::io::stdin().lock();
        let mut bytes = [0; 64];
        stdin.read_exact(&mut bytes).map_err(Error::sdk)?;
        let id = std::str::from_utf8(&bytes).map_err(Error::sdk)?;
        blake3::Hash::from_hex(id).map_err(Error::sdk)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(Error::sdk)?;
        let docker = runtime.block_on(async { engine() })?;
        let mut stdout = std::io::stdout().lock();
        stdout
            .write_all(&[6])
            .and_then(|()| stdout.flush())
            .map_err(Error::sdk)?;
        drop(stdout);
        let mut finish = [0];
        if stdin.read_exact(&mut finish).is_ok() && finish == *b"D" {
            return Ok(());
        }
        runtime.block_on(async {
            while !signal(&docker, id).await {
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        });
        Ok(())
    };
    if run().is_ok() {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    }
}

// Cellar unloads idle Cells to make room for others and destroys the container
// of each one. It keeps a Cell whose call still waits for an earlier one, which
// is the returned turn. Work passed to `Context::wait_until` does not count.
fn occupy(scope: &str) -> Result<CallOrder> {
    let calls = CallChains::default();
    let turn = calls.enter(scope);
    let body = RequestBody::from(Vec::new());
    let accepted = submit_do_call(DoCallReq {
        request_id: None,
        cancel: None,
        deliver_abort_to_handler: false,
        scope: scope.to_owned(),
        name: None,
        url: "http://sandbox/".to_owned(),
        method: "GET".to_owned(),
        body_guard: RequestBodyGuard::of(&body),
        body,
        headers: Vec::new(),
        // Nobody needs the answer. A sandbox Cell refuses such calls.
        reply: oneshot::channel().0,
        order: Some(calls.enter(scope)),
        parent: None,
    });
    accepted.then_some(turn).ok_or(Error::Unavailable)
}

struct Timer {
    id: String,
    pipe: ChildStdin,
    monitor: AbortHandle,
    until: i64,
    deadline: Instant,
}

pub(super) struct Watchdog {
    inner: Arc<dyn SandboxExecutor>,
    approvals: BTreeSet<String>,
    docker: reqwest::Client,
    key: VerifyingKey,
    image: String,
    fence: String,
    platform: &'static str,
    slots: u8,
    timers: Mutex<BTreeMap<String, Timer>>,
    // Dropping a sender lets Cellar unload the Cell of that sandbox.
    held: Mutex<BTreeMap<String, oneshot::Sender<()>>>,
    closing: CancellationToken,
}

/// The label that binds a sandbox to the approval of its run.
pub(super) fn approved(digest: &str) -> Value {
    json!([["approval", digest]])
}

fn check_host(info: &Value, slots: u8) -> Result<()> {
    if info["NCPU"]
        .as_u64()
        .is_none_or(|count| count < 2 * u64::from(slots))
    {
        return Err(Error::Invalid(
            "Actions compute-2 requires two Docker CPUs per slot",
        ));
    }
    if info["MemTotal"]
        .as_u64()
        .is_none_or(|bytes| !super::enrollment::has_executor_memory(bytes, slots))
    {
        return Err(Error::Invalid(
            "Insufficient Docker memory for Actions slots",
        ));
    }
    let args = info["Runtimes"]["runsc"]["runtimeArgs"].as_array();
    // The runtime registration can disappear on a daemon restart. Check
    // the qualified root overlay before a workflow can reserve a child.
    if args.is_none_or(|args| {
        let mut overlays = args
            .iter()
            .filter_map(Value::as_str)
            .filter(|arg| arg.starts_with("--overlay"));
        overlays.next() != Some("--overlay2=root:self,size=134217728") || overlays.next().is_some()
    }) {
        return Err(Error::Invalid(
            "Actions requires runsc with the 128 MiB root overlay",
        ));
    }
    Ok(())
}

impl Watchdog {
    pub(super) async fn install(
        approvals: BTreeSet<String>,
        key: VerifyingKey,
        image: &str,
        fence: &str,
        platform: &'static str,
        slots: u8,
        closing: CancellationToken,
    ) -> Result<Arc<Self>> {
        let digest = super::sandbox::configuration();
        let inner =
            cellar_container::ChildExecutor::native_with_executions(digest).map_err(Error::sdk)?;
        let host = Arc::new(Self {
            inner: Arc::new(inner),
            approvals,
            docker: engine()?,
            key,
            image: image.to_owned(),
            fence: fence.to_owned(),
            platform,
            slots,
            timers: Default::default(),
            held: Default::default(),
            closing,
        });
        host.check_capacity().await?;
        Ok(host)
    }

    async fn check_capacity(&self) -> Result<()> {
        let image = |id: &str| {
            self.docker
                .get(format!("http://localhost/images/{id}/json"))
        };
        let (host, runner, fence) = tokio::try_join!(
            inspect(self.docker.get("http://localhost/info")),
            inspect(image(&self.image)),
            inspect(image(&self.fence)),
        )?;
        check_host(&host, self.slots)?;
        for (info, id) in [(runner, &self.image), (fence, &self.fence)] {
            if info["Id"] != *id || info["Os"] != "linux" || info["Architecture"] != self.platform {
                return Err(Error::Invalid(
                    "Actions image identity or platform mismatch",
                ));
            }
        }
        Ok(())
    }

    // Keep the Cell until its sandbox is destroyed, the server stops, or no
    // job can still use it.
    async fn hold(&self, context: &Context) -> Result<()> {
        let scope = &context.identity().ok_or(Error::RequestConflict)?.scope;
        let turn = occupy(scope)?;
        let (release, released) = oneshot::channel::<()>();
        let closing = self.closing.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = released => {}
                () = closing.cancelled() => {}
                () = tokio::time::sleep(super::executor::SANDBOX_LIFE) => {}
            }
            drop(turn);
        });
        self.held.lock().await.insert(scope.clone(), release);
        Ok(())
    }

    async fn containers(&self, scope: &str, all: bool) -> Result<Value> {
        let filters =
            json!({"label":[format!("cellar.cell={scope}"),format!("cellar.class={CLASS}")]});
        let request = self
            .docker
            .get("http://localhost/containers/json")
            .query(&[("all", all.to_string()), ("filters", filters.to_string())]);
        inspect(request).await
    }

    // The kernel stops the whole sandbox if its job needs more memory.
    async fn out_of_memory(&self, scope: &str) -> Result<bool> {
        let rows = self.containers(scope, true).await?;
        let id = rows[0]["Id"].as_str().ok_or(Error::RequestConflict)?;
        let url = format!("http://localhost/containers/{id}/json");
        Ok(inspect(self.docker.get(url)).await?["State"]["OOMKilled"] == true)
    }

    async fn arm(self: &Arc<Self>, scope: &str, ticket: &[u8]) -> Result<()> {
        let (until, signature): (i64, Vec<u8>) = serde_json::from_slice(ticket)?;
        let message = format!("crab/actions/lease/v1/{scope}/{until}");
        let signature = Signature::from_slice(&signature).map_err(Error::sdk)?;
        self.key
            .verify_strict(message.as_bytes(), &signature)
            .map_err(Error::sdk)?;
        let now = Instant::now();
        let remaining = until.saturating_sub(unix_now_ms()?);
        if !(1..=60_000).contains(&remaining) {
            return Err(Error::Expired);
        }
        let deadline = now + Duration::from_millis(remaining as u64);
        let id = target(&self.containers(scope, false).await?, scope, &self.image)?;
        let mut timers = self.timers.lock().await;
        if Instant::now() >= deadline {
            return Err(Error::Expired);
        }
        if let Some(timer) = timers.get_mut(scope) {
            if timer.id != id
                || timer.monitor.is_finished()
                || timer.until <= unix_now_ms()?
                || timer.deadline <= Instant::now()
                || until < timer.until
            {
                return Err(Error::RequestConflict);
            }
            // A duplicate ticket cannot reset elapsed time after a clock change.
            if until > timer.until {
                timer.deadline = deadline
                    .min(timer.deadline + Duration::from_millis((until - timer.until) as u64));
                timer.until = until;
            }
            return Ok(());
        }
        // Demand a live crash guard before acknowledging the first lease.
        let (pipe, monitor) = guard(&id).await?;
        if Instant::now() >= deadline {
            return Err(Error::Expired);
        }
        timers.insert(
            scope.to_owned(),
            Timer {
                pipe,
                monitor: monitor.abort_handle(),
                id,
                until,
                deadline,
            },
        );
        let owner = self.clone();
        let scope = scope.to_owned();
        // No invocation-local handles survive. The timer only signals the
        // same container and successful catalog destruction disarms it.
        tokio::spawn(async move { owner.enforce(scope, deadline, monitor).await });
        Ok(())
    }

    async fn disarm(&self, scope: &str, expected: Option<Id>) {
        let mut timers = self.timers.lock().await;
        if let Some(id) = expected
            && timers
                .get(scope)
                .is_none_or(|timer| timer.monitor.id() != id)
        {
            return;
        }
        let timer = timers.remove(scope);
        drop(timers);
        if let Some(mut timer) = timer {
            // EOF also stops the exact ID. A lost disarm is harmless once the
            // engine confirms the stop or Cellar confirms destruction.
            let _ = timer.pipe.write_all(b"D").await;
        }
    }

    async fn enforce(
        self: Arc<Self>,
        scope: String,
        mut deadline: Instant,
        mut monitor: JoinHandle<()>,
    ) {
        let generation = monitor.id();
        let mut lost = false;
        loop {
            tokio::select! {
                _ = &mut monitor, if !lost => lost = true,
                () = tokio::time::sleep_until(deadline) => {}
            }
            let id = {
                let mut timers = self.timers.lock().await;
                let Some(timer) = timers.get_mut(&scope) else {
                    return;
                };
                // Normal disarm removes the timer before closing the pipe.
                // An early guard exit leaves a live container unprotected.
                // A late exit from a prior guard cannot revoke a new lease.
                if timer.monitor.id() != generation {
                    return;
                }
                let now = Instant::now();
                if lost && timer.deadline > now {
                    tracing::error!(%scope, "Actions crash guard lost while armed");
                    timer.deadline = now;
                }
                if timer.deadline > now {
                    deadline = timer.deadline;
                    continue;
                }
                timer.id.clone()
            };
            // Signal the immutable provider ID only. The catalog still owns
            // deletion and the Repository still charges the generation.
            if signal(&self.docker, &id).await {
                self.disarm(&scope, Some(generation)).await;
                return;
            }
            tracing::warn!(%scope,"Actions host stop pending");
            deadline = Instant::now() + Duration::from_secs(3);
        }
    }
}

async fn inspect(request: reqwest::RequestBuilder) -> Result<Value> {
    let response = request
        .send()
        .await
        .map_err(Error::sdk)?
        .error_for_status()
        .map_err(Error::sdk)?;
    let mut response = response;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(Error::sdk)? {
        if bytes.len() + chunk.len() > 1024 * 1024 {
            return Err(Error::Invalid("Oversized Actions host response"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn target(rows: &Value, scope: &str, image: &str) -> Result<String> {
    let Some([row]) = rows.as_array().map(Vec::as_slice) else {
        return Err(Error::RequestConflict);
    };
    if row["Labels"]["cellar.cell"] != scope
        || row["Labels"]["cellar.class"] != CLASS
        || row["ImageID"] != image
        || row["State"] != "running"
    {
        return Err(Error::RequestConflict);
    }
    let id = row["Id"].as_str().ok_or(Error::RequestConflict)?;
    blake3::Hash::from_hex(id).map_err(Error::sdk)?;
    Ok(id.to_owned())
}

impl SandboxExecutor for Watchdog {
    fn configuration_digest(&self) -> &str {
        self.inner.configuration_digest()
    }

    fn requires_native_capacity(&self) -> bool {
        true
    }

    fn managed_executions(&self) -> bool {
        true
    }

    fn execute(
        self: Arc<Self>,
        context: Context,
        operation: String,
        input: Value,
    ) -> HandlerFuture<Value> {
        Box::pin(async move {
            let start = operation == "container.start";
            // Peers can hold different approvals while one replaces the other.
            let labels = &input["options"]["labels"];
            if start && !self.approvals.iter().any(|a| *labels == approved(a)) {
                return Err(SandboxFailure {
                    kind: SandboxFailureKind::Refused,
                }
                .into());
            }
            // Only a refusal before entering the provider permits a retry.
            // A degraded host must still accept cancellation and destruction.
            if start && let Err(error) = self.check_capacity().await {
                tracing::warn!(%error, "Actions host unavailable before sandbox start");
                return Err(SandboxFailure {
                    kind: SandboxFailureKind::Capacity,
                }
                .into());
            }
            // The parent routes through Cellar so this runs on the child host.
            // Only the fixed lease writer carries an executor-signed deadline.
            let cmd = &input["options"]["cmd"];
            let arm =
                operation == "container.exec_output" && cmd[5] == super::executor::slot("lease");
            if arm {
                let scope = &context.identity().ok_or(Error::RequestConflict)?.scope;
                let ticket = STANDARD.decode(cmd[6].as_str().ok_or(Error::RequestConflict)?)?;
                self.arm(scope, &ticket).await?;
            }
            // A caller can disconnect during the start, so hold the Cell first.
            if start {
                self.hold(&context).await?;
            }
            let observe = operation == "container.reconcile";
            let destroy = operation == "container.destroy";
            if destroy && let Some(identity) = context.identity() {
                // Cellar erases the Cell after this event.
                self.held.lock().await.remove(&identity.scope);
                // Cellar persists Deleting before invoking the child host. Fence
                // renewals here even if the earlier managed cancel lost its reply.
                let mut timers = self.timers.lock().await;
                if let Some(timer) = timers.get_mut(&identity.scope) {
                    timer.deadline = Instant::now();
                    let id = timer.id.clone();
                    let generation = timer.monitor.id();
                    drop(timers);
                    if signal(&self.docker, &id).await {
                        self.disarm(&identity.scope, Some(generation)).await;
                    }
                }
            }
            let result = self
                .inner
                .clone()
                .execute(context.clone(), operation, input)
                .await;
            // Cellar deletes a sandbox that never started without calling us.
            if start
                && let Err(error) = &result
                && error
                    .downcast_ref::<SandboxFailure>()
                    .is_some_and(|failure| failure.kind != SandboxFailureKind::Unknown)
                && let Some(identity) = context.identity()
            {
                self.held.lock().await.remove(&identity.scope);
            }
            let mut result = result?;
            if arm {
                result["armed"] = json!(true);
            }
            if observe
                && result["state"] == "stopped"
                && let Some(identity) = context.identity()
            {
                let memory = self.out_of_memory(&identity.scope).await;
                result["memory"] = json!(memory.unwrap_or(false));
            }
            if destroy && let Some(identity) = context.identity() {
                self.disarm(&identity.scope, None).await;
            }
            Ok(result)
        })
    }
}

#[cfg(test)]
#[path = "watchdog_tests.rs"]
mod tests;
