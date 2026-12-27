//! Live, disposable Linux node only. Built by qualify_cellar.py in Cellar's test harness.
use base64::{engine::general_purpose::STANDARD, Engine};
use cellule::sdk::{containers::*, *};
use cellule_container::ChildExecutor;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, future::Future, io::Write, path::Path, process::Command, sync::Arc, time::Duration};
use std::{
    net::{SocketAddr, TcpListener, TcpStream},
    sync::OnceLock,
};

mod actions {
    pub mod plan;
}

mod cleanup;
mod executor;
mod host;
#[path = "../../../cellule-javascript/tests/support/native.rs"]
mod native;
mod sandbox;
use cleanup::{docker, finish_test_host};
use host::start;

struct App(Arc<dyn SandboxExecutor>);

struct Parent {
    executor: String,
}

fn allocation_key(child: &SandboxAllocation) -> Value {
    json!([
        child.parent_incarnation,
        child.generation,
        child.execution_scope
    ])
}

// Both faults leave durable Starting intent after a real provider start.
// The owner-loss subprocess also needs an RPC timeout before exiting.
struct StartFault {
    provider: Arc<ChildExecutor>,
    stall: bool,
}

impl SandboxExecutor for StartFault {
    fn configuration_digest(&self) -> &str {
        self.provider.configuration_digest()
    }

    fn requires_native_capacity(&self) -> bool {
        self.provider.requires_native_capacity()
    }

    fn managed_executions(&self) -> bool {
        self.provider.managed_executions()
    }

    fn execute(
        self: Arc<Self>,
        context: Context,
        operation: String,
        input: Value,
    ) -> HandlerFuture<Value> {
        Box::pin(async move {
            if !self.stall {
                let start = operation == "container.start";
                let result = self
                    .provider
                    .clone()
                    .execute(context, operation, input)
                    .await?;
                if start {
                    return Err(SandboxFailure {
                        kind: SandboxFailureKind::Unknown,
                    }
                    .into());
                }
                return Ok(result);
            }
            assert_eq!(operation, "container.start");
            let scope = context.identity().unwrap().scope.clone();
            fs::File::create_new("entered")?.write_all(scope.as_bytes())?;
            self.provider
                .clone()
                .execute(context, operation, input)
                .await?;
            fs::File::create_new("started")?.write_all(scope.as_bytes())?;
            std::future::pending().await
        })
    }
}

impl Application for App {
    fn sandbox_executor(&self, class: &str) -> Option<Arc<dyn SandboxExecutor>> {
        (class == "Sandbox").then(|| self.0.clone())
    }

    fn supports_cell(&self, class: &str) -> bool {
        class == "Parent"
    }

    fn create_cell(
        &self,
        _: Context,
        identity: &CellIdentity,
    ) -> <HandlerFuture<Arc<dyn Cell>> as Future>::Output {
        assert_eq!(identity.class, "Parent");
        Ok(Arc::new(Parent {
            executor: self.0.configuration_digest().to_owned(),
        }))
    }

    fn invoke(self: Arc<Self>, ctx: Context, event: Invocation) -> HandlerFuture<Output> {
        Box::pin(async move {
            let Invocation::Fetch(request) = event else {
                return Ok(Output::Done);
            };
            // A second parent exercises host-wide admission while the first
            // still holds both of its own execution permits.
            let owner = if request.url.split('/').nth(3) == Some("spool-next") {
                "competitor"
            } else {
                "probe"
            };
            let parent = ctx.namespace("PARENTS")?.get_by_name(owner);
            Ok(Output::Http(parent.fetch(&ctx, request).await?))
        })
    }
}

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

// Only a test-owned listener on this child's internal bridge is a valid destination.
static ENDPOINT: OnceLock<SocketAddr> = OnceLock::new();

const NODE: &str = r#"
set -eu
echo started >&2
exec /usr/bin/env -i PATH=/probe/runtime/bin:/usr/bin:/bin HOME=/tmp/job TMPDIR=/tmp/job \
    npm_config_offline=true /engine.test -test.v -test.timeout=90s -test.run "^TestNodeWorkflow$/^${1}$"
"#;

// Finite loads, including if the observer disappears. Keep the buffers live
// until cancellation or the allocation that crosses the basic profile limit.
const PRESSURE: &str = r#"
exec /probe/runtime/bin/node -e '
const pages = [];
for (let n = 0; n < 12; ++n) {
    require("node:child_process").spawn("/bin/sleep", ["60"], {stdio:"ignore"});
}
for (let n = 0; n < 144; ++n) pages.push(Buffer.alloc(4 * 1024 * 1024, 7));
console.log("loaded");
setTimeout(() => {
    if (process.argv[1] === "oom") {
        for (let n = 0; n < 160; ++n) pages.push(Buffer.alloc(4 * 1024 * 1024, 7));
        console.log("over-limit");
    }
    console.log(pages.length);
}, 8000);
' "$1"
"#;

// One bounded parent and short-lived leaves. Release the leaves before
// requesting cancellation so the runtime has room for control operations.
const TASK_LIMIT: &str = r#"
exec /probe/runtime/bin/node -e '
const children = [];
const spawn = require("node:child_process").spawn;
// The paced case lets startup threads settle. The burst yields only
// after the first refusal so its asynchronous error can reach the parent.
async function load() {
    if (process.argv[1] === "guarded") {
        const limits = require("node:fs").readFileSync("/proc/self/limits", "utf8");
        require("node:assert").match(limits, /^Max processes\s+400\s+400\s+processes/m);
    }
    let refused;
    try {
        for (let i = 0; i < 1024; ++i) {
            const child = spawn("/bin/sleep", ["60"], {stdio:"ignore"});
            child.on("error", error => { refused = error.code; });
            if (child.pid) children.push(child);
            if (process.argv[1] === "tasks") {
                await new Promise(resolve => setTimeout(resolve, 5));
            } else if (!child.pid) {
                await new Promise(resolve => setImmediate(resolve));
            }
            if (!child.pid || refused) break;
        }
    } catch (error) {
        refused = error.code;
    }
    for (const child of children) child.kill();
    console.log(children.length, refused);
    setTimeout(() => process.exit(1), 30000);
}
load();
' "$1"
"#;

const WORKFLOW: &str = r#"
set -eu
echo started >&2
test "$(id -u)" = 65534
test ! -S /var/run/docker.sock
test "$(stat -c %d /)" = "$(stat -c %d /tmp)"
test "$(df -B1 --output=size /tmp | tail -1)" -eq 134217728
if dd if=/dev/zero of=/tmp/job/limit bs=1M count=129 2>/dev/null; then exit 21; fi
test "$(stat -c %s /tmp/job/limit)" -gt 0
test "$(df -B1 --output=avail /tmp | tail -1)" -eq 0
rm /tmp/job/limit
rc=0
timeout 2 bash -c 'echo fixture > "/dev/tcp/$1/$2"' probe "$1" "$2" 2>/dev/null || rc=$?
test "$rc" = 1 || test "$rc" = 124
echo profile-ok
sleep 12
exec /usr/bin/env -i PATH=/usr/bin:/bin HOME=/tmp TMPDIR=/tmp /engine.test -test.v -test.run '^TestAssignedJob$/^bundled$'
"#;

