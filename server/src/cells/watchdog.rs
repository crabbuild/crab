//! The container owner enforces the committed lease even if the guest stops responding.
use super::{
    Error, Result,
    approvals::Directory,
    checkout::{self, Delivery, Source},
    loaded,
    network::{self, Endpoint},
    sandbox::{CLASS, approved},
    unix_now_ms,
};
use crate::server::Server;
use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::BytesMut;
use cellule::sdk::{
    Context, HandlerFuture,
    containers::{SandboxExecutor, SandboxFailure, SandboxFailureKind},
};
use ed25519_dalek::{Signature, VerifyingKey};
use futures_util::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, MutexGuard, OnceLock, PoisonError, Weak},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf},
    process::{ChildStdin, Command},
    sync::{Mutex, oneshot},
    task::{AbortHandle, Id, JoinHandle},
    time::Instant,
};
use tokio_util::{
    codec::{FramedRead, LengthDelimitedCodec},
    io::StreamReader,
    sync::CancellationToken,
    task::AbortOnDropHandle,
};

// A request to a sandbox delays the next one, also the one that cancels its job.
const SOURCE_WAIT: Duration = Duration::from_secs(2);
// Each attempt reads the whole commit again.
const SOURCE_RETRY: Duration = Duration::from_secs(5);

// The commits that sandboxes wait for or have. None says that it failed.
type Sources = BTreeMap<String, Shared<BoxFuture<'static, Option<Delivery>>>>;

pub(super) fn engine() -> Result<reqwest::Client> {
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

struct Timer {
    id: String,
    pipe: ChildStdin,
    monitor: AbortHandle,
    manifest: Option<String>,
    until: i64,
    deadline: Instant,
    // The connections of a job end with its lease.
    _network: Option<AbortOnDropHandle<()>>,
}

pub(super) enum Authority {
    Actions(Arc<Directory>),
    Agent { digest: String, expires_ms: i64 },
}

impl Authority {
    fn class(&self) -> &'static str {
        match self {
            Self::Actions(_) => CLASS,
            Self::Agent { .. } => super::agents::POOL.class,
        }
    }
}

pub(super) struct Watchdog {
    inner: Arc<dyn SandboxExecutor>,
    authority: Authority,
    docker: reqwest::Client,
    key: VerifyingKey,
    image: String,
    fence: String,
    platform: &'static str,
    capacity: super::ActionCapacity,
    server: Arc<OnceLock<Weak<Server>>>,
    sources: std::sync::Mutex<Sources>,
    timers: Mutex<BTreeMap<String, Timer>>,
    // Dropping a sender lets Cellar unload the Cell of that sandbox.
    held: Mutex<BTreeMap<String, oneshot::Sender<()>>>,
    closing: CancellationToken,
}

fn check_host(info: &Value, capacity: super::ActionCapacity, free: u64) -> Result<()> {
    if info["NCPU"]
        .as_u64()
        .is_none_or(|count| count < capacity.cpus)
    {
        return Err(Error::Invalid("Insufficient Docker CPUs for sandbox slots"));
    }
    if info["MemTotal"]
        .as_u64()
        .is_none_or(|bytes| !capacity.fits_memory(bytes))
    {
        return Err(Error::Invalid(
            "Insufficient Docker memory for sandbox slots",
        ));
    }
    let args = info["Runtimes"]["runsc"]["runtimeArgs"].as_array();
    // The runtime registration can disappear on a daemon restart. Check that
    // the disk of a job has a limit before a workflow can reserve a child.
    let mut overlays = args
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|arg| arg.starts_with("--overlay"));
    let size = overlays
        .next()
        .and_then(|arg| arg.strip_prefix("--overlay2=root:self,size="))
        .and_then(|size| size.parse::<u64>().ok());
    let required = size
        .filter(|bytes| *bytes >= capacity.overlay_bytes_per_slot && overlays.next().is_none())
        .and_then(|bytes| bytes.checked_mul(u64::from(capacity.slots)))
        .ok_or(Error::Invalid(
            "Sandbox slots require one runsc root overlay meeting the instance disk limit",
        ))?;
    if free < required {
        return Err(Error::Invalid(
            "Insufficient free Docker disk for sandbox slots",
        ));
    }
    Ok(())
}

// Jobs run as the user of the image. An entrypoint would replace the command
// that keeps their sandbox for as long as the longest job.
fn check_image(info: &Value) -> Result<()> {
    let entrypoint = info["Config"]["Entrypoint"].as_array();
    if info["Config"]["User"] != "65534:65534" || entrypoint.is_some_and(|v| !v.is_empty()) {
        return Err(Error::Invalid(
            "The Actions runner image needs the user 65534:65534 and no entrypoint",
        ));
    }
    Ok(())
}

