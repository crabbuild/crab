use clap::CommandFactory;

use super::*;

#[test]
fn command_line_contract_is_valid() {
    Arguments::command().debug_assert();
}

#[test]
fn billing_collection_defaults_to_status() {
    let arguments = Arguments::try_parse_from([
        "crab-server",
        "--config",
        "server.toml",
        "billing",
        "collection",
    ])
    .unwrap();
    assert!(matches!(
        arguments.command,
        Some(Command::Billing {
            command: BillingCommand::Collection {
                action: CollectionAction::Status
            }
        })
    ));
}

#[test]
fn billing_storage_limits_inspect_or_set_positive_bytes() {
    let payer = uuid::Uuid::now_v7().to_string();
    let base = [
        "crab-server",
        "--config",
        "server.toml",
        "billing",
        "storage",
        "--organization",
        &payer,
    ];
    assert!(Arguments::try_parse_from(base).is_ok());
    for (bytes, valid) in [("1", true), ("0", false), ("-1", false)] {
        assert_eq!(
            Arguments::try_parse_from(base.into_iter().chain(["--max-bytes", bytes])).is_ok(),
            valid
        );
    }
}

#[test]
fn billing_upload_limits_require_both_positive_values_or_neither() {
    let payer = uuid::Uuid::now_v7().to_string();
    let base = [
        "crab-server",
        "--config",
        "server.toml",
        "billing",
        "uploads",
        "--organization",
        &payer,
    ];
    assert!(Arguments::try_parse_from(base).is_ok());
    for (args, valid) in [
        (vec!["--max-concurrent", "1"], false),
        (vec!["--staging-bytes", "10"], false),
        (
            vec!["--max-concurrent", "0", "--staging-bytes", "10"],
            false,
        ),
        (vec!["--max-concurrent", "2", "--staging-bytes", "0"], false),
        (vec!["--max-concurrent", "2", "--staging-bytes", "10"], true),
    ] {
        assert_eq!(
            Arguments::try_parse_from(base.into_iter().chain(args)).is_ok(),
            valid
        );
    }
}

#[test]
fn billing_egress_inspects_or_sets_a_positive_rate() {
    let payer = uuid::Uuid::now_v7().to_string();
    let base = [
        "crab-server",
        "--config",
        "server.toml",
        "billing",
        "egress",
        "--organization",
        &payer,
    ];
    assert!(Arguments::try_parse_from(base).is_ok());
    for (rate, valid) in [
        ("1", true),
        ("0", false),
        ("-1", false),
        ("9223372036854775808", false),
    ] {
        assert_eq!(
            Arguments::try_parse_from(base.into_iter().chain(["--bytes-per-second", rate])).is_ok(),
            valid
        );
    }
}

#[test]
fn delivery_waiver_requires_a_complete_review_or_reads_the_oldest_gap() {
    let organization = uuid::Uuid::now_v7().to_string();
    let attempt = uuid::Uuid::now_v7().to_string();
    let digest = "a".repeat(64);
    let base = [
        "crab-server",
        "--config",
        "server.toml",
        "billing",
        "delivery-waiver",
        "--organization",
        &organization,
        "--period-start",
        "1764547200",
    ];
    let review = [
        "--attempt",
        &attempt,
        "--confirmed-bytes",
        "8192",
        "--audit-digest",
        &digest,
    ];
    assert!(Arguments::try_parse_from(base).is_ok());
    assert!(Arguments::try_parse_from(base.into_iter().chain(review)).is_ok());
    for missing in 0..3 {
        let mut partial = review.to_vec();
        partial.drain(2 * missing..2 * missing + 2);
        assert!(Arguments::try_parse_from(base.into_iter().chain(partial)).is_err());
    }
}

