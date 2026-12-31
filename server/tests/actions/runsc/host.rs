//! Disposable node configuration shared by the local and split-role probes.
use super::*;

// Two class slots let the basic test isolate host memory refusal.
// Fault trials instead exercise the enrolled single-slot limits.
const BASIC: sandbox::Resources = sandbox::Resources {
    instance: "basic",
    slots: 2,
    memory_bytes: 1 << 30,
};
const COMPUTE: sandbox::Resources = sandbox::Resources {
    instance: "memory-4",
    slots: 1,
    memory_bytes: 20 << 30,
};

struct Profile {
    resources: sandbox::Resources,
    image: String,
    fence: String,
}

// The pinned base image and Cellar both set environment variables. Reject
// unexpected names without writing any of the inspected values to the log.
pub(super) fn check_environment(env: &Value) {
    for entry in env.as_array().unwrap() {
        let (key, _) = entry.as_str().unwrap().split_once('=').unwrap();
        assert!(
            matches!(
                key,
                "PATH"
                    | "APP_UID"
                    | "ASPNETCORE_HTTP_PORTS"
                    | "DOTNET_RUNNING_IN_CONTAINER"
                    | "DEBIAN_FRONTEND"
                    | "RUNNER_MANUALLY_TRAP_SIG"
                    | "ACTIONS_RUNNER_PRINT_LOG_TO_STDOUT"
                    | "ImageOS"
                    | "CLOUDFLARE_COUNTRY_A2"
                    | "CLOUDFLARE_DEPLOYMENT_ID"
                    | "CLOUDFLARE_LOCATION"
                    | "CLOUDFLARE_REGION"
                    | "CLOUDFLARE_APPLICATION_ID"
                    | "CLOUDFLARE_DURABLE_OBJECT_ID"
                    | "CELLULE_CELL_ID"
                    | "CELLULE_CELL_CLASS"
                    | "CELLULE_NODE_ID"
            ),
            "unexpected job environment"
        );
    }
}

// The basic fault probe deliberately fills a small overlay. The runner
// probes exercise the real job quota without exhausting the host disk.
fn overlay(instance: &str) -> u64 {
    if instance == BASIC.instance {
        128 << 20
    } else {
        64 << 30
    }
}

impl Profile {
    fn load(resources: sandbox::Resources) -> Self {
        assert!(cfg!(target_os = "linux"));
        let runtimes: Value =
            serde_json::from_str(&docker(&["info", "--format", "{{json .Runtimes}}"])).unwrap();
        assert!(
            runtimes.get("runsc").is_some(),
            "runsc registration required"
        );
        assert_eq!(
            runtimes["runsc"]["runtimeArgs"],
            json!([format!(
                "--overlay2=root:self,size={}",
                overlay(resources.instance)
            )]),
            "a dedicated runsc root overlay quota is required"
        );
        let image = docker(&[
            "image",
            "inspect",
            "--format",
            "{{.Id}}",
            "crab-runsc-probe",
        ]);
        let env = docker(&[
            "image",
            "inspect",
            "--format",
            "{{json .Config.Env}}",
            &image,
        ]);
        check_environment(&serde_json::from_str(&env).unwrap());
        let fence = docker(&[
            "image",
            "inspect",
            "--format",
            "{{.Id}}",
            "crab-probe-fence",
        ]);
        Self {
            image,
            fence,
            resources,
        }
    }