impl Watchdog {
    pub(super) async fn install(
        authority: Authority,
        key: VerifyingKey,
        image: &str,
        fence: &str,
        platform: &'static str,
        capacity: super::ActionCapacity,
        server: Arc<OnceLock<Weak<Server>>>,
        closing: CancellationToken,
    ) -> Result<Arc<Self>> {
        let digest = match authority {
            Authority::Actions(_) => super::sandbox::configuration(),
            Authority::Agent { .. } => {
                use sha2::{Digest, Sha256};
                format!("{:x}", Sha256::digest("crab/agent/sandbox/v1"))
            }
        };
        let inner =
            cellule_container::ChildExecutor::native_with_executions(digest).map_err(Error::sdk)?;
        let host = Arc::new(Self {
            inner: Arc::new(inner),
            authority,
            docker: engine()?,
            key,
            image: image.to_owned(),
            fence: fence.to_owned(),
            platform,
            capacity,
            server,
            sources: Default::default(),
            timers: Default::default(),
            held: Default::default(),
            closing,
        });
        host.check_capacity().await?;
        Ok(host)
    }

    // Each server reads its approvals on its own. This one can still miss a new
    // approval that another one has used already.
    async fn check_start(&self, labels: &Value) -> Result<()> {
        let allowed = match &self.authority {
            Authority::Actions(directory) => {
                let approvals = directory.current();
                let earliest = unix_now_ms()?.saturating_add(1);
                approvals
                    .ids()
                    .any(|id| *labels == approved(id) && approvals.covers_ticket(id, earliest))
            }
            Authority::Agent { digest, expires_ms } => {
                *expires_ms > unix_now_ms()? && *labels == approved(digest)
            }
        };
        if !allowed {
            return Err(Error::Invalid(
                "This server does not have the approval of the run",
            ));
        }
        self.check_capacity().await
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
        // Job writes charge the daemon's filesystem, which can differ from
        // the server's capped data directory. Recheck before every start.
        let root = host["DockerRootDir"]
            .as_str()
            .map(std::path::PathBuf::from)
            .filter(|root| root.is_absolute())
            .ok_or(Error::Invalid("Missing Docker data root"))?;
        let free = tokio::task::spawn_blocking(move || fs4::available_space(root))
            .await
            .map_err(Error::sdk)?
            .map_err(Error::sdk)?;
        check_host(&host, self.capacity, free)?;
        check_image(&runner)?;
        if matches!(self.authority, Authority::Agent { .. })
            && runner["Config"]["WorkingDir"] != "/tmp/job"
        {
            return Err(Error::Invalid(
                "AgentSandbox needs a writable /tmp/job working directory",
            ));
        }
        for (info, id) in [(runner, &self.image), (fence, &self.fence)] {
            if info["Id"] != *id || info["Os"] != "linux" || info["Architecture"] != self.platform {
                return Err(Error::Invalid(
                    "Actions image identity or platform mismatch",
                ));
            }
        }
        Ok(())
    }

    // Unloading the Cell would destroy its container. Keep the Cell until its
    // sandbox is destroyed, the server stops, or no job can still use it.
    async fn hold(&self, context: &Context) -> Result<()> {
        let scope = &context.identity().ok_or(Error::RequestConflict)?.scope;
        let release = loaded::hold(scope, self.closing.clone(), super::executor::SANDBOX_LIFE)?;
        self.held.lock().await.insert(scope.clone(), release);
        Ok(())
    }