#[test]
fn storage_coverage_accepts_an_audit_manifest_file() {
    let organization = uuid::Uuid::now_v7();
    let id = organization.to_string();
    let arguments = Arguments::try_parse_from([
        "crab-server",
        "--config",
        "server.toml",
        "billing",
        "storage-coverage",
        "--organization",
        &id,
        "--period-start",
        "1764547200",
        "--audit-manifest",
        "audit.json",
    ])
    .unwrap();
    assert!(matches!(arguments.command,
        Some(Command::Billing { command: BillingCommand::StorageCoverage { organization: payer, period_start: 1764547200, audit_manifest: Some(path) } })
        if payer == organization && path == std::path::Path::new("audit.json")
    ));
}

#[test]
fn history_retirement_requires_root_and_retention_count_together() {
    let repository = uuid::Uuid::now_v7();
    let id = repository.to_string();
    let base = [
        "crab-server",
        "--config",
        "server.toml",
        "repository",
        "retire-history",
        "--repository",
        &id,
    ];
    assert!(matches!(Arguments::try_parse_from(base).unwrap().command,
        Some(Command::Repository { command: RepositoryCommand::RetireHistory { repository: candidate, expect_root: None, keep_last: None } })
        if candidate == repository
    ));
    let digest = "a".repeat(64);
    let queue = base
        .into_iter()
        .chain(["--expect-root", digest.as_str(), "--keep-last", "2"]);
    assert!(matches!(Arguments::try_parse_from(queue).unwrap().command,
        Some(Command::Repository { command: RepositoryCommand::RetireHistory { expect_root: Some(root), keep_last: Some(2), .. } }) if root == digest
    ));
    assert!(Arguments::try_parse_from(base.into_iter().chain(["--keep-last", "2"])).is_err());
}

#[test]
fn repository_format_upgrade_requires_only_a_catalog_address() {
    let arguments = Arguments::try_parse_from([
        "crab-server",
        "--config",
        "server.toml",
        "repository",
        "upgrade-format",
        "--owner",
        "team",
        "--name",
        "project",
    ])
    .unwrap();
    assert!(matches!(
        arguments.command,
        Some(Command::Repository {
            command: RepositoryCommand::UpgradeFormat { owner, name }
        }) if owner == "team" && name == "project"
    ));
    for extra in [
        vec![],
        vec!["--name", "project", "--prefix", "another/prefix"],
    ] {
        let mut args = vec![
            "crab-server",
            "--config",
            "server.toml",
            "repository",
            "upgrade-format",
            "--owner",
            "team",
        ];
        args.extend(extra);
        assert!(Arguments::try_parse_from(args).is_err());
    }
}

#[tokio::test]
async fn repository_upgrade_shutdown_awaits_cleanup_after_cancellation() {
    let cancel = tokio_util::sync::CancellationToken::new();
    let (started, observed) = tokio::sync::oneshot::channel();
    let drained = std::cell::Cell::new(false);
    let upgrade = async {
        let _ = started.send(());
        cancel.cancelled().await;
        tokio::task::yield_now().await;
        drained.set(true);
        Err(crab_server::catalog::CatalogError::from(
            crab_remote::checkpoint::CheckpointError::Cancelled,
        ))
    };
    let shutdown = async {
        observed.await.unwrap();
        Ok(())
    };
    let result = repository_upgrade::finish_on_shutdown(upgrade, &cancel, shutdown).await;
    assert!(drained.get());
    assert!(matches!(
        result,
        Err(crab_server::Error::Catalog(
            crab_server::catalog::CatalogError::FormatUpgrade(source)
        )) if matches!(source.as_ref(), crab_remote::checkpoint::CheckpointError::Cancelled)
    ));
}

#[tokio::test]
async fn repository_upgrade_keeps_committed_root_when_signal_observation_fails() {
    let layout = crab_storage::StoreLayout::new(
        crab_storage::Store::new(std::sync::Arc::new(object_store::memory::InMemory::new())),
        "signal-upgrade".into(),
    );
    let root =
        crab_write::capsule_protocol::initialize(&layout, &"7".repeat(64), "refs/heads/main")
            .await
            .unwrap();
    let digest = root.record().digest().to_owned();
    let cancel = tokio_util::sync::CancellationToken::new();
    let upgrade = async {
        cancel.cancelled().await;
        Ok(root)
    };
    let shutdown = async { Err(std::io::Error::other("signal registration unavailable")) };
    let actual = repository_upgrade::finish_on_shutdown(upgrade, &cancel, shutdown)
        .await
        .unwrap();
    assert_eq!(actual.record().digest(), digest);
}