    async fn prepare(&self, path: &Path, name: &str, stall_start: bool) -> native::Prepared {
        let Self {
            image,
            fence,
            resources,
        } = self;
        let configuration = format!(
            "native_with_executions|{image}|{fence}|runsc|{}|internal|{}|{}|root:self,size={}",
            resources.instance,
            resources.slots,
            resources.memory_bytes,
            overlay(resources.instance)
        );
        let configuration_digest = digest(configuration.as_bytes());
        let executor =
            Arc::new(ChildExecutor::native_with_executions(configuration_digest).unwrap());
        let app = Arc::new(App(if stall_start {
            Arc::new(StartFault {
                provider: executor,
                stall: true,
            })
        } else {
            executor
        }));
        let mut host = native::prepare_named(
            path,
            app,
            name,
            vec!["Parent".into(), "Sandbox".into()],
            vec![
                ("PARENTS".into(), "Parent".into()),
                ("SANDBOXES".into(), "Sandbox".into()),
            ],
        )
        .await
        .unwrap();
        // Use Cellar's normal transport deadline on both single and fleet
        // hosts. Only the stalled provider needs an RPC timeout inside the
        // handler budget to observe the ambiguous delivery before owner loss.
        host.config.actor.core.operation_deadline_ms = Some(if stall_start {
            native::OPERATION_DEADLINE_MS
        } else {
            15_000
        });
        host.config.runtime.handler_budget = Duration::from_secs(10);
        host
    }

    fn attach_engine(&self, host: &mut native::Prepared) {
        let Self {
            image,
            fence,
            resources,
        } = self;
        let native::Prepared {
            services, graph, ..
        } = host;
        services.containers = Some(cellule::container::EngineOptions {
            capacity: Some(
                cellule::container::CapacityLimits::new(resources.slots, resources.memory_bytes)
                    .unwrap(),
            ),
            socket: "/var/run/docker.sock".into(),
            namespace: None,
            runtime: None,
            dns: Vec::new(),
            network_helper: None,
        });
        graph.primary.containers = vec![cellule::container::ContainerSpec {
            class_name: "Sandbox".into(),
            image: image.clone(),
            instance_type: Some(resources.instance.into()),
            max_instances: Some(resources.slots),
            runtime: Some("runsc".into()),
            exposed_ports: Vec::new(),
        }];
        graph.primary.fence_image = Some(fence.clone());
    }
}

// The SDK's handoff event includes a full actor snapshot. Limit output to
// counts and known categories so failures cannot copy actor data into logs.
struct DrainCounters;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for DrainCounters {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().fields().field("drain_state").is_some() {
            event.record(&mut DrainCounters);
        }
    }
}

impl tracing::field::Visit for DrainCounters {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() != "drain_state" {
            return;
        }
        let Ok(snapshot) = serde_json::from_str::<Value>(value) else {
            return;
        };
        if let Some(pins) = snapshot["drainPins"].as_array() {
            for pin in pins {
                // Never print a scope or request identity from a stalled node.
                let class = match pin["cell"].as_str().and_then(|s| s.split_once(':')) {
                    Some(("Parent", _)) => "parent",
                    Some(("Sandbox", _)) => "sandbox",
                    _ => "other",
                };
                let refusal = match pin["evictionRefusal"].as_str() {
                    Some(
                        reason @ ("alarm_uncovered" | "eviction_limit" | "cell_active"
                        | "cell_transitioning" | "alarm_imminent"),
                    ) => reason,
                    _ => "unknown",
                };
                eprintln!(
                    "Cellar drain class={class} refusal={refusal} firing={:?}",
                    pin["alarmFiring"].as_bool()
                );
                for key in [
                    "ageMs",
                    "activeRequestCount",
                    "outputGateCount",
                    "regularWebsocketCount",
                    "outboundWebsocketCount",
                ] {
                    if let Some(count) = pin[key].as_u64() {
                        eprintln!("Cellar drain pin {key}={count}");
                    }
                }
            }
        }
    }

    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        if matches!(
            field.name(),
            "occupied"
                | "activating"
                | "quiescing"
                | "evicting"
                | "releasing"
                | "adopting"
                | "handed_off"
                | "settled_handoffs"
                | "drain_ms"
        ) {
            eprintln!("Cellar handoff {}={value}", field.name());
        }
    }

    fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
}

async fn launch(host: native::Prepared) -> (Node, String) {
    use tracing_subscriber::prelude::*;
    static LOG: std::sync::Once = std::sync::Once::new();
    LOG.call_once(|| tracing_subscriber::registry().with(DrainCounters).init());
    let node = Node::start(host.config, host.services, host.graph, host.applications)
        .await
        .unwrap();
    (node, host.url)
}

