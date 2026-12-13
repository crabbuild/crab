//! Disposable node configuration shared by the local and split-role probes.
use super::*;

struct Profile {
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
                    | "CELLAR_CELL_ID"
                    | "CELLAR_CELL_CLASS"
                    | "CELLAR_NODE_ID"
            ),
            "unexpected job environment"
        );
    }
}

impl Profile {
    fn load() -> Self {
        assert!(cfg!(target_os = "linux"));
        let runtimes: Value =
            serde_json::from_str(&docker(&["info", "--format", "{{json .Runtimes}}"])).unwrap();
        assert!(
            runtimes.get("runsc").is_some(),
            "runsc registration required"
        );
        assert_eq!(
            runtimes["runsc"]["runtimeArgs"],
            json!(["--overlay2=root:self,size=134217728"]),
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
        Self { image, fence }
    }

    async fn prepare(&self, path: &Path, name: &str, stall_start: bool) -> native::Prepared {
        let Self { image, fence } = self;
        let configuration = format!(
            "native_with_executions|{image}|{fence}|runsc|basic|internal|2|1073741824|root:self,size=134217728"
        );
        let configuration_digest = digest(configuration.as_bytes());
        let executor =
            Arc::new(ChildExecutor::native_with_executions(configuration_digest).unwrap());
        let app = Arc::new(App(if stall_start {
            Arc::new(StalledStart(executor))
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
        host.config.runtime.handler_budget = Duration::from_secs(10);
        host
    }

    fn attach_engine(&self, host: &mut native::Prepared) {
        let Self { image, fence } = self;
        let native::Prepared {
            services, graph, ..
        } = host;
        services.containers = Some(cellar::container::EngineOptions {
            // Two class slots allow the host memory reservation alone to refuse a second job.
            capacity: Some(cellar::container::CapacityLimits::new(2, 1 << 30).unwrap()),
            socket: "/var/run/docker.sock".into(),
            namespace: None,
            runtime: None,
            dns: Vec::new(),
            network_helper: None,
        });
        graph.primary.containers = vec![cellar::container::ContainerSpec {
            class_name: "Sandbox".into(),
            image: image.clone(),
            instance_type: Some("basic".into()),
            max_instances: Some(2),
            runtime: Some("runsc".into()),
            exposed_ports: Vec::new(),
        }];
        graph.primary.fence_image = Some(fence.clone());
    }
}

async fn launch(host: native::Prepared) -> (Node, String) {
    let node = Node::start(host.config, host.services, host.graph, host.applications)
        .await
        .unwrap();
    (node, host.url)
}

pub(super) async fn start(path: &Path, stall_start: bool) -> (Node, String, String) {
    let profile = Profile::load();
    let mut host = profile.prepare(path, native::SCRIPT, stall_start).await;
    profile.attach_engine(&mut host);
    let (node, address) = launch(host).await;
    (node, address, profile.image)
}

fn fleet(
    host: &mut native::Prepared,
    bucket: &cellar::bucket::Bucket,
    core: &tokio::runtime::Runtime,
) {
    let native::Prepared {
        config, services, ..
    } = host;
    config.actor.lease_ttl_ms = 5000;
    config.startup.recovery_retry_backoff = Duration::from_millis(config.actor.lease_ttl_ms);
    config.actor.core.operation_deadline_ms = Some(15_000);
    config.maintenance.fleet_sample_period = Duration::from_millis(50);
    config.maintenance.wake_period = Duration::from_millis(100);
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
            flush_interval: Duration::ZERO,
            compaction: None,
            ..Default::default()
        },
        log_transport: Arc::new(SignedPeerTransport::from_clients(
            services.peer_http.clone(),
            services.peer_http.clone(),
            services.peer_auth.clone(),
        )),
        log: LogOptions {
            record_publish_timeout: Duration::from_secs(3),
            ..Default::default()
        },
        fleet_durability: true,
    });
}

#[test]
fn api_routes_to_runner_and_retires_at_capacity() {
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
        let profile = Profile::load();
        let bucket = cellar::bucket::Bucket::open_dev(&root.join("fleet.sqlite")).unwrap();
        let mut runner = profile.prepare(&root.join("runner"), "runner", false).await;
        let mut api = profile.prepare(&root.join("api"), "api", false).await;
        fleet(&mut runner, &bucket, &core);
        fleet(&mut api, &bucket, &core);
        profile.attach_engine(&mut runner);
        assert!(api.services.containers.is_none());
        assert!(api.graph.primary.containers.is_empty());
        let (runner, _) = launch(runner).await;
        let (api, address) = launch(api).await;
        let client = reqwest::Client::new();
        admit(&client, &address, "lost").await;
        let id = jobs(&profile.image);
        assert_eq!(id.len(), 64);
        let allocation = super::profile(&id, &profile.image);
        assert_eq!(
            docker(&[
                "inspect",
                "--format",
                r#"{{index .Config.Labels "cellar.node"}}"#,
                &id
            ]),
            "runner"
        );
        assert_eq!(
            call(&client, &address, "node", "open").await,
            json!(SandboxFailureKind::Capacity)
        );
        assert_eq!(jobs(&profile.image), id);
        assert_eq!(call(&client, &address, "lost", "retire").await, true);
        assert_absent(&id);
        assert!(!allocation.group.try_exists().unwrap());
        println!("API routed {id} to runner and retired it at capacity");
        let logs = tempfile::tempdir().unwrap();
        let result = exercise(&client, &address, "node", &profile.image, logs.path()).await;
        shutdown(api, ShutdownMode::Preserve).await;
        shutdown(runner, ShutdownMode::Preserve).await;
        finish_test_host(&allocation.host).await;
        result.expect("node: expected output before exit");
    });
}