#[test]
fn container_setup_requires_no_config_and_excludes_runtime_commands() {
    assert!(Arguments::try_parse_from(["crab-server", "--container-setup"]).is_ok());
    for args in [
        vec!["crab-server", "--container-setup", "serve"],
        vec![
            "crab-server",
            "--container-setup",
            "--config",
            "server.toml",
        ],
        vec!["crab-server", "serve"],
    ] {
        let accepted = Arguments::try_parse_from(args)
            .ok()
            .is_some_and(|arguments| arguments.validate().is_ok());
        assert!(!accepted);
    }
}

#[test]
fn peer_advertise_host_is_a_global_option() {
    let arguments = Arguments::try_parse_from([
        "crab-server",
        "--config",
        "server.toml",
        "healthcheck",
        "--peer-advertise-host",
        "10.42.3.17",
    ])
    .unwrap();

    assert_eq!(arguments.peer_advertise_host.as_deref(), Some("10.42.3.17"));

    let arguments = Arguments::try_parse_from([
        "crab-server",
        "--config",
        "server.toml",
        "--peer-advertise-host-from-ecs-metadata",
    ])
    .unwrap();
    assert!(arguments.peer_advertise_host_from_ecs_metadata);

    assert!(
        Arguments::try_parse_from([
            "crab-server",
            "--config",
            "server.toml",
            "--peer-advertise-host",
            "10.42.3.17",
            "--peer-advertise-host-from-ecs-metadata",
        ])
        .is_err()
    );
}

#[test]
fn cell_failure_zone_is_a_global_option() {
    let arguments = Arguments::try_parse_from([
        "crab-server",
        "--config",
        "server.toml",
        "serve",
        "--cell-failure-zone",
        "zone-a",
    ])
    .unwrap();

    assert_eq!(arguments.cell_failure_zone.as_deref(), Some("zone-a"));
}

#[test]
fn healthcheck_keeps_readiness_default_and_accepts_explicit_liveness() {
    for (extra, expected) in [(None, false), (Some("--liveness"), true)] {
        let mut args = vec!["crab-server", "--config", "server.toml", "healthcheck"];
        args.extend(extra);
        let arguments = Arguments::try_parse_from(args).unwrap();
        assert!(
            matches!(arguments.command, Some(Command::Healthcheck { liveness }) if liveness == expected)
        );
    }
}