pub(super) async fn workspace(path: &Path, lose_reply: bool) -> (Node, String, String) {
    let profile = Profile::load(BASIC);
    let digest = digest(profile.image.as_bytes());
    let registry = Registry::new(|ctx, event| {
        Box::pin(async move {
            let Invocation::Fetch(request) = event else {
                return Ok(Output::Done);
            };
            let parent = ctx.namespace("PARENTS")?.get_by_name("probe");
            Ok(Output::Http(parent.fetch(&ctx, request).await?))
        })
    })
    .cell("Parent", |_, _| {
        Ok(Arc::new(Parent {
            executor: "workspace".into(),
        }))
    })
    .unwrap();
    let provider = Arc::new(ChildExecutor::native_with_executions(digest).unwrap());
    let executor: Arc<dyn SandboxExecutor> = if lose_reply {
        Arc::new(StartFault {
            provider,
            stall: false,
        })
    } else {
        provider
    };
    let app = sandbox::application(Arc::new(registry), executor, sandbox::ACTIONS);
    let mut host = native::prepare_named(
        path,
        app,
        native::SCRIPT,
        vec!["Parent".into()],
        vec![("PARENTS".into(), "Parent".into())],
    )
    .await
    .unwrap();
    host.config.runtime.handler_budget = Duration::from_secs(10);
    host.config.actor.core.operation_deadline_ms = Some(15_000);
    host.services.containers = Some(
        sandbox::engine(
            &mut host.graph,
            profile.image.clone(),
            profile.fence,
            profile.resources, sandbox::ACTIONS,
        )
        .unwrap(),
    );
    let (node, address) = launch(host).await;
    (node, address, profile.image)
}

pub(super) async fn start(path: &Path, stall_start: bool) -> (Node, String, String) {
    let profile = Profile::load(BASIC);
    let mut host = profile.prepare(path, native::SCRIPT, stall_start).await;
    profile.attach_engine(&mut host);
    if stall_start && fs::read_to_string("fault").unwrap() == "created" {
        let engine = host.services.containers.as_mut().unwrap();
        let socket = path.join("engine.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let upstream = std::mem::replace(&mut engine.socket, socket);
        let image = profile.image.clone();
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                tokio::spawn(hold_sandbox_start(client, upstream.clone(), image.clone()));
            }
        });
    }
    let (node, address) = launch(host).await;
    (node, address, profile.image)
}

// Cellar opens one Unix connection per Engine request. In the fault
// subprocess only, withhold the exact sandbox start after Docker created it.
// Startup of the host's fence helper must still complete normally.
async fn hold_sandbox_start(
    client: tokio::net::UnixStream,
    upstream: std::path::PathBuf,
    image: String,
) -> std::io::Result<()> {
    use tokio::io::{copy_bidirectional, AsyncBufReadExt, AsyncWriteExt, BufReader};

    let mut reader = BufReader::new(client);
    let mut line = String::new();
    if reader.read_line(&mut line).await? == 0 {
        return Ok(());
    }
    if let Some(id) = line
        .strip_prefix("POST /containers/")
        .and_then(|s| s.strip_suffix("/start HTTP/1.1\r\n"))
        .filter(|id| id.len() == 64 && *id == jobs(&image))
    {
        fs::File::create_new("created")?.write_all(id.as_bytes())?;
        return std::future::pending().await;
    }
    let mut daemon = tokio::net::UnixStream::connect(upstream).await?;
    daemon.write_all(line.as_bytes()).await?;
    daemon.write_all(reader.buffer()).await?;
    copy_bidirectional(&mut reader.into_inner(), &mut daemon).await?;
    Ok(())
}