    async fn containers(&self, scope: &str, all: bool) -> Result<Value> {
        let filters = json!({"label":[format!("cellule.cell={scope}"),format!("cellule.class={}",self.authority.class())]});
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

    fn sources(&self) -> MutexGuard<'_, Sources> {
        self.sources.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // A large commit takes longer than one request, so the job asks again.
    async fn source(self: &Arc<Self>, scope: &str, sources: Vec<Source>) -> Result<Delivery> {
        let start = || {
            let (host, scope) = (self.clone(), scope.to_owned());
            let work = AbortOnDropHandle::new(tokio::spawn(async move {
                match Box::pin(host.deliver(&scope, &sources)).await {
                    Ok(delivery) => Some(delivery),
                    Err(error) => {
                        tracing::warn!(%scope, ?error, "Actions commit not delivered");
                        tokio::time::sleep(SOURCE_RETRY).await;
                        None
                    }
                }
            }));
            work.map(|found| found.ok().flatten()).boxed().shared()
        };
        let work = self
            .sources()
            .entry(scope.to_owned())
            .or_insert_with(start)
            .clone();
        match tokio::time::timeout(SOURCE_WAIT, work).await {
            Ok(Some(delivery)) => return Ok(delivery),
            Ok(None) => drop(self.sources().remove(scope)),
            Err(_) => {}
        }
        Ok(Delivery::Pending)
    }

    async fn deliver(&self, scope: &str, sources: &[Source]) -> Result<Delivery> {
        let server = self.server.get().and_then(Weak::upgrade);
        let server = server.ok_or(Error::Unavailable)?;
        let rows = self.containers(scope, false).await?;
        let id = target(&rows, scope, &self.image, self.authority.class())?;
        let approval = rows[0]["Labels"]["cellule.user.approval"].as_str();
        match &self.authority {
            Authority::Actions(directory) => {
                let approvals = directory.current();
                let private = approval
                    .and_then(|a| approvals.actions(a))
                    .ok_or(Error::RequestConflict)?;
                checkout::deliver(&server, &self.docker, &id, sources, private).await
            }
            Authority::Agent { digest, expires_ms }
                if approval == Some(digest) && *expires_ms > unix_now_ms()? =>
            {
                checkout::deliver(&server, &self.docker, &id, sources, &[]).await
            }
            _ => Err(Error::AccessDenied),
        }
    }

    async fn arm(self: &Arc<Self>, scope: &str, ticket: &[u8]) -> Result<()> {
        let (until, signature): (i64, Vec<u8>) = serde_json::from_slice(ticket)?;
        let message = format!("crab/actions/lease/v1/{scope}/{until}");
        let signature = Signature::from_slice(&signature).map_err(Error::sdk)?;
        self.key
            .verify_strict(message.as_bytes(), &signature)
            .map_err(Error::sdk)?;
        self.arm_until(scope, until, None).await
    }

    async fn arm_until(
        self: &Arc<Self>,
        scope: &str,
        until: i64,
        manifest: Option<String>,
    ) -> Result<()> {
        let now = Instant::now();
        let remaining = until.saturating_sub(unix_now_ms()?);
        if !(1..=super::repository::actions::reports::LEASE_MS).contains(&remaining) {
            return Err(Error::Expired);
        }
        let deadline = now + Duration::from_millis(remaining as u64);
        let rows = self.containers(scope, false).await?;
        let id = target(&rows, scope, &self.image, self.authority.class())?;
        let approval = rows[0]["Labels"]["cellule.user.approval"].as_str();
        let endpoints: Arc<[Endpoint]> = match &self.authority {
            Authority::Actions(directory) => {
                let approvals = directory.current();
                // A delayed ticket may reach a runner whose approval has expired.
                approval
                    .filter(|id| approvals.covers_ticket(id, until))
                    .and_then(|id| approvals.network(id))
                    .map(Arc::from)
                    .ok_or(Error::RequestConflict)?
            }
            Authority::Agent { digest, expires_ms }
                if approval == Some(digest) && until <= *expires_ms =>
            {
                Arc::from([])
            }
            _ => return Err(Error::AccessDenied),
        };
        let mut timers = self.timers.lock().await;
        if Instant::now() >= deadline {
            return Err(Error::Expired);
        }
        if let Some(timer) = timers.get_mut(scope) {
            if timer.id != id
                || timer.manifest != manifest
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
        // The workflow starts after the first lease, so its proxy must listen.
        let network = if endpoints.is_empty() {
            None
        } else {
            Some(network::relay(&self.docker, &id, endpoints).await?)
        };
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
                manifest,
                deadline,
                _network: network,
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

pub(super) async fn inspect(request: reqwest::RequestBuilder) -> Result<Value> {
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

/// The input and output of a command in a container.
pub(super) struct Exec {
    pub input: WriteHalf<reqwest::Upgraded>,
    // Docker names the stream and length of each piece of output before it.
    pub output:
        StreamReader<FramedRead<ReadHalf<reqwest::Upgraded>, LengthDelimitedCodec>, BytesMut>,
}

/// Runs a command in a container. It ends with its input or with its container.
pub(super) async fn attach(
    docker: &reqwest::Client,
    container: &str,
    user: &str,
    command: Value,
) -> Result<Exec> {
    let post = |path: String, body: Value| {
        docker
            .post(format!("http://localhost/{path}"))
            .header("Content-Type", "application/json")
            .body(body.to_string())
    };
    let options = json!({"AttachStdin":true,"AttachStdout":true,"User":user,"Cmd":command});
    let exec = inspect(post(format!("containers/{container}/exec"), options)).await?;
    let id = exec["Id"].as_str().ok_or(Error::Unavailable)?;
    let started = post(format!("exec/{id}/start"), json!({"Detach":false}))
        .header("Connection", "Upgrade")
        .header("Upgrade", "tcp")
        .send()
        .await
        .map_err(Error::sdk)?;
    let stream = started.upgrade().await.map_err(Error::sdk)?;
    let (output, input) = tokio::io::split(stream);
    let frames = LengthDelimitedCodec::builder()
        .length_field_offset(4)
        .length_field_length(4)
        .new_read(output);
    Ok(Exec {
        input,
        output: StreamReader::new(frames),
    })
}

fn target(rows: &Value, scope: &str, image: &str, class: &str) -> Result<String> {
    let Some([row]) = rows.as_array().map(Vec::as_slice) else {
        return Err(Error::RequestConflict);
    };
    if row["Labels"]["cellule.cell"] != scope
        || row["Labels"]["cellule.class"] != class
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
            // Only a refusal before entering the provider permits a retry.
            // A degraded host must still accept cancellation and destruction.
            if start && let Err(error) = self.check_start(&input["options"]["labels"]).await {
                tracing::warn!(%error, "Actions host unavailable before sandbox start");
                return Err(SandboxFailure {
                    kind: SandboxFailureKind::Capacity,
                }
                .into());
            }
            // The parent routes through Cellar so this runs on the child host.
            // Only the fixed writer carries what the executor signed for it.
            let cmd = &input["options"]["cmd"];
            let ticket = |name| {
                let slot = super::executor::slot(name);
                (operation == "container.exec_output" && cmd[5] == slot)
                    .then(|| STANDARD.decode(cmd[6].as_str().unwrap_or_default()))
                    .transpose()
            };
            let scope = context.identity().map(|identity| identity.scope.as_str());
            if matches!(self.authority, Authority::Agent { .. }) {
                if start && input["options"]["enable_internet"] != false {
                    return Err(Error::AccessDenied.into());
                }
                if operation == "container.exec_output" {
                    let scope = scope.ok_or(Error::AccessDenied)?;
                    let bytes = ticket("agent")?.ok_or(Error::AccessDenied)?;
                    let grant =
                        checkout::AgentGrant::verify(&bytes, scope, &self.key, unix_now_ms()?)?;
                    self.arm_until(scope, grant.until, Some(grant.manifest.clone()))
                        .await?;
                    if let Some((step, x, y)) = grant.click {
                        // Only a signed coordinate reaches the guest. Rebuild the
                        // fixed writer here so the caller cannot select an argv.
                        let slot = super::executor::slot(&format!("preview-{step}"));
                        let writer = "import os,sys; p=sys.argv[1]; t=p+'.'+str(os.getpid()); open(t,'x').write(sys.argv[2]); os.replace(t,p)";
                        let cmd = json!([
                            "/usr/bin/python3",
                            "-I",
                            "-S",
                            "-c",
                            writer,
                            slot,
                            json!([x, y]).to_string()
                        ]);
                        let request = json!({"options":{"cmd":cmd},"max_bytes":1024});
                        let output = self
                            .inner
                            .clone()
                            .execute(context, operation, request)
                            .await?;
                        if output["exit_code"] != 0 {
                            return Err(Error::Unavailable.into());
                        }
                        return Ok(json!({"exit_code":0,"source":Delivery::Ready}));
                    }
                    if self
                        .sources()
                        .get(scope)
                        .is_some_and(|work| matches!(work.peek(), Some(Some(Delivery::Ready))))
                    {
                        return Ok(json!({"exit_code":0,"source":Delivery::Ready}));
                    }
                    let server = self
                        .server
                        .get()
                        .and_then(Weak::upgrade)
                        .ok_or(Error::Unavailable)?;
                    let source = grant.source(&server).await?;
                    let delivery = self.source(scope, vec![source]).await?;
                    return Ok(json!({"exit_code":0,"source":delivery}));
                }
            }
            if let Some(ticket) = ticket("source")? {
                let scope = scope.ok_or(Error::RequestConflict)?;
                let sources = Source::verify(&ticket, scope, &self.key)?;
                let source = self.source(scope, sources).await?;
                return Ok(json!({"exit_code":0,"source":source}));
            }
            let ticket = ticket("lease")?;
            let arm = ticket.is_some();
            if let Some(ticket) = ticket {
                let scope = scope.ok_or(Error::RequestConflict)?;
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
                drop(self.sources().remove(&identity.scope));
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