#[test]
fn healthcheck_uses_the_stable_tls_name_against_the_local_listener() {
    let config = crab_server::Config {
        listen: "127.0.0.1:8788".parse().unwrap(),
        management_listen: "0.0.0.0:8789".parse().unwrap(),
        storage: crab_server::StorageConfig {
            #[cfg(feature = "provider-cdn")]
            cdn: Default::default(),
            url: "s3://bucket/root".into(),
            lfs_transfer_origin: None,
            region: None,
        },
        cells: crab_server::CellsConfig {
            agent_executor: None,
            actions_executor: None,
            data_dir: "/var/lib/crab/cells".into(),
            local_disk_limit_bytes: 32 * 1024 * 1024 * 1024,
            peer_advertise: "https://10.42.3.17:8789".parse().unwrap(),
            failure_zone: None,
            peer_tls_server_name: Some("crab-server-peer".into()),
            peer_certificate: "/run/secrets/crab/peer/tls.crt".into(),
            peer_private_key: "/run/secrets/crab/peer/tls.key".into(),
            peer_ca: "/run/secrets/crab/peer/ca.crt".into(),
            quorum: None,
            durability: crab_server::CellDurabilityMode::default(),
        },
        import: crab_server::ImportConfig::default(),
        auth: None,
        downloads: None,
        pipelines: Default::default(),
        notification_email: None,
        agent_profiles: vec![],
        outbound_webhooks: vec![],
        s3_gateway: None,
        s3: None,
        huggingface: None,
        dataset_workers: None,
        billing: None,
    };

    let (url, resolution) = management_target(&config, "/readyz").unwrap();

    assert_eq!(url.as_str(), "https://crab-server-peer:8789/readyz");
    assert_eq!(
        resolution,
        Some(("crab-server-peer".into(), "127.0.0.1:8789".parse().unwrap()))
    );
    let (url, resolution) = management_target(&config, "/healthz").unwrap();
    assert_eq!(url.as_str(), "https://crab-server-peer:8789/healthz");
    assert_eq!(
        resolution,
        Some(("crab-server-peer".into(), "127.0.0.1:8789".parse().unwrap()))
    );
    let (url, resolution) = management_target(&config, "/capacity").unwrap();
    assert_eq!(url.as_str(), "https://crab-server-peer:8789/capacity");
    assert_eq!(
        resolution,
        Some(("crab-server-peer".into(), "127.0.0.1:8789".parse().unwrap()))
    );
    let (url, resolution) = management_target(&config, "/metrics").unwrap();
    assert_eq!(url.as_str(), "https://crab-server-peer:8789/metrics");
    assert_eq!(
        resolution,
        Some(("crab-server-peer".into(), "127.0.0.1:8789".parse().unwrap()))
    );
    let (url, resolution) = management_target(&config, "/internal/organizations/00000000-0000-4000-8000-000000000001/teams?actor=00000000-0000-4000-8000-000000000002").unwrap();
    assert_eq!(
        url.path(),
        "/internal/organizations/00000000-0000-4000-8000-000000000001/teams"
    );
    assert_eq!(
        url.query(),
        Some("actor=00000000-0000-4000-8000-000000000002")
    );
    assert_eq!(
        resolution,
        Some(("crab-server-peer".into(), "127.0.0.1:8789".parse().unwrap()))
    );
}

#[test]
fn cells_runtime_selects_the_native_application() {
    let args =
        Arguments::try_parse_from(["crab-server", "--config", "server.toml", "cells", "runtime"])
            .unwrap();
    assert!(matches!(
        args.command,
        Some(Command::Cells {
            command: CellsCommand::Runtime
        })
    ));
}

#[test]
fn cells_metrics_is_a_private_management_command() {
    let arguments =
        Arguments::try_parse_from(["crab-server", "--config", "server.toml", "cells", "metrics"])
            .unwrap();

    assert!(matches!(
        arguments.command,
        Some(Command::Cells {
            command: CellsCommand::Metrics
        })
    ));
}

#[test]
fn cell_capacity_requires_the_json_contract() {
    let arguments = Arguments::try_parse_from([
        "crab-server",
        "--config",
        "server.toml",
        "cells",
        "capacity",
        "--json",
    ])
    .unwrap();
    assert!(matches!(
        arguments.command,
        Some(Command::Cells {
            command: CellsCommand::Capacity {
                json: true,
                live: false
            }
        })
    ));

    let live = Arguments::try_parse_from([
        "crab-server",
        "--config",
        "server.toml",
        "cells",
        "capacity",
        "--json",
        "--live",
    ])
    .unwrap();
    assert!(matches!(
        live.command,
        Some(Command::Cells {
            command: CellsCommand::Capacity {
                json: true,
                live: true
            }
        })
    ));

    assert!(
        Arguments::try_parse_from([
            "crab-server",
            "--config",
            "server.toml",
            "cells",
            "capacity",
        ])
        .is_err()
    );
}

#[test]
fn cell_status_requires_one_repository_identity() {
    let arguments = Arguments::try_parse_from([
        "crab-server",
        "--config",
        "server.toml",
        "cells",
        "status",
        "--owner",
        "team",
        "--name",
        "repository",
    ])
    .unwrap();
    assert!(matches!(
        arguments.command,
        Some(Command::Cells {
            command: CellsCommand::Status { owner, name }
        }) if owner == "team" && name == "repository"
    ));

    assert!(
        Arguments::try_parse_from([
            "crab-server",
            "--config",
            "server.toml",
            "cells",
            "status",
            "--owner",
            "team",
        ])
        .is_err()
    );
}