fn fleet(
    host: &mut native::Prepared,
    bucket: &cellule::bucket::Bucket,
    core: &tokio::runtime::Runtime,
) {
    let native::Prepared {
        config, services, ..
    } = host;
    // Use Crab's serving lease, log publication and replica proof budgets.
    config.actor.lease_ttl_ms = 10_000;
    config.startup.recovery_retry_backoff = Duration::from_millis(config.actor.lease_ttl_ms);
    // A cold refresh without a previous sample can block placement for
    // three intervals. Allow takeover inside the 10s admission window
    // without forcing a scan every 50ms on the same disk as the leases.
    config.maintenance.fleet_sample_period = Duration::from_secs(1);
    config.startup.bootstrap_timeout = Duration::from_secs(20);
    services.core_executor = core.handle().clone();
    services.fleet = Some(NodeFleet {
        replica_storage: ReplicaStorage::new(
            bucket.store.clone(),
            ReplicaStorageOptions {
                prefix: bucket.prefix.clone(),
                ..Default::default()
            },
        )
        .unwrap(),
        lease_bucket: bucket.clone(),
        bucket: bucket.clone(),
        replication: ReplicationOptions {
            // Match Crab's on-demand paging and normal batched replication.
            hydrate_bytes_per_second: 0,
            durability_timeout: Duration::from_secs(30),
            ..Default::default()
        },
        log_transport: Arc::new(SignedPeerTransport::from_clients(
            services.peer_http.clone(),
            services.peer_http.clone(),
            services.peer_auth.clone(),
        )),
        log: LogOptions::default(),
        fleet_durability: true,
    });
}

#[test]
fn api_routes_to_runner_and_retires_at_capacity() {
    split_roles(BASIC, "node");
}

#[test]
fn compute_runner_retires_at_capacity_with_server_deadlines() {
    split_roles(COMPUTE, "node");
}

#[test]
#[ignore = "requires a dedicated Linux host for PID pressure"]
fn compute_runner_retires_at_pid_limit() {
    split_roles(COMPUTE, "tasks");
}

#[test]
#[ignore = "requires a dedicated Linux host for burst PID pressure"]
fn compute_runner_retires_after_pid_burst() {
    split_roles(COMPUTE, "burst");
}

#[test]
#[ignore = "requires a dedicated Linux host for job process limits"]
fn compute_runner_preserves_runtime_headroom() {
    split_roles(COMPUTE, "guarded");
}

fn split_roles(resources: sandbox::Resources, job: &str) {
    let runtime = |threads| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(threads)
            .enable_all()
            .build()
            .unwrap()
    };
    // Keep the core executor independent of peer requests, as in Cellar's fleet tests.
    let core = runtime(2);
    runtime(4).block_on(async {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let profile = Profile::load(resources);
        let bucket = cellule::bucket::Bucket::open_dev(&root.join("fleet.sqlite")).unwrap();
        let mut runner = profile.prepare(&root.join("runner"), "runner", false).await;
        let mut api = profile.prepare(&root.join("api"), "api", false).await;
        for host in [&mut runner, &mut api] {
            let sample = host.config.maintenance.fleet_sample_period;
            fleet(host, &bucket, &core);
            if profile.resources.instance == COMPUTE.instance {
                // Mirror the server's cold restore and handoff budgets. Keep
                // the shorter basic probe independent for latency regressions.
                host.config.maintenance.fleet_sample_period = sample;
                host.config.runtime.handler_budget = RuntimePolicy::default().handler_budget;
                host.config.actor.core.operation_deadline_ms = Some(30_000);
                host.config.shutdown.total_ms = 90_000;
            }
        }
        profile.attach_engine(&mut runner);
        assert!(api.services.containers.is_none());
        assert!(api.graph.primary.containers.is_empty());
        let (runner, successor) = launch(runner).await;
        let (api, address) = launch(api).await;
        let client = reqwest::Client::new();
        admit(&client, &address, "lost").await;
        let id = jobs(&profile.image);
        assert_eq!(id.len(), 64);
        let allocation = check_profile(&id, &profile.image, profile.resources.instance);
        assert_eq!(
            docker(&[
                "inspect",
                "--format",
                r#"{{index .Config.Labels "cellule.node"}}"#,
                &id
            ]),
            "runner"
        );
        assert_eq!(
            call(&client, &address, job, "open").await,
            json!(SandboxFailureKind::Capacity)
        );
        assert_eq!(jobs(&profile.image), id);
        assert_eq!(call(&client, &address, "lost", "retire").await, true);
        assert_absent(&id);
        assert!(!allocation.group.try_exists().unwrap());
        println!("API routed {id} to runner and retired it at capacity");
        let logs = tempfile::tempdir().unwrap();
        let result = exercise(
            &client,
            &address,
            job,
            &profile.image,
            profile.resources.instance,
            logs.path(),
            SETTLE_BUDGET,
        )
        .await;
        // Only the replicated fleet can cover pending wakes on another node.
        // Read the same retired generation through the surviving peer.
        let retired = call(&client, &address, "lost", "allocation").await;
        let api_stop = api.shutdown(ShutdownMode::Handoff).await;
        // A fenced peer can close the read in flight. Defer its assertion so
        // both nodes still shut down and the original host gets cleaned up.
        let recovered = client
            .get(format!("{successor}/lost/allocation"))
            .send()
            .await;
        let recovered = match recovered.and_then(reqwest::Response::error_for_status) {
            Ok(response) => response.bytes().await,
            Err(error) => Err(error),
        };
        let runner_stop = runner.shutdown(ShutdownMode::Preserve).await;
        assert_stopped(api_stop.unwrap(), ShutdownMode::Handoff, true);
        assert_stopped(runner_stop.unwrap(), ShutdownMode::Preserve, true);
        finish_test_host(&allocation.host).await;
        assert_eq!(retired["state"], "deleted");
        assert_eq!(
            serde_json::from_slice::<Value>(&recovered.unwrap()).unwrap(),
            retired
        );
        result.expect("runner qualification failed");
    });
}