impl Cell for Parent {
    fn invoke(self: Arc<Self>, ctx: Context, event: Invocation) -> HandlerFuture<Output> {
        Box::pin(async move {
            if let Invocation::Alarm { scheduled_ms } = event {
                // The fixture has one timed job. A delayed wake must never
                // stop another generation that reused its allocation name.
                let storage = ctx.storage()?;
                let deadline = storage.get_json("deadline")?.unwrap();
                let catalog = SandboxCatalog::open(&ctx)?;
                let name = deadline["name"].as_str().unwrap();
                let child = catalog.get(&ctx, name)?.unwrap();
                if child.state != SandboxAllocationState::Ready
                    || deadline["scope"] != child.execution_scope
                    || scheduled_ms < deadline["at"].as_i64().unwrap()
                    || storage
                        .get_json(&format!("result/{}", child.execution_scope))?
                        .is_some()
                {
                    return Ok(Output::Done);
                }
                let permits = storage.get_json("permits")?.unwrap();
                assert_eq!(permits[name]["executor"], self.executor);
                assert_eq!(permits[name]["target"], allocation_key(&child));
                if name == "lease" {
                    let manifest = permits[name]["manifest"].as_str().unwrap();
                    assert_eq!(deadline["input"], executor::execution(manifest));
                    let deleted = executor::retire(&ctx, child, manifest).await?.unwrap();
                    assert_eq!(deleted.state, SandboxAllocationState::Deleted);
                    return Ok(Output::Done);
                }
                let input = deadline["input"].clone();
                let state = catalog
                    .execute_child(&ctx, &child, "container.execution.observe", input.clone())
                    .await?;
                let key = format!("expired/{}", child.execution_scope);
                if storage.get_json(&key)?.is_none() {
                    if state["state"] != "running" || state["cancel_requested"] == true {
                        return Ok(Output::Done);
                    }
                    // Commit the reason before signalling. On a lost reply
                    // retry the same managed cancellation, never resubmit.
                    storage.put_json(&key, &json!(scheduled_ms))?;
                }
                storage.sync().await?;
                let stopped = catalog
                    .execute_child(&ctx, &child, "container.execution.cancel", input)
                    .await?;
                if fs::read_to_string("fault").is_ok_and(|s| s == "timeout") {
                    // Lose the alarm reply before the parent can seal a result.
                    // The saved expiry reason must distinguish this from a writer stop.
                    exit_owner(&stopped);
                }
                return Ok(Output::Done);
            }
            let Invocation::Fetch(request) = event else {
                return Ok(Output::Done);
            };
            let mut parts = request.url.split('/').skip(3);
            let name = parts.next().unwrap();
            let action = parts.next().unwrap();
            if action == "owner" {
                return Ok(Output::Http(
                    http::Response::from_json(&json!(ctx.var("DOMAIN_MARKER").unwrap()))?
                        .into_http(&ctx)?,
                ));
            }
            if matches!(name, "workspace" | "partition") {
                let storage = ctx.storage()?;
                let catalog = SandboxCatalog::open(&ctx)?;
                let step = json!({"id":"record","env":{"TARGET":"bin"},"run":
                    "printf locked > Cargo.lock\necho target=$TARGET >> \"$GITHUB_OUTPUT\"\necho VALUE=ok >> \"$GITHUB_ENV\""});
                let runner = json!({"os":"Linux","arch":"ARM64","environment":"self-hosted"});
                let step = if name == "partition" {
                    json!({"step":{"run":"touch /tmp/job/started; (sleep 7; touch /tmp/job/escaped) & wait"},"count":1})
                } else {
                    json!({"step":step,"id":"record","count":2})
                };
                let template = executor::command(step.clone(), runner.clone(), 0);
                let manifest = digest(&serde_json::to_vec(&template)?);
                let result = match action {
                    "lose" => {
                        let error = executor::open(&ctx, name, &digest(b"approval"), sandbox::BINDING, None)
                            .await
                            .unwrap_err();
                        assert_eq!(
                            error.downcast_ref::<SandboxFailure>().unwrap().kind,
                            SandboxFailureKind::Unknown
                        );
                        let child = catalog.get(&ctx, name)?.unwrap();
                        assert_eq!(child.state, SandboxAllocationState::Reserved);
                        assert!(storage
                            .transaction_sync(|tx| executor::take_capacity_retry(tx, name))?
                            .is_none());
                        serde_json::to_value(child)?
                    }
                    "open" | "recover" => {
                        let now =
                            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
                        storage
                            .put_json("until", &json!(i64::try_from(now.as_millis())? + 60_000))?;
                        storage.sync().await?;
                        let child = executor::open(&ctx, name, &digest(b"approval"), sandbox::BINDING, None).await?;
                        let child = if action == "recover" {
                            let mut stale = child.clone();
                            stale.execution_scope.push('0');
                            assert!(executor::reconcile_open(&ctx, stale, sandbox::BINDING).await?.is_none());
                            let ready = executor::reconcile_open(&ctx, child.clone(), sandbox::BINDING)
                                .await?
                                .unwrap();
                            assert_eq!(
                                executor::reconcile_open(&ctx, child, sandbox::BINDING).await?,
                                Some(ready.clone())
                            );
                            ready
                        } else {
                            child
                        };
                        assert_eq!(child.state, SandboxAllocationState::Ready);
                        assert_eq!(
                            executor::open(&ctx, name, &digest(b"approval"), sandbox::BINDING, None).await?,
                            child
                        );
                        if action == "recover" {
                            serde_json::to_value(child)?
                        } else {
                            json!(true)
                        }
                    }
                    "submit" if name == "partition" => {
                        let child = catalog.get(&ctx, name)?.unwrap();
                        let now =
                            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
                        let cmd = executor::command(
                            step,
                            runner,
                            i64::try_from(now.as_millis())? + 10_000,
                        );
                        let launch = executor::Launch::Prepare;
                        let turn =
                            executor::advance(&ctx, child, &manifest, launch, cmd, Value::Null)
                                .await?;
                        assert!(matches!(turn, executor::Turn::Wait));
                        json!(true)
                    }
                    "observe" if name == "partition" => {
                        let child = catalog.get(&ctx, name)?.unwrap();
                        catalog
                            .execute_child(
                                &ctx,
                                &child,
                                "container.execution.observe",
                                executor::execution(&manifest),
                            )
                            .await?
                    }
                    "advance" if name == "workspace" => {
                        let child = catalog.get(&ctx, name)?.unwrap();
                        let until = storage.get_json("until")?.unwrap().as_i64().unwrap();
                        let cmd = executor::command(step, runner, until);
                        let launch = executor::launch(&ctx, &child)?;
                        let turn = executor::advance(
                            &ctx,
                            child.clone(),
                            &manifest,
                            launch,
                            cmd,
                            Value::Null,
                        )
                        .await?;
                        match turn {
                            executor::Turn::Page(progress) if progress.index == 0 => {
                                assert_eq!(launch, executor::Launch::Observe);
                                assert!(progress.remainder.is_none());
                                assert_eq!(progress.observation["env"]["VALUE"], "ok");
                                executor::resume(&ctx, child, 0, json!({"count":2,"step":{"run":"test -s Cargo.lock && touch next"}})).await?;
                                Value::Null
                            }
                            executor::Turn::Page(progress) if progress.exit == Some(0) => {
                                progress.observation
                            }
                            _ => Value::Null,
                        }
                    }
                    "retire" => {
                        let child = catalog.get(&ctx, name)?.unwrap();
                        json!(executor::retire(&ctx, child, &manifest).await?.is_some())
                    }
                    _ => return Ok(Output::Done),
                };
                return Ok(Output::Http(
                    http::Response::from_json(&result)?.into_http(&ctx)?,
                ));
            }
            // Only fixed fixtures can run. The live test never accepts a caller's command.
            let script = match name {
                "workflow" => WORKFLOW,
                "exited" => "echo finished; sleep 3; exit 0",
                "failure" | "sealed" | "retired" => "echo started; sleep 3; exit 23",
                "node" | "broken" => NODE,
                "pressure" | "oom" => PRESSURE,
                "tasks" | "burst" | "guarded" => TASK_LIMIT,
                "lease" | "cancel" => "sleep 120 & echo child-started; wait",
                "timeout" => "sleep 120",
                "lost" => "echo unread; sleep 120",
                "spool-out" => "head -c 6291456 /dev/zero",
                "spool-err" => "head -c 6291456 /dev/zero >&2",
                "spool-next" => "echo reused",
                "overflow" => "head -c 9437184 /dev/zero; sleep 120",
                _ => return Ok(Output::Done),
            };
            let command = if name == "workflow" && action != "open" {
                let address = ENDPOINT.get().unwrap();
                json!([
                    "/bin/sh",
                    "-c",
                    script,
                    "probe",
                    address.ip().to_string(),
                    address.port().to_string()
                ])
            } else if name == "guarded" {
                executor::job_command(&["/bin/sh", "-c", script, "probe", "guarded"])
            } else if matches!(
                name,
                "node" | "broken" | "pressure" | "oom" | "tasks" | "burst"
            ) {
                let case = match name {
                    "node" => "branch_moved",
                    "broken" => "broken_test",
                    _ => name,
                };
                json!(["/bin/sh", "-c", script, "probe", case])
            } else {
                json!(["/bin/sh", "-c", script])
            };
            let manifest = digest(&serde_json::to_vec(&command)?);
            let catalog = SandboxCatalog::open(&ctx)?;
            let storage = ctx.storage()?;
            let child = if matches!(action, "open" | "interrupt" | "deadline") {
                // The fixed fixture assigns one name per job. Charge the executor
                // before crossing the start gate, including a lost allocation reply.
                let retry = storage.transaction_sync(|tx| {
                    let mut permits = tx.get_json("permits")?.unwrap_or_else(|| json!({}));
                    if permits[name].is_null() {
                        assert!(permits.as_object().unwrap().len() < 2);
                        permits[name] = json!({"executor":self.executor});
                        tx.put_json("permits", &permits)?;
                    } else {
                        assert_eq!(permits[name]["executor"], self.executor);
                    }
                    executor::take_capacity_retry(tx, name)
                })?;
                storage.sync().await?;
                if let Some(reserved) = &retry {
                    assert_eq!(catalog.get(&ctx, name)?.as_ref(), Some(reserved));
                    assert!(storage
                        .transaction_sync(|tx| executor::take_capacity_retry(tx, name))?
                        .is_none());
                }
                let result = executor::open(&ctx, name, &digest(b"approval"), sandbox::BINDING, retry.clone()).await;
                if action == "open"
                    && result.as_ref().is_err_and(|error| {
                        error
                            .downcast_ref::<SandboxFailure>()
                            .is_some_and(|failure| failure.kind == SandboxFailureKind::Capacity)
                    })
                {
                    // Keep the charge across placement retries. A replacement
                    // generation must never inherit the refusal.
                    let reserved = catalog.get(&ctx, name)?.unwrap();
                    assert_eq!(reserved.state, SandboxAllocationState::Reserved);
                    assert_eq!(reserved.generation, 1);
                    let permits = storage.get_json("permits")?.unwrap();
                    assert_eq!(permits[name]["executor"], self.executor);
                    assert!(permits[name]["target"].is_null());
                    storage.sync().await?;
                    return Ok(Output::Http(
                        http::Response::from_json(&SandboxFailureKind::Capacity)?
                            .into_http(&ctx)?,
                    ));
                }
                if action == "deadline" {
                    let error = result.unwrap_err();
                    let delivery = error.downcast_ref::<event_stream::DeliveryError>();
                    assert!(
                        matches!(delivery, Some(e) if e.code == event_stream::ErrorCode::Ambiguous),
                        "{error:#}"
                    );
                    let reserved = catalog.get(&ctx, name)?.unwrap();
                    assert_eq!(reserved.state, SandboxAllocationState::Reserved);
                    // Snapshot the boundary before exiting. A late provider
                    // completion cannot turn an earlier timeout into proof.
                    let mut observed = serde_json::to_value(&reserved)?;
                    for marker in ["entered", "started"] {
                        observed[marker] = json!(fs::read_to_string(marker)
                            .is_ok_and(|scope| scope == reserved.execution_scope));
                    }
                    exit_owner(&observed);
                }
                let allocation = result?;
                if let Some(reserved) = retry {
                    assert!(executor::same_child(reserved, &allocation));
                    assert_eq!(allocation.state, SandboxAllocationState::Ready);
                    println!("placement retry recovered original reservation");
                }
                if action == "interrupt" {
                    // Exit before replying. The observer's file is never used for recovery.
                    assert_eq!(fs::read_to_string("fault")?, "open");
                    exit_owner(&serde_json::to_value(&allocation)?);
                }
                allocation
            } else {
                catalog.get(&ctx, name)?.unwrap()
            };
            // Observe without repairing the binding or releasing a charge.
            // This read must also succeed while the execution host is down.
            if action == "charged" {
                let permits = storage.get_json("permits")?.unwrap();
                let held = permits.as_object().unwrap().get(name);
                if let Some(permit) = held {
                    assert_eq!(permit["executor"], self.executor);
                    assert_eq!(permit["manifest"], manifest);
                    assert_eq!(permit["target"], allocation_key(&child));
                }
                let charged = held.is_some();
                return Ok(Output::Http(
                    http::Response::from_json(&charged)?.into_http(&ctx)?,
                ));
            }
            if child.state != SandboxAllocationState::Deleted {
                // Recover a missing start reply only from the original named
                // catalog entry. A retry cannot change executor or command.
                let changed = storage.transaction_sync(|tx| {
                    let mut permits = tx.get_json("permits")?.unwrap();
                    let held = &mut permits[name];
                    assert_eq!(held["executor"], self.executor);
                    let mut changed = false;
                    if held["target"].is_null() {
                        held["target"] = allocation_key(&child);
                        changed = true;
                    }
                    assert_eq!(held["target"], allocation_key(&child));
                    if action == "submit" {
                        if held["manifest"].is_null() {
                            held["manifest"] = json!(manifest);
                            changed = true;
                        }
                        assert_eq!(held["manifest"], manifest);
                    }
                    if changed {
                        tx.put_json("permits", &permits)?;
                    }
                    Ok(changed)
                })?;
                if changed {
                    storage.sync().await?;
                }
            }
            if action == "partition" {
                // Exercise real teardown while both peers still have storage.
                // No reply from the runner can authorize freeing its slot.
                let error = executor::retire(&ctx, child.clone(), &manifest)
                    .await
                    .unwrap_err();
                let delivery = error.downcast_ref::<event_stream::DeliveryError>();
                assert!(
                    matches!(
                        delivery.map(|e| e.code),
                        Some(
                            event_stream::ErrorCode::Unavailable
                                | event_stream::ErrorCode::Ambiguous
                        )
                    ),
                    "{error:#}"
                );
                let pending = catalog.get(&ctx, name)?.unwrap();
                assert_eq!(pending.state, SandboxAllocationState::Deleting);
                assert!(executor::same_child(child, &pending));
                return Ok(Output::Http(
                    http::Response::from_json(&pending)?.into_http(&ctx)?,
                ));
            }
            let child = if action == "retire" {
                // Crash at the transition only. A new owner replaying a
                // tombstone must reach permit reconciliation below.
                let deleting = child.state != SandboxAllocationState::Deleted;
                let retired = executor::retire(&ctx, child, &manifest).await?.unwrap();
                if name == "retired" && deleting {
                    assert_eq!(retired.state, SandboxAllocationState::Deleted);
                    assert_eq!(fs::read_to_string("fault")?, name);
                    // A failed probe also retires its child. Only inject the
                    // lost acknowledgement once the result has been sealed.
                    if let Some(receipt) =
                        storage.get_json(&format!("result/{}", retired.execution_scope))?
                    {
                        exit_owner(&receipt);
                    }
                }
                retired
            } else {
                child
            };
            // A crash can separate the durable tombstone from permit release.
            // Reconcile it before serving even the first result after restart.
            if child.state == SandboxAllocationState::Deleted {
                let released = storage.transaction_sync(|tx| {
                    let mut permits = tx.get_json("permits")?.unwrap();
                    let Some(held) = permits.as_object_mut().unwrap().remove(name) else {
                        return Ok(false);
                    };
                    assert_eq!(held["executor"], self.executor);
                    assert_eq!(held["target"], allocation_key(&child));
                    tx.put_json("permits", &permits)?;
                    Ok(true)
                })?;
                if released {
                    storage.sync().await?;
                }
            }
            let result = if action == "result" {
                // Only the catalog tombstone for the sealed generation releases
                // the outcome. A new allocation cannot inherit a prior result.
                if child.state == SandboxAllocationState::Deleted {
                    assert!(storage.get_json("permits")?.unwrap()[name].is_null());
                    if name == "timeout" {
                        assert!(ctx.storage()?.get_alarm()?.is_none());
                    }
                    ctx.storage()?
                        .get_json(&format!("result/{}", child.execution_scope))?
                        .unwrap_or(Value::Null)
                } else {
                    Value::Null
                }
            } else if action == "stale" {
                let mut wrong = child.clone();
                wrong.generation += 1;
                assert!(executor::retire(&ctx, wrong, &manifest).await?.is_none());
                assert_eq!(catalog.get(&ctx, name)?.unwrap(), child);
                json!(true)
            } else if action == "allocation" {
                serde_json::to_value(&child)?
            } else if action == "inspect" {
                let observed = catalog.inspect_child(&ctx, &child).await?;
                if child.state == SandboxAllocationState::Reserved
                    && observed["provider"]["state"] == "stopped"
                {
                    assert!(executor::reconcile_open(&ctx, child.clone(), sandbox::BINDING)
                        .await?
                        .is_none());
                    assert_eq!(catalog.get(&ctx, name)?.unwrap(), child);
                }
                observed
            } else if action == "retire" {
                json!(child.state == SandboxAllocationState::Deleted)
            } else {
                let mut input = executor::execution(&manifest);
                let operation = match action {
                    "open" => {
                        input = json!({});
                        "container.capabilities"
                    }
                    "submit" if name == "spool-next" => {
                        // Only the first alarm has the staged command. On subsequent
                        // turns the executor must use its saved, refused submission.
                        let launch = executor::launch(&ctx, &child)?;
                        let cmd = match launch {
                            executor::Launch::Prepare => command,
                            executor::Launch::Retry => Value::Null,
                            executor::Launch::Observe => panic!("unexpected resubmission"),
                        };
                        assert!(matches!(
                            executor::advance(
                                &ctx,
                                child.clone(),
                                &manifest,
                                launch,
                                cmd,
                                Value::Null
                            )
                            .await?,
                            executor::Turn::Wait
                        ));
                        if executor::launch(&ctx, &child)? == executor::Launch::Retry {
                            // Simulate an observer that yielded before the refusal.
                            assert!(matches!(
                                executor::advance(
                                    &ctx,
                                    child.clone(),
                                    &manifest,
                                    executor::Launch::Observe,
                                    Value::Null,
                                    Value::Null,
                                )
                                .await?,
                                executor::Turn::Wait
                            ));
                            assert_eq!(executor::launch(&ctx, &child)?, executor::Launch::Retry);
                            return Ok(Output::Http(
                                http::Response::from_json(&SandboxFailureKind::Capacity)?
                                    .into_http(&ctx)?,
                            ));
                        }
                        "container.execution.observe"
                    }
                    "submit" => {
                        if matches!(name, "timeout" | "lease") {
                            let storage = ctx.storage()?;
                            // Never commit a deadline without its wake, or
                            // extend it on an identical submit retry.
                            storage.transaction_sync(|tx| {
                                if tx
                                    .get_json("deadline")?
                                    .is_some_and(|d| d["scope"] == child.execution_scope)
                                {
                                    return Ok(());
                                }
                                let now = std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)?;
                                let at = i64::try_from(now.as_millis())? + 2_000;
                                tx.put_json(
                                    "deadline",
                                    &json!({"name":name,"at":at,"scope":child.execution_scope,"input":input}),
                                )?;
                                tx.set_alarm(at)
                            })?;
                            storage.sync().await?;
                        }
                        input["cmd"] = command;
                        "container.execution.submit"
                    }
                    "read" => {
                        input["cursor"] = json!(parts.next().unwrap().parse::<u64>()?);
                        "container.execution.read"
                    }
                    "ack" => {
                        input["sequence"] = json!(parts.next().unwrap().parse::<u64>()?);
                        input["chunk_digest"] = json!(parts.next().unwrap());
                        input["commit_digest"] = json!(parts.next().unwrap());
                        "container.execution.ack"
                    }
                    "cancel" => "container.execution.cancel",
                    "observe" | "seal" => "container.execution.observe",
                    _ => return Ok(Output::Done),
                };
                let observed = catalog
                    .execute_child(&ctx, &child, operation, input)
                    .await?;
                if name == "cancel"
                    && action == "cancel"
                    && fs::read_to_string("fault").is_ok_and(|s| s == "cancel")
                {
                    // The managed stop returned, but the caller will never see
                    // the reply. No parent receipt has been written yet.
                    exit_owner(&observed);
                }
                if action == "seal" {
                    // Derive the outcome from the managed execution, never stdout
                    // or a caller-supplied exit code. Persist before retirement.
                    let outcome = match (observed["state"].as_str(), observed["exit_code"].as_i64())
                    {
                        _ if observed["cancel_requested"] == true => {
                            let expired = ctx
                                .storage()?
                                .get_json(&format!("expired/{}", child.execution_scope))?;
                            Some(if expired.is_some() {
                                "timed_out"
                            } else {
                                "cancelled"
                            })
                        }
                        // Unknown also describes a never-submitted command.
                        // Only a known target with confirmed provider loss can
                        // close with a gap. Preserve both unmodified cursors.
                        (Some("unknown"), _) if observed["target"].is_object() => {
                            let inspection = catalog.inspect_child(&ctx, &child).await?;
                            (inspection["provider"]["state"] == "stopped")
                                .then_some("infrastructure_failure")
                        }
                        (Some("terminated"), Some(0)) => Some("success"),
                        (Some("terminated"), Some(_)) => Some("failure"),
                        _ => None,
                    };
                    let drained = observed["cursor"] == observed["position"];
                    if let Some(outcome) =
                        outcome.filter(|&value| drained || value == "infrastructure_failure")
                    {
                        let storage = ctx.storage()?;
                        let key = format!("result/{}", child.execution_scope);
                        if storage.get_json(&key)?.is_none() {
                            let receipt = json!({
                                "outcome": outcome,
                                "logs_complete": drained && observed["state"] == "terminated",
                                "execution": observed,
                            });
                            // A lost alarm reply can leave a retry armed. Close
                            // the deadline with its receipt, before retirement.
                            storage.transaction_sync(|tx| {
                                if name == "timeout"
                                    && tx
                                        .get_json("deadline")?
                                        .is_some_and(|d| d["scope"] == child.execution_scope)
                                {
                                    tx.delete_alarm()?;
                                }
                                tx.put_json(&key, &receipt)
                            })?;
                            storage.sync().await?;
                            if name == "sealed" {
                                // Lose the reply after the checkpoint, before even
                                // requesting retirement of this generation.
                                assert_eq!(fs::read_to_string("fault")?, "sealed");
                                exit_owner(&receipt);
                            }
                        }
                        json!(true)
                    } else {
                        json!(false)
                    }
                } else {
                    observed
                }
            };
            Ok(Output::Http(
                http::Response::from_json(&result)?.into_http(&ctx)?,
            ))
        })
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Allocation {
    group: std::path::PathBuf,
    host: String,
}

fn profile(id: &str, image: &str) -> Allocation {
    check_profile(id, image, "basic")
}

fn check_profile(id: &str, image: &str, instance: &str) -> Allocation {
    let data: Vec<Value> = serde_json::from_str(&docker(&["container", "inspect", id])).unwrap();
    let container = &data[0];
    assert_eq!(container["Id"], id);
    assert_eq!(container["Image"], image);
    assert_eq!(container["Config"]["User"], "65534:65534");
    host::check_environment(&container["Config"]["Env"]);
    let host = &container["HostConfig"];
    assert_eq!(host["Runtime"], "runsc");
    assert_eq!(host["CapDrop"], json!(["ALL"]));
    assert_eq!(host["SecurityOpt"], json!(["no-new-privileges"]));
    assert_eq!(host["Privileged"], false);
    for mount in container["Mounts"].as_array().unwrap() {
        assert_eq!(mount["Destination"], "/etc/resolv.conf");
        assert_eq!(mount["RW"], false);
    }
    let network = host["NetworkMode"].as_str().unwrap();
    assert_eq!(
        docker(&["network", "inspect", "--format", "{{.Internal}}", network]),
        "true"
    );
    let pid = container["State"]["Pid"].as_u64().unwrap();
    let group = fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap();
    let path = group.trim().strip_prefix("0::/").unwrap();
    assert!(path.contains(id), "unexpected cgroup {path}");
    let dir = Path::new("/sys/fs/cgroup").join(path);
    let limit = |file: &str| {
        fs::read_to_string(dir.join(file))
            .unwrap()
            .trim()
            .to_owned()
    };
    let cpu = limit("cpu.max");
    let memory = limit("memory.max");
    let pids = limit("pids.max");
    println!("{id} runsc internal={network} cpu={cpu} memory={memory} pids={pids}");
    let (quota, period) = cpu.split_once(' ').unwrap();
    let quota = quota.parse::<u64>().unwrap();
    let period = period.parse::<u64>().unwrap();
    match instance {
        "basic" => {
            assert_eq!(quota * 4, period);
            assert_eq!(memory, "1073741824");
        }
        "memory-4" => {
            assert_eq!(quota, period * 4);
            assert_eq!(memory, "21474836480");
        }
        _ => panic!("unexpected instance {instance}"),
    }
    assert_eq!(pids, "1024");
    Allocation {
        group: dir,
        host: container["Config"]["Labels"]["cellule.host"]
            .as_str()
            .unwrap()
            .to_owned(),
    }
}

async fn call(client: &reqwest::Client, address: &str, name: &str, action: &str) -> Value {
    let url = format!("{address}/{name}/{action}");
    let send = async || {
        let response = client.get(&url).send().await?;
        let status = response.status();
        let bytes = response.bytes().await?;
        assert!(
            status.is_success(),
            "{name}/{action}: {status} {}",
            String::from_utf8_lossy(&bytes)
        );
        Ok::<_, reqwest::Error>(bytes)
    };
    // The sink serializes receipts. Until the next frame the exact latest
    // ack is replayable, as are observations and reads at the same cursor.
    let bytes = match send().await {
        Err(error) if matches!(action.split('/').next(), Some("ack" | "read" | "observe")) => {
            eprintln!("{name}/{action} lost reply ({error}), repeating once");
            send().await.unwrap()
        }
        result => result.unwrap(),
    };
    serde_json::from_slice(&bytes).unwrap()
}

fn bridge_listener(id: &str) -> TcpListener {
    let network = docker(&["inspect", "--format", "{{.HostConfig.NetworkMode}}", id]);
    let gateway = docker(&[
        "network",
        "inspect",
        "--format",
        "{{(index .IPAM.Config 0).Gateway}}",
        &network,
    ]);
    let listener = TcpListener::bind((gateway.as_str(), 0)).unwrap();
    let endpoint = listener.local_addr().unwrap();
    let control = TcpStream::connect_timeout(&endpoint, Duration::from_secs(2)).unwrap();
    assert_eq!(listener.accept().unwrap().1, control.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    ENDPOINT.set(endpoint).unwrap();
    listener
}

async fn admit(client: &reqwest::Client, address: &str, name: &str) {
    // Peer samples can lag retirement. Only typed pre-submission capacity
    // refusal allows another start for the same name. A lost reply fails the run.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let caps = call(client, address, name, "open").await;
        if caps != json!(SandboxFailureKind::Capacity) {
            assert!(caps["operations"]
                .as_array()
                .unwrap()
                .contains(&json!("container.execution.submit")));
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{name} blocked on capacity"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

// Only synthetic fixture output enters this immutable test sink. Sync
// the frame and its directory entry before allowing Cellar to evict it.
fn commit_frame(logs: &Path, name: &str, sequence: u64, page: &Value) -> (Vec<u8>, String) {
    assert_eq!(page["sequence"], sequence);
    let raw = STANDARD.decode(page["data"].as_str().unwrap()).unwrap();
    let chunk = digest(&raw);
    assert_eq!(page["chunk_digest"], chunk);
    let bytes = serde_json::to_vec(page).unwrap();
    let mut entry = fs::File::create_new(logs.join(format!("{name}-{sequence}"))).unwrap();
    entry.write_all(&bytes).unwrap();
    entry.sync_all().unwrap();
    fs::File::open(logs).unwrap().sync_all().unwrap();
    let ack = format!("ack/{sequence}/{chunk}/{}", digest(&bytes));
    (raw, ack)
}

const SETTLE_BUDGET: Duration = Duration::from_secs(80);

async fn exercise(
    client: &reqwest::Client,
    address: &str,
    name: &str,
    image: &str,
    instance: &str,
    logs: &Path,
    budget: Duration,
) -> Result<Option<Value>, (String, &'static str)> {
    let request = async |action: &str| call(client, address, name, action).await;
    admit(client, address, name).await;
    // Check the actual child before any workflow code runs, including jobs
    // whose collector may stop the sandbox before the first observation.
    let only = jobs(image);
    assert_eq!(only.len(), 64);
    let allocation = check_profile(&only, image, instance);
    if matches!(name, "cancel" | "timeout" | "retired") {
        // After the stop there is no PID to locate the original cgroup.
        // Save the observer's cleanup evidence before arming the alarm.
        fs::write(
            logs.join(format!("{name}-profile")),
            serde_json::to_vec(&allocation).unwrap(),
        )
        .unwrap();
    }
    let usage = |file: &str| {
        fs::read_to_string(allocation.group.join(file))
            .unwrap()
            .trim()
            .parse::<u64>()
            .unwrap()
    };
    let idle_tasks = usage("pids.current");
    let refusals = || {
        fs::read_to_string(allocation.group.join("pids.events"))
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix("max "))
            .unwrap()
            .parse::<u64>()
            .unwrap()
    };
    let initial_refusals = matches!(name, "tasks" | "burst" | "guarded").then(refusals);
    let listener = if name == "workflow" {
        assert_eq!(
            call(client, address, "cancel", "open").await,
            json!(SandboxFailureKind::Capacity)
        );
        assert_eq!(jobs(image), only);
        println!("host memory limit refused the second allocation");
        Some(bridge_listener(&only))
    } else {
        None
    };
    let first = request("submit").await;
    let target = &first["target"];
    let id = target["container_id"].as_str().unwrap();
    assert_eq!(id, only);
    assert_eq!(request("submit").await["target"], *target);
    let mut cursor = 0;
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut live = false;
    let mut loaded = false;

    let retire = async || {
        assert_eq!(request("retire").await, true);
        assert_absent(id);
        assert!(
            !allocation.group.try_exists().unwrap(),
            "{name} retained its cgroup"
        );
    };
    let deadline = std::time::Instant::now() + budget;
    loop {
        if std::time::Instant::now() >= deadline {
            // Preserve the failure, but leave teardown to the owner of the
            // exact allocation before the test loses its Cellar state.
            eprintln!("{name} did not settle target={id} acknowledged={cursor}");
            retire().await;
            return Err((allocation.host, "did not settle"));
        }
        if name == "timeout" {
            // Disconnect the client. Only the Parent alarm can stop this
            // quiet command. Check Docker before any further Cell request.
            let until = std::time::Instant::now() + Duration::from_secs(15);
            while !docker(&["ps", "--quiet", "--filter", &format!("id={id}")]).is_empty() {
                if std::time::Instant::now() >= until {
                    retire().await;
                    return Err((allocation.host, "alarm did not stop the job"));
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        }
        let status = request("observe").await;
        assert_eq!(status["target"], *target);
        if name == "timeout" {
            assert_eq!(status["position"], 0);
            assert_eq!(status["cancel_requested"], true);
            break;
        } else if name == "overflow" {
            // No reader relieves backpressure. A 9 MiB write exceeds the 8 MiB spool.
            if status["state"] == "unknown" {
                assert!(status["position"].as_u64().unwrap() > 0);
                assert!(status["exit_code"].is_null());
                break;
            }
        } else if status["position"].as_u64().unwrap() > cursor {
            if name == "workflow" && cursor == 0 {
                assert_eq!(request("seal").await, false);
            }
            let page = request(&format!("read/{cursor}")).await;
            cursor += 1;
            let (raw, ack) = commit_frame(logs, name, cursor, &page);
            match page["channel"].as_str().unwrap() {
                "stdout" => stdout.extend_from_slice(&raw),
                "stderr" => stderr.extend_from_slice(&raw),
                other => panic!("unexpected stream {other}"),
            }
            let receipt = request(&ack).await;
            assert_eq!(receipt["sequence"], cursor);
            if cursor == 1 {
                assert_eq!(receipt, request(&ack).await);
                let observed = request("observe").await;
                live = observed["state"] == "running";
                if !live {
                    // A runtime exit under pressure must fail qualification, but
                    // the allocation and temporary bridges still need an owner.
                    eprintln!(
                        "{name} premature exit target={id} state={} exec_exit={}",
                        observed["state"], observed["exit_code"]
                    );
                    break;
                }
            }
            if name == "cancel" && stdout.ends_with(b"child-started\n") {
                assert_eq!(request("cancel").await["cancel_requested"], true);
                break;
            }
            if let Some(initial) = initial_refusals.filter(|_| stdout.ends_with(b"\n")) {
                let line = std::str::from_utf8(&stdout).unwrap().trim();
                let (children, errno) = line.split_once(' ').unwrap();
                let children = children.parse::<u64>().unwrap();
                let hits = refusals().checked_sub(initial).unwrap();
                if name == "guarded" {
                    assert!((350..400).contains(&children), "{line}");
                    assert_eq!(errno, "EAGAIN");
                    assert_eq!(hits, 0);
                    let peak = usage("pids.peak");
                    assert!(peak < 1024);
                    println!("guarded peak_host_tasks={peak}");
                } else {
                    // A guest error alone cannot prove the kernel refused a task.
                    assert!((1..1024).contains(&children));
                    assert!(matches!(errno, "EAGAIN" | "ENOMEM"), "{line}");
                    assert!(hits > 0);
                }
                println!("{name} children={children} errno={errno} pids_limit_hits={hits}");
                let cancelled = request("cancel").await;
                assert_eq!(cancelled["target"], *target);
                assert_eq!(cancelled["cancel_requested"], true);
                break;
            }
            if matches!(name, "pressure" | "oom") && stdout == b"loaded\n" && !loaded {
                let memory = usage("memory.current");
                let tasks = usage("pids.current");
                println!(
                    "{name} charged_bytes={memory} idle_tasks={idle_tasks} loaded_tasks={tasks}"
                );
                assert!((512 << 20..=1 << 30).contains(&memory));
                assert!(tasks > idle_tasks && tasks <= 1024);
                loaded = true;
                if name == "pressure" {
                    let cancelled = request("cancel").await;
                    assert_eq!(cancelled["target"], *target);
                    assert_eq!(cancelled["cancel_requested"], true);
                    break;
                }
            }
            continue;
        } else if status["state"] == "terminated" {
            assert!(live);
            assert_eq!(status["cancel_requested"], false);
            assert_eq!(status["cursor"], status["position"]);
            if name == "exited" {
                // The SDK durably observed exit and all acknowledgements,
                // but the parent has not started its result transaction.
                assert_eq!(status["exit_code"], 0);
                assert_eq!(stdout, b"finished\n");
                assert_eq!(fs::read_to_string("fault").unwrap(), name);
                exit_owner(&status);
            }
            if matches!(name, "failure" | "sealed" | "retired") {
                assert_eq!(status["exit_code"], 23);
                break;
            }
            if name == "oom" {
                assert!(loaded);
                let code = status["exit_code"].as_i64().unwrap();
                assert_ne!(code, 0);
                // Cellar collects the exec exit. Docker's container init can
                // die with a different code during the very same OOM kill.
                let until = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs()
                    + 1;
                let event = docker(&[
                    "events",
                    "--since",
                    "3m",
                    "--until",
                    &until.to_string(),
                    "--filter",
                    &format!("container={id}"),
                    "--filter",
                    "event=exec_die",
                    "--format",
                    r#"{{index .Actor.Attributes "execID"}} {{index .Actor.Attributes "exitCode"}}"#,
                ]);
                assert_eq!(
                    event,
                    format!("{} {code}", target["exec_id"].as_str().unwrap())
                );
                println!("memory limit exec_exit={code}");
                break;
            }
            let output = std::str::from_utf8(&stdout).unwrap();
            assert_eq!(
                status["exit_code"],
                0,
                "{output} stderr={}",
                String::from_utf8_lossy(&stderr)
            );
            let passed = match name {
                "workflow" => {
                    assert_eq!(stderr, b"started\n");
                    assert!(stdout.starts_with(b"profile-ok\n"));
                    assert_eq!(
                        listener.as_ref().unwrap().accept().unwrap_err().kind(),
                        std::io::ErrorKind::WouldBlock
                    );
                    println!(
                        "128 MiB root and /tmp quota reached, bridge listener remained unreachable"
                    );
                    "--- PASS: TestAssignedJob/bundled"
                }
                "node" => "--- PASS: TestNodeWorkflow/branch_moved",
                "broken" => {
                    // The Go assertion passes only when act reports a failed npm test.
                    assert!(output.contains("result=failure effects="));
                    "--- PASS: TestNodeWorkflow/broken_test"
                }
                _ => panic!("unexpected termination of {name}"),
            };
            assert_eq!(output.matches(passed).count(), 1, "{output}");
            break;
        } else {
            assert_eq!(status["state"], "running");
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    // Collection failure is recorded before the asynchronous stop. Prove that
    // stop independently so deletion cannot conceal a missed cancellation.
    if matches!(
        name,
        "cancel" | "overflow" | "pressure" | "oom" | "tasks" | "burst" | "guarded"
    ) {
        let stop = std::time::Instant::now() + Duration::from_secs(10);
        while !docker(&["ps", "--quiet", "--filter", &format!("id={id}")]).is_empty() {
            if std::time::Instant::now() >= stop {
                retire().await;
                return Err((allocation.host, "container remained running"));
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }
    if name == "oom" {
        assert_eq!(
            docker(&[
                "inspect",
                "--format",
                "{{.State.OOMKilled}} {{.State.ExitCode}}",
                id
            ]),
            "true 137"
        );
    }
    let outcome = match name {
        "workflow" => Some("success"),
        "failure" | "sealed" | "retired" => Some("failure"),
        "cancel" => Some("cancelled"),
        "timeout" => Some("timed_out"),
        "overflow" => Some("infrastructure_failure"),
        _ => None,
    };
    if (live || matches!(name, "timeout" | "overflow")) && outcome.is_some() {
        assert_eq!(request("seal").await, true);
        assert!(request("result").await.is_null());
    }
    retire().await;
    println!("{name} target={id} live_output={live} acknowledged={cursor} retired=true");
    if cursor > 0 && !live {
        return Err((allocation.host, "expected output before exit"));
    }
    Ok(if let Some(outcome) = outcome {
        let receipt = request("result").await;
        assert_eq!(receipt["outcome"], outcome);
        assert_eq!(receipt["execution"]["target"], *target);
        assert_eq!(receipt["execution"]["cursor"], cursor);
        if name == "overflow" {
            assert_eq!(receipt["logs_complete"], false);
            assert!(receipt["execution"]["position"].as_u64().unwrap() > cursor);
        }
        Some(receipt)
    } else {
        None
    })
}

fn assert_absent(id: &str) {
    assert!(docker(&[
        "ps",
        "--all",
        "--quiet",
        "--no-trunc",
        "--filter",
        &format!("id={id}")
    ])
    .is_empty());
}

fn assert_stopped(outcome: NodeOutcome, mode: ShutdownMode, replicated: bool) {
    let NodeOutcome::Stopped(s) = outcome else {
        panic!(
            "unexpected node outcome {:?}",
            std::mem::discriminant(&outcome)
        );
    };
    assert_eq!(s.mode, mode);
    // prepare_clean_reload requires bucket replication. For local SQLite
    // the proof is reopening the same directory and reading the receipts.
    assert_eq!(
        s.clean_reload_prepared,
        replicated && mode == ShutdownMode::Preserve
    );
    assert!(
        s.ingress_drained
            && s.cells_drained
            && s.application_work_drained
            && s.pending_application_events == 0
            && s.pending_dispatches == 0
            && s.log_quiesced
            && s.local_durability_closed
            && !s.drain_timed_out
            && !s.deadline_elapsed,
        "shutdown {:?} ingress={} cells={} application={} events={} dispatches={} closed={} log={} reload={} drain_timeout={} deadline={}",
        s.mode, s.ingress_drained, s.cells_drained, s.application_work_drained,
        s.pending_application_events, s.pending_dispatches, s.local_durability_closed,
        s.log_quiesced, s.clean_reload_prepared, s.drain_timed_out, s.deadline_elapsed
    );
}

async fn stop_local(node: Node, host: &str) {
    // Local SQLite has no replica or fleet wake index. Preserve drains the
    // local owner. The two-node fleet test separately proves real handoff.
    let result = node.shutdown(ShutdownMode::Preserve).await;
    assert_stopped(result.unwrap(), ShutdownMode::Preserve, false);
    finish_test_host(host).await;
}

fn jobs(image: &str) -> String {
    docker(&[
        "ps",
        "--all",
        "--quiet",
        "--no-trunc",
        "--filter",
        &format!("ancestor={image}"),
        "--filter",
        "label=cellule.class=Sandbox",
    ])
}

#[tokio::test(flavor = "multi_thread")]
async fn managed_workspace_observations() {
    workspace_steps(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_start_reply_recovers_running_workspace_without_replacement() {
    workspace_steps(true).await;
}

async fn workspace_steps(lose_reply: bool) {
    let directory = tempfile::tempdir().unwrap();
    let (node, address, image) = host::workspace(directory.path(), lose_reply).await;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap();
    let request = async |action: &str| call(&client, &address, "workspace", action).await;
    let reserved = if lose_reply {
        Some(serde_json::from_value(request("lose").await).unwrap())
    } else {
        assert_eq!(request("open").await, true);
        None
    };
    let id = docker(&[
        "ps",
        "--all",
        "--quiet",
        "--no-trunc",
        "--filter",
        &format!("ancestor={image}"),
        "--filter",
        &format!("label=cellule.class={}", sandbox::CLASS),
    ]);
    let allocation = profile(&id, &image);
    if let Some(original) = reserved {
        let ready = serde_json::from_value(request("recover").await).unwrap();
        assert!(executor::same_child(original, &ready));
        profile(&id, &image);
    }
    let until = std::time::Instant::now() + Duration::from_secs(40);
    let observation = loop {
        let result = request("advance").await;
        if !result.is_null() || std::time::Instant::now() >= until {
            break result;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    };
    assert_eq!(request("advance").await, observation);
    assert_eq!(request("retire").await, true);
    assert_absent(&id);
    assert!(!allocation.group.try_exists().unwrap());
    stop_local(node, &allocation.host).await;
    assert_eq!(observation["failed"], false);
    assert_eq!(observation["env"]["VALUE"], "ok");
    assert_eq!(observation["steps"]["record"]["outputs"]["target"], "bin");
    assert_eq!(
        observation["files"],
        json!({"Cargo.lock":Sha256::digest(b"locked").to_vec(), "next":Sha256::digest(b"").to_vec()})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn disconnected_collector_stops_the_command_group_without_parent_calls() {
    let directory = tempfile::tempdir().unwrap();
    let (node, address, image) = host::workspace(directory.path(), false).await;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap();
    let request = async |action: &str| call(&client, &address, "partition", action).await;
    assert_eq!(request("open").await, true);
    let id = docker(&[
        "ps",
        "--all",
        "--quiet",
        "--no-trunc",
        "--filter",
        &format!("ancestor={image}"),
        "--filter",
        &format!("label=cellule.class={}", sandbox::CLASS),
    ]);
    let allocation = profile(&id, &image);
    assert_eq!(request("submit").await, true);
    // Withhold all parent operations until the background write would have
    // completed. Inspect before cancellation or destruction can mask a leak.
    tokio::time::sleep(Duration::from_secs(12)).await;
    let status = request("observe").await;
    let marker = docker(&[
        "exec",
        &id,
        "/bin/sh",
        "-c",
        "test -f /tmp/job/started && echo started; test ! -f /tmp/job/escaped || echo escaped",
    ]);
    assert_eq!(request("retire").await, true);
    assert_absent(&id);
    assert!(!allocation.group.try_exists().unwrap());
    stop_local(node, &allocation.host).await;
    assert_eq!(marker, "started");
    assert_eq!(status["state"], "terminated");
    assert_eq!(status["cancel_requested"], false);
    assert_eq!(status["exit_code"], 1);
    assert_eq!(status["position"], 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn expired_lease_retires_running_child() {
    let directory = tempfile::tempdir().unwrap();
    let (node, address, image) = start(directory.path(), false).await;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap();
    admit(&client, &address, "lease").await;
    let request = async |action: &str| call(&client, &address, "lease", action).await;
    let id = jobs(&image);
    let allocation = profile(&id, &image);
    let original: SandboxAllocation = serde_json::from_value(request("allocation").await).unwrap();
    assert_eq!(request("stale").await, true);
    let submitted = request("submit").await;
    assert_eq!(submitted["target"]["container_id"], id);
    let until = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let state = request("observe").await;
        if state["state"] == "running" && state["position"].as_u64().unwrap() > 0 {
            break;
        }
        assert!(std::time::Instant::now() < until);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // No client cancellation or renewal. Only the durable parent wake
    // can stop the sleeping process and erase this generation.
    loop {
        let child: SandboxAllocation = serde_json::from_value(request("allocation").await).unwrap();
        if child.state == SandboxAllocationState::Deleted {
            assert!(executor::same_child(original, &child));
            break;
        }
        assert!(std::time::Instant::now() < until);
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert_absent(&id);
    assert!(!allocation.group.try_exists().unwrap());
    assert!(request("result").await.is_null());
    stop_local(node, &allocation.host).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn observer_timeout_retires_the_child_without_a_result() {
    let directory = tempfile::tempdir().unwrap();
    let (node, address, image) = start(directory.path(), false).await;
    let client = reqwest::Client::new();
    let (host, reason) = exercise(
        &client,
        &address,
        "lost",
        &image,
        "basic",
        directory.path(),
        Duration::ZERO,
    )
    .await
    .unwrap_err();
    let result = call(&client, &address, "lost", "result").await;
    stop_local(node, &host).await;
    assert_eq!(reason, "did not settle");
    assert!(result.is_null());
}

#[tokio::test(flavor = "multi_thread")]
async fn managed_runsc() {
    let directory = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    let (node, address, image) = start(directory.path(), false).await;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap();
    let mut receipts = Vec::new();
    for name in [
        "workflow", "failure", "cancel", "timeout", "pressure", "oom", "node", "broken",
        "overflow", "tasks",
    ] {
        match exercise(
            &client,
            &address,
            name,
            &image,
            "basic",
            logs.path(),
            SETTLE_BUDGET,
        )
        .await
        {
            Ok(Some(result)) => receipts.push((name, result)),
            Ok(None) => {}
            Err((host, reason)) => {
                stop_local(node, &host).await;
                panic!("{name}: {reason}");
            }
        }
    }

    // A lost output spool must leave the original target unknown. Resubmission
    // after reopening the same parent must never create a replacement exec.
    let first = unread(&client, &address, "lost").await;
    let id = first["target"]["container_id"].as_str().unwrap();
    let allocation = profile(id, &image);
    assert_stopped(
        node.shutdown(ShutdownMode::Preserve).await.unwrap(),
        ShutdownMode::Preserve,
        false,
    );
    let (node, address, _) = start(directory.path(), false).await;
    assert_eq!(receipts.len(), 5);
    for (name, receipt) in receipts {
        assert_eq!(call(&client, &address, name, "result").await, receipt);
        println!("{name} recovered durable outcome={}", receipt["outcome"]);
    }
    verify_lost(&client, &address, &first).await;
    retire(&client, &address, id, allocation, node, Some(&first)).await;
}

async fn unread(client: &reqwest::Client, address: &str, name: &str) -> Value {
    admit(client, address, name).await;
    assert_eq!(call(client, address, name, "seal").await, false);
    let first = call(client, address, name, "submit").await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while call(client, address, name, "read/0").await.is_null() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    first
}

async fn verify_lost(client: &reqwest::Client, address: &str, first: &Value) {
    let retry = call(client, address, "lost", "submit").await;
    assert_eq!(retry["state"], "unknown");
    assert_eq!(retry["target"], first["target"]);
    assert!(retry["exit_code"].is_null());
    assert!(retry["position"].as_u64().unwrap() > 0);
    assert_eq!(retry["cursor"], 0);
    assert_eq!(call(client, address, "lost", "seal").await, true);
    assert!(call(client, address, "lost", "result").await.is_null());
}

async fn retire(
    client: &reqwest::Client,
    address: &str,
    id: &str,
    allocation: Allocation,
    node: Node,
    unread: Option<&Value>,
) {
    assert_eq!(call(client, address, "lost", "retire").await, true);
    assert_absent(id);
    assert!(!allocation.group.try_exists().unwrap());
    let result = call(client, address, "lost", "result").await;
    if let Some(first) = unread {
        assert_eq!(result["outcome"], "infrastructure_failure");
        assert_eq!(result["logs_complete"], false);
        assert_eq!(result["execution"]["target"], first["target"]);
        assert_eq!(result["execution"]["state"], "unknown");
        assert!(result["execution"]["exit_code"].is_null());
        assert_eq!(result["execution"]["cursor"], 0);
        assert!(result["execution"]["position"].as_u64().unwrap() > 0);
    } else {
        assert!(result.is_null());
    }
    println!(
        "lost target={id} retired=true outcome={}",
        result["outcome"]
    );
    stop_local(node, &allocation.host).await;
}

// Only the subprocess can reach these fault points. Exit without running
// destructors or Cellar shutdown so Docker and the on-disk state survive.
fn exit_owner(observed: &Value) -> ! {
    fs::File::create_new("observer.json")
        .unwrap()
        .write_all(&serde_json::to_vec(observed).unwrap())
        .unwrap();
    std::process::exit(86)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "subprocess of abrupt_owner_loss"]
async fn interrupted_owner() {
    let fault = fs::read_to_string("fault").unwrap();
    let state = Path::new("state").canonicalize().unwrap();
    let stalled = matches!(fault.as_str(), "created" | "deadline");
    let (node, address, image) = start(&state, stalled).await;
    let client = reqwest::Client::new();
    match fault.as_str() {
        "open" | "created" | "deadline" => {
            let action = if fault == "open" {
                "interrupt"
            } else {
                "deadline"
            };
            call(&client, &address, "lost", action).await;
            panic!("unexpected allocation reply")
        }
        "unread" => exit_owner(&unread(&client, &address, "lost").await),
        "sealed" | "cancel" | "timeout" | "exited" | "retired" => {
            if let Err((host, reason)) = exercise(
                &client,
                &address,
                &fault,
                &image,
                "basic",
                Path::new("."),
                SETTLE_BUDGET,
            )
            .await
            {
                stop_local(node, &host).await;
                panic!("{fault}: {reason}");
            }
            panic!("unexpected completion reply");
        }
        _ => panic!("unknown fault"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn abrupt_owner_loss() {
    for fault in [
        "created", "deadline", "open", "unread", "sealed", "cancel", "timeout", "exited", "retired",
    ] {
        println!("injecting owner loss at {fault}");
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        fs::create_dir(&state).unwrap();
        fs::write(dir.path().join("fault"), fault).unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .current_dir(dir.path())
            .env("CRAB_HOST_ONLY_CANARY", "synthetic")
            .args(["--exact", "interrupted_owner", "--ignored", "--nocapture"])
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(86));
        let observed: Value =
            serde_json::from_slice(&fs::read(dir.path().join("observer.json")).unwrap()).unwrap();
        let image = docker(&[
            "image",
            "inspect",
            "--format",
            "{{.Id}}",
            "crab-runsc-probe",
        ]);
        let id = jobs(&image);
        if matches!(fault, "cancel" | "timeout" | "retired") {
            let allocation: Allocation = serde_json::from_slice(
                &fs::read(dir.path().join(format!("{fault}-profile"))).unwrap(),
            )
            .unwrap();
            if fault == "retired" {
                assert!(id.is_empty());
                let original = observed["execution"]["target"]["container_id"]
                    .as_str()
                    .unwrap();
                assert_absent(original);
                assert!(!allocation.group.try_exists().unwrap());
                assert_eq!(observed["outcome"], "failure");
                let (node, address, _) = start(&state, false).await;
                let client = reqwest::Client::new();
                let request = async |action: &str| call(&client, &address, fault, action).await;
                assert_eq!(request("result").await, observed);
                assert_eq!(request("retire").await, true);
                assert_eq!(request("result").await, observed);
                assert!(jobs(&image).is_empty());
                println!("released the original permit after confirmed deletion of {original}");
                stop_local(node, &allocation.host).await;
                continue;
            }
            let original = observed["target"]["container_id"].as_str().unwrap();
            assert!(id.is_empty() || id == original);
            assert_eq!(observed["cancel_requested"], true);
            let (cursor, outcome) = if fault == "timeout" {
                (0, "timed_out")
            } else {
                (1, "cancelled")
            };
            assert_eq!(observed["cursor"], cursor);
            assert_eq!(observed["position"], cursor);
            let (node, address, _) = start(&state, false).await;
            let client = reqwest::Client::new();
            let request = async |action: &str| call(&client, &address, fault, action).await;
            // Recover from the managed intent alone. Never replay the
            // command or infer an exit code from the missing process.
            let recovered = request("observe").await;
            assert_eq!(recovered["target"], observed["target"]);
            assert_eq!(recovered["cancel_requested"], true);
            assert_eq!(request("seal").await, true);
            assert!(request("result").await.is_null());
            assert_eq!(request("retire").await, true);
            assert_absent(original);
            assert!(!allocation.group.try_exists().unwrap());
            let result = request("result").await;
            assert_eq!(result["outcome"], outcome);
            assert_eq!(result["execution"]["target"], observed["target"]);
            assert_eq!(result["execution"]["cursor"], observed["cursor"]);
            assert!(jobs(&image).is_empty());
            println!("{fault} recovered as {outcome} after retirement of {original}");
            stop_local(node, &allocation.host).await;
            continue;
        }
        // A timeout during Docker create can leave a container without a
        // PID. Recover the original reservation before failing this trial
        // so subsequent hosts do not observe an unrelated sandbox.
        let early = matches!(fault, "deadline" | "created")
            && (observed["entered"] != true || observed["started"] != true);
        let held = fault == "created"
            && observed["entered"] == true
            && observed["started"] == false
            && id.len() == 64
            && fs::read_to_string(dir.path().join("created")).is_ok_and(|v| v == id)
            && docker(&[
                "inspect",
                "--format",
                "{{.State.Status}} {{.State.Pid}}",
                &id,
            ]) == "created 0";
        assert!(id.len() == 64 || (early && id.is_empty()));
        let allocation = (!early).then(|| profile(&id, &image));
        let early_host = (early && !id.is_empty()).then(|| {
            docker(&[
                "inspect",
                "--format",
                "{{index .Config.Labels \"cellule.host\"}}",
                &id,
            ])
        });
        let (node, address, _) = start(&state, false).await;
        let client = reqwest::Client::new();
        if matches!(fault, "sealed" | "exited") {
            let allocation = allocation.unwrap();
            let request = async |action: &str| call(&client, &address, fault, action).await;
            let execution = if fault == "exited" {
                assert_eq!(request("seal").await, true);
                &observed
            } else {
                &observed["execution"]
            };
            assert_eq!(execution["target"]["container_id"], id);
            assert!(execution["cursor"].as_u64().unwrap() > 0);
            assert_eq!(execution["cursor"], execution["position"]);
            assert!(request("result").await.is_null());
            assert_eq!(request("retire").await, true);
            assert_absent(&id);
            assert!(!allocation.group.try_exists().unwrap());
            let receipt = request("result").await;
            assert_eq!(receipt["logs_complete"], true);
            if fault == "exited" {
                assert_eq!(receipt["outcome"], "success");
                assert_eq!(receipt["execution"]["exit_code"], 0);
                assert_eq!(receipt["execution"]["target"], execution["target"]);
                assert_eq!(receipt["execution"]["cursor"], execution["cursor"]);
            } else {
                assert_eq!(execution["exit_code"], 23);
                assert_eq!(receipt, observed);
            }
            assert!(jobs(&image).is_empty());
            println!("{fault} recovered after retirement of {id}");
            stop_local(node, &allocation.host).await;
            continue;
        }
        if fault != "unread" {
            let found = call(&client, &address, "lost", "allocation").await;
            for field in ["parent_incarnation", "generation", "execution_scope"] {
                assert!(!observed[field].is_null());
                assert_eq!(found[field], observed[field]);
            }
            assert_eq!(found["state"], observed["state"]);
        }
        let Some(allocation) = allocation else {
            let retired = call(&client, &address, "lost", "retire").await;
            if let Some(host) = early_host {
                stop_local(node, &host).await;
                assert_absent(&id);
            } else {
                assert_stopped(
                    node.shutdown(ShutdownMode::Preserve).await.unwrap(),
                    ShutdownMode::Preserve,
                    false,
                );
            }
            assert_eq!(retired, true);
            assert!(jobs(&image).is_empty());
            if held {
                println!("owner lost after create: exact unstarted container retired without replacement");
                continue;
            }
            panic!(
                "premature RPC deadline: entered={} started={} original reservation retired",
                observed["entered"], observed["started"]
            );
        };
        assert_ne!(fault, "created", "start escaped the create fault");
        if fault != "unread" {
            let inspected = call(&client, &address, "lost", "inspect").await;
            // Engine connect reaps the previous process's containers. Neither
            // a reserved nor a ready catalog entry proves the job survived.
            let phase = if fault == "deadline" {
                "starting"
            } else {
                "ready"
            };
            assert_eq!(inspected["state"], phase);
            assert_eq!(inspected["provider"]["state"], "stopped");
            assert!(jobs(&image).is_empty());
            assert!(!allocation.group.try_exists().unwrap());
            println!(
                "{fault} recovered state={} phase={phase} provider stopped without replacement",
                observed["state"]
            );
        } else {
            assert_eq!(observed["target"]["container_id"], id);
            verify_lost(&client, &address, &observed).await;
            println!("unread execution recovered as unknown");
        }
        retire(
            &client,
            &address,
            &id,
            allocation,
            node,
            (fault == "unread").then_some(&observed),
        )
        .await;
    }
}