#[test]
fn members_file_accepts_stdin_and_preserves_admin_identity() {
    let arguments = Arguments::try_parse_from([
        "crab-server",
        "--config",
        "server.toml",
        "repository",
        "create",
        "--owner",
        "team",
        "--name",
        "project",
        "--prefix",
        "team/project",
        "--members-file",
        "-",
    ])
    .unwrap();
    let Command::Repository {
        command: RepositoryCommand::Create(create),
    } = arguments.command.unwrap()
    else {
        panic!("repository create command was not parsed");
    };
    assert_eq!(
        create.identity.members_file.as_deref(),
        Some(Path::new("-"))
    );

    let members = read_members(
        b"members = [{ subject = 'alice-sub', name = 'Alice', access = 'admin' }]".as_slice(),
    )
    .unwrap();
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].subject, "alice-sub");
    assert_eq!(members[0].access, RepositoryAccess::Admin);
}

#[test]
fn hard_cut_rejects_the_removed_repository_import_command() {
    assert!(
        Arguments::try_parse_from([
            "crab-server",
            "--config",
            "server.toml",
            "cells",
            "import-repository",
            "--owner",
            "team",
            "--name",
            "project",
            "--operation",
            "00000000-0000-0000-0000-000000000001",
        ])
        .is_err()
    );
}

#[test]
fn set_members_command_requires_an_explicit_members_file() {
    let arguments = Arguments::try_parse_from([
        "crab-server",
        "--config",
        "server.toml",
        "repository",
        "set-members",
        "--owner",
        "team",
        "--name",
        "project",
        "--members-file",
        "-",
    ])
    .unwrap();
    let Command::Repository {
        command: RepositoryCommand::SetMembers(update),
    } = arguments.command.unwrap()
    else {
        panic!("repository set-members command was not parsed");
    };

    assert_eq!(update.members_file, Path::new("-"));
}

#[test]
fn authenticated_repository_requires_an_admin_member() {
    let identity = RepositoryIdentity {
        owner: "team".into(),
        name: "project".into(),
        prefix: "team/project".into(),
        description: String::new(),
        members_file: None,
    };

    assert!(matches!(
        identity.members(true),
        Err(crab_server::Error::Config(
            "authenticated repositories require at least one admin member"
        ))
    ));
    assert!(identity.members(false).unwrap().is_empty());
}

#[test]
fn repository_import_recovery_requires_only_configured_storage_and_bounded_input() {
    for command in ["inspect-import-recovery", "abandon-unpublished-import"] {
        let args = [
            "crab-server",
            "--config",
            "server.toml",
            "repository",
            command,
            "--input-file",
            "intent.json",
        ];
        assert!(Arguments::try_parse_from(args).is_ok());
        assert!(Arguments::try_parse_from(&args[..5]).is_err());
        let mut remote = args.to_vec();
        remote.extend(["--url", "s3://another/root"]);
        assert!(Arguments::try_parse_from(remote).is_err());
    }
}

#[tokio::test]
async fn repository_import_recovery_shutdown_drains_before_returning() {
    let cancel = tokio_util::sync::CancellationToken::new();
    let (send, receive) = tokio::sync::oneshot::channel();
    let drained = std::cell::Cell::new(false);
    let operation = async {
        let _ = send.send(());
        cancel.cancelled().await;
        tokio::task::yield_now().await;
        drained.set(true);
        Err::<(), _>(crab_server::Error::Catalog(
            crab_server::catalog::CatalogError::RecoveryCancelled,
        ))
    };
    let result = import_recovery::drain_on_shutdown(operation, &cancel, async {
        receive.await.unwrap();
        Ok(())
    })
    .await;
    assert!(drained.get());
    assert!(result.is_err());
}