// Each half runs on its own disposable Linux host. Only the loopback peer
// forwards and the S3 emulator are shared. The expected observations are
// passed to the verifier after takeover, never to Cellar's recovery path.
#[test]
#[ignore = "requires two isolated hosts and an empty local S3 emulator"]
fn live_parent_handoff_between_hosts() {
    handoff(Scenario::Parent);
}

#[test]
#[ignore = "requires two isolated hosts and an empty local S3 emulator"]
fn live_cancellation_between_hosts() {
    handoff(Scenario::Cancel);
}

#[test]
#[ignore = "requires a disposable runner VM, a second API host and an empty local S3 emulator"]
fn live_runner_loss_between_hosts() {
    handoff(Scenario::RunnerLoss);
}

#[test]
#[ignore = "requires two isolated hosts with interruptible peer links and an empty local S3 emulator"]
fn live_partition_between_hosts() {
    handoff(Scenario::Partition);
}

#[derive(PartialEq)]
enum Scenario {
    Partition,
    Parent,
    Cancel,
    RunnerLoss,
}

fn handoff(scenario: Scenario) {
    let runtime = |threads| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(threads)
            .enable_all()
            .build()
            .unwrap()
    };
    let core = runtime(2);
    runtime(4).block_on(async {
        let role = fs::read_to_string("role").unwrap();
        let name = role.trim();
        let runner = name == "runner";
        let partition = scenario == Scenario::Partition;
        let cancel = scenario == Scenario::Cancel;
        let runner_loss = scenario == Scenario::RunnerLoss;
        let resources = if runner_loss || partition {
            COMPUTE
        } else {
            BASIC
        };
        let profile = if runner {
            Profile::load(resources)
        } else {
            assert_eq!(name, "api");
            let ids = fs::read_to_string("images").unwrap();
            let mut ids = ids.split_whitespace();
            Profile {
                resources,
                image: ids.next().unwrap().into(),
                fence: ids.next().unwrap().into(),
            }
        };
        let directory = tempfile::tempdir().unwrap();
        // Reopen the same Cellar disk after power loss. The external
        // witness is used only for assertions, never for node recovery.
        let restart = runner_loss && runner && Path::new("restart").exists();
        let data = if runner_loss && runner {
            if !restart {
                fs::create_dir("state").unwrap();
            }
            Path::new("state").canonicalize().unwrap()
        } else {
            directory.path().to_owned()
        };
        let mut host = profile.prepare(&data, name, false).await;
        let peer = if runner {
            "127.0.0.1:19881"
        } else {
            "127.0.0.1:19882"
        };
        host.services.internal_listener = tokio::net::TcpListener::bind(peer).await.unwrap();
        host.config.identity.advertise = peer.into();
        let bucket = cellule::bucket::Bucket::open(
            "s3://actions-fleet/probe",
            Some("http://127.0.0.1:19880"),
            "us-east-1",
            Some(cellule::bucket::StaticCredentials {
                access_key_id: "fixture".into(),
                secret_access_key: "fixture".into(),
                session_token: None,
            }),
            None,
        )
        .unwrap();
        fleet(&mut host, &bucket, &core);
        if runner {
            profile.attach_engine(&mut host);
        } else {
            assert!(host.services.containers.is_none());
        }
        let (node, address) = launch(host).await;
        let client = reqwest::Client::new();
        let wait = async |path: &str| {
            tokio::time::timeout(Duration::from_secs(100), async {
                while !Path::new(path).try_exists().unwrap() {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
            .await
            .unwrap();
        };
        if restart {
            fs::File::create_new("restarted").unwrap();
            wait("finish").await;
            let (id, original): (String, Allocation) =
                serde_json::from_slice(&fs::read("restart").unwrap()).unwrap();
            finish_runner(&profile, node, &id, &original).await;
            return;
        }
        fs::File::create_new("ready").unwrap();
        if !runner {
            wait("begin").await;
            assert_eq!(call(&client, &address, "lost", "owner").await, "api");
            let first = unread(&client, &address, "lost").await;
            let allocation = call(&client, &address, "lost", "allocation").await;
            let frame = call(&client, &address, "lost", "read/0").await;
            fs::write(
                "witness",
                serde_json::to_vec(&(&allocation, &first["target"], frame)).unwrap(),
            )
            .unwrap();
            wait("release").await;
            if runner_loss || partition {
                let request = async |op: &str| call(&client, &address, "lost", op).await;
                let pending = if partition {
                    assert_eq!(request("charged").await, true);
                    request("partition").await
                } else {
                    allocation.clone()
                };
                assert_eq!(request("charged").await, true);
                assert_eq!(request("allocation").await, pending);
                assert!(request("result").await.is_null());
                fs::File::create_new("held").unwrap();
                wait("recover").await;
                recover_runner(&client, &address, &pending, &first, runner_loss).await;
            }
            if cancel {
                // This parent has no engine. Require a reply for exactly the
                // runner's live execution before transferring the parent.
                let stopped = call(&client, &address, "lost", "cancel").await;
                assert_eq!(stopped["target"], first["target"]);
                assert_eq!(stopped["cancel_requested"], true);
            }
            assert_stopped(
                node.shutdown(ShutdownMode::Handoff).await.unwrap(),
                ShutdownMode::Handoff,
                true,
            );
            return;
        }
        wait("running").await;
        let id = jobs(&profile.image);
        let original = check_profile(&id, &profile.image, profile.resources.instance);
        assert_eq!(
            docker(&[
                "inspect",
                "--format",
                r#"{{index .Config.Labels "cellule.node"}}"#,
                &id
            ]),
            "runner"
        );
        if runner_loss {
            fs::write("original", serde_json::to_vec(&(&id, &original)).unwrap()).unwrap();
        }
        fs::File::create_new("checked").unwrap();
        if partition {
            wait("isolated").await;
            assert_eq!(jobs(&profile.image), id);
            assert_eq!(
                docker(&["inspect", "--format", "{{.State.Running}}", &id]),
                "true"
            );
            fs::File::create_new("live").unwrap();
            wait("finish").await;
            finish_runner(&profile, node, &id, &original).await;
            return;
        }
        wait("recover").await;
        assert!(!runner_loss, "runner must be powered off before recovery");
        let owner = call(&client, &address, "lost", "owner").await;
        let allocation = call(&client, &address, "lost", "allocation").await;
        let observed = call(&client, &address, "lost", "observe").await;
        let frame = call(&client, &address, "lost", "read/0").await;
        assert_eq!(call(&client, &address, "lost", "stale").await, true);
        let live = jobs(&profile.image);
        if cancel {
            // Verify the remote effect before a retry or deletion can mask
            // a lost stop. The new parent must recover the same revocation.
            assert_eq!(observed["cancel_requested"], true);
            assert_eq!(
                docker(&["inspect", "--format", "{{.State.Running}}", &id]),
                "false"
            );
            let replay = call(&client, &address, "lost", "cancel").await;
            assert_eq!(replay["target"], observed["target"]);
            assert_eq!(replay["cancel_requested"], true);
        }
        assert_eq!(call(&client, &address, "lost", "retire").await, true);
        let retired = call(&client, &address, "lost", "allocation").await;
        assert_eq!(call(&client, &address, "lost", "retire").await, true);
        assert_eq!(call(&client, &address, "lost", "allocation").await, retired);
        assert_absent(&id);
        assert!(!original.group.try_exists().unwrap());
        let stopped = node.shutdown(ShutdownMode::Preserve).await.unwrap();
        assert_stopped(stopped, ShutdownMode::Preserve, true);
        finish_test_host(&original.host).await;
        let expected: Value = serde_json::from_slice(&fs::read("witness").unwrap()).unwrap();
        assert_eq!(owner, "runner");
        assert_eq!(live, id);
        if !cancel {
            assert_eq!(observed["state"], "running");
        }
        assert!(!observed["target"].is_null() && !frame.is_null());
        assert_eq!(expected, json!([allocation, observed["target"], frame]));
        assert_eq!(retired["state"], "deleted");
        assert_eq!(retired["generation"], allocation["generation"]);
    });
}

async fn finish_runner(profile: &Profile, node: Node, id: &str, original: &Allocation) {
    assert_absent(id);
    assert!(!original.group.try_exists().unwrap());
    assert!(jobs(&profile.image).is_empty());
    let stopped = node.shutdown(ShutdownMode::Preserve).await.unwrap();
    assert_stopped(stopped, ShutdownMode::Preserve, true);
    finish_test_host(&original.host).await;
}

async fn recover_runner(
    client: &reqwest::Client,
    address: &str,
    allocation: &Value,
    first: &Value,
    lost: bool,
) {
    let request = async |op: &str| call(client, address, "lost", op).await;
    assert_eq!(request("owner").await, "api");
    assert_eq!(request("allocation").await, *allocation);
    if lost {
        assert_eq!(allocation["state"], "ready");
        verify_lost(client, address, first).await;
    } else {
        assert_eq!(allocation["state"], "deleting");
    }
    assert_eq!(request("charged").await, true);
    assert_eq!(request("retire").await, true);
    let deleted = request("allocation").await;
    assert_eq!(deleted["state"], "deleted");
    assert!(executor::same_child(
        serde_json::from_value(allocation.clone()).unwrap(),
        &serde_json::from_value(deleted.clone()).unwrap()
    ));
    assert_eq!(request("charged").await, false);
    let result = request("result").await;
    if lost {
        assert_eq!(result["execution"]["target"], first["target"]);
        assert_eq!(result["execution"]["state"], "unknown");
        assert_eq!(result["outcome"], "infrastructure_failure");
        assert_eq!(result["logs_complete"], false);
    } else {
        assert!(result.is_null());
    }
    assert_eq!(request("retire").await, true);
    assert_eq!(request("allocation").await, deleted);
    assert_eq!(request("result").await, result);
    // Prove that the recovered host can execute a new command, not just
    // open a container while a stale execution still occupies the spool.
    let next = unread(client, address, "cancel").await;
    assert_ne!(
        next["target"]["container_id"].as_str().unwrap(),
        first["target"]["container_id"]
    );
    assert_eq!(call(client, address, "cancel", "retire").await, true);
    assert_eq!(call(client, address, "cancel", "charged").await, false);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a disposable Linux host with two memory-4 slots"]
async fn exited_jobs_hold_both_output_slots_until_retirement() {
    let directory = tempfile::tempdir().unwrap();
    let profile = Profile::load(sandbox::Resources {
        instance: COMPUTE.instance,
        slots: 2,
        memory_bytes: 2 * COMPUTE.memory_bytes,
    });
    let mut host = profile
        .prepare(directory.path(), native::SCRIPT, false)
        .await;
    profile.attach_engine(&mut host);
    let (node, address) = launch(host).await;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap();
    let request = async |name: &str, action: &str| call(&client, &address, name, action).await;
    let mut retained = Vec::new();
    for (name, channel) in [("spool-out", "stdout"), ("spool-err", "stderr")] {
        admit(&client, &address, name).await;
        let submitted = request(name, "submit").await;
        let id = submitted["target"]["container_id"].as_str().unwrap();
        let allocation = check_profile(id, &profile.image, COMPUTE.instance);
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let view = request(name, "observe").await;
                assert_eq!(view["target"], submitted["target"]);
                if view["state"] == "terminated" {
                    assert_eq!(view["exit_code"], 0);
                    assert_eq!(view["cursor"], 0);
                    assert!(view["position"].as_u64().unwrap() > 0);
                    println!("{name} retained {} frames", view["position"]);
                    break;
                }
                assert_eq!(view["state"], "running");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
        retained.push((name, channel, submitted, allocation));
    }
    // Release compute alone. The parent still owns both unread streams.
    for (_, _, submitted, _) in &retained {
        let id = submitted["target"]["container_id"].as_str().unwrap();
        assert_eq!(docker(&["kill", id]), id);
    }
    let next = "spool-next";
    admit(&client, &address, next).await;
    let refused = async || {
        assert_eq!(
            request(next, "submit").await,
            json!(SandboxFailureKind::Capacity)
        );
        let empty = request(next, "observe").await;
        assert_eq!(empty["revision"], 0);
        assert!(empty["target"].is_null());
    };
    refused().await;
    let logs = tempfile::tempdir().unwrap();
    let mut replacement = None;
    for (name, channel, submitted, allocation) in retained {
        let replay = request(name, "submit").await;
        assert_eq!(replay["target"], submitted["target"]);
        assert_eq!(replay["cursor"], 0);
        let count = replay["position"].as_u64().unwrap();
        let mut total = 0;
        for cursor in 0..count {
            let frame = request(name, &format!("read/{cursor}")).await;
            assert_eq!(frame["channel"], channel);
            let (bytes, ack) = commit_frame(logs.path(), name, cursor + 1, &frame);
            assert!(!bytes.is_empty() && bytes.iter().all(|&b| b == 0));
            total += bytes.len();
            assert_eq!(request(name, &ack).await["sequence"], cursor + 1);
        }
        assert_eq!(total, 6 << 20);
        assert_eq!(request(name, "observe").await["cursor"], count);
        if replacement.is_none() {
            // Even a fully acknowledged spool holds its slot until retirement.
            refused().await;
        }
        assert_eq!(request(name, "charged").await, true);
        assert_eq!(request(name, "retire").await, true);
        assert_absent(submitted["target"]["container_id"].as_str().unwrap());
        assert!(!allocation.group.try_exists().unwrap());
        if replacement.is_none() {
            // Reuse just the released slot. The other stream must stay readable.
            let accepted = request(next, "submit").await;
            let id = accepted["target"]["container_id"].as_str().unwrap();
            let job = check_profile(id, &profile.image, COMPUTE.instance);
            assert_eq!(job.host, allocation.host);
            replacement = Some((id.to_owned(), job));
        }
    }
    let (id, job) = replacement.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while request(next, "observe").await["state"] == "running" {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    let frame = request(next, "read/0").await;
    assert_eq!(frame["data"], STANDARD.encode(b"reused\n"));
    assert_eq!(request(next, "retire").await, true);
    assert_absent(&id);
    assert!(!job.group.try_exists().unwrap());
    stop_local(node, &job.host).await;
}
