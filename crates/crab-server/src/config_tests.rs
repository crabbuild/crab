use super::*;

const CELLS: &str = "\n[cells]\ndata_dir='/var/lib/crab/cells'\nlocal_disk_limit_bytes=34359738368\npeer_advertise='https://127.0.0.1:8789'\npeer_certificate='/run/secrets/crab/peer.crt'\npeer_private_key='/run/secrets/crab/peer.key'\npeer_ca='/run/secrets/crab/peer-ca.crt'\n";

fn local_config(storage_url: &str) -> Config {
    toml::from_str(&format!(
        "listen='127.0.0.1:8788'\nmanagement_listen='127.0.0.1:8789'\n[storage]\nurl='{storage_url}'{CELLS}"
    ))
    .unwrap()
}

const ENROLLMENT: &str = r#"
        release_key = "release"
        server_source = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        catalog = "catalog"
        catalog_signature = "catalog.sig"
        issuer = "issuer"
        approvals = [{ policy = "policy", signature = "policy.sig" }]
        signing_key = "signer"
    "#;

#[test]
fn only_local_enrollment_reserves_sandbox_capacity() {
    let mut config = local_config("s3://bucket/repositories");
    assert_eq!(config.cells.local_action_slots(), 0);
    for (placement, local) in [
        ("", 1),
        ("placement = 'local'\nslots = 2", 2),
        ("placement = 'remote'\nslots = 2", 0),
    ] {
        config.cells.actions_executor =
            Some(toml::from_str(&format!("{ENROLLMENT}{placement}")).unwrap());
        assert_eq!(config.cells.local_action_slots(), local, "{placement}");
    }
    assert!(
        toml::from_str::<ActionsExecutorConfig>(&format!("{ENROLLMENT}placement = 'auto'"))
            .is_err()
    );
}

#[test]
fn actions_slots_stay_within_repository_capacity() {
    let mut config = local_config("s3://bucket/repositories");
    for slots in [0, 1, 2, 3] {
        config.cells.actions_executor = Some(ActionsExecutorConfig {
            slots,
            ..toml::from_str(ENROLLMENT).unwrap()
        });
        assert_eq!(
            validate_cells(&config.cells, config.management_listen, &"a".repeat(40)).is_ok(),
            matches!(slots, 1 | 2)
        );
    }
}

#[test]
fn a_server_needs_one_to_sixty_four_approvals() {
    let mut config = local_config("s3://bucket/repositories");
    let listen = config.management_listen;
    let executor: ActionsExecutorConfig = toml::from_str(ENROLLMENT).unwrap();
    for (count, valid) in [(0, false), (1, true), (64, true), (65, false)] {
        config.cells.actions_executor = Some(ActionsExecutorConfig {
            approvals: vec![executor.approvals[0].clone(); count],
            ..executor.clone()
        });
        let checked = validate_cells(&config.cells, listen, &"a".repeat(40));
        assert_eq!(checked.is_ok(), valid, "{count}");
    }
}

#[test]
fn both_actions_placements_require_the_exact_server_build() {
    let mut config = local_config("s3://bucket/repositories");
    let listen = config.management_listen;
    assert!(validate_cells(&config.cells, listen, "unknown").is_ok());
    for placement in [ActionsPlacement::Local, ActionsPlacement::Remote] {
        for (pin, build, valid) in [
            ("a".repeat(40), "a".repeat(40), true),
            ("a".repeat(40), "b".repeat(40), false),
            ("unknown".into(), "unknown".into(), false),
            ("a".repeat(64), "a".repeat(64), false),
        ] {
            config.cells.actions_executor = Some(ActionsExecutorConfig {
                placement,
                server_source: pin,
                ..toml::from_str(ENROLLMENT).unwrap()
            });
            assert_eq!(
                validate_cells(&config.cells, listen, &build).is_ok(),
                valid,
                "{placement:?} {build}"
            );
        }
    }
}

#[tokio::test]
async fn runner_refuses_missing_enrollment_before_accessing_storage() {
    let config = local_config("s3://bucket/repositories");
    assert!(matches!(
        crate::runner(config).await,
        Err(Error::Config(
            "runner requires a local cells.actions_executor enrollment"
        ))
    ));
}

#[test]
fn signing_region_is_explicit_and_s3_only() {
    for (url, region, valid) in [
        ("s3://bucket/repositories", "eu-central-1", true),
        ("gs://bucket/repositories", "eu-central-1", false),
        ("az://account/container/repositories", "eu-central-1", false),
        ("s3://bucket/repositories", "", false),
        ("s3://bucket/repositories", "bad region", false),
    ] {
        let mut config = local_config(url);
        config.storage.region = Some(region.into());
        assert_eq!(config.validate().is_ok(), valid, "{url} {region:?}");
    }
}

#[test]
fn delegated_lfs_requires_authenticated_s3_and_a_separate_https_origin() {
    let mut config = local_config("s3://bucket/repositories");
    assert!(config.storage.lfs_transfer_origin.is_none());
    config.storage.lfs_transfer_origin = Some("https://objects.example".parse().unwrap());
    assert!(config.validate().is_err());
    config.auth = Some(toml::from_str(
        "issuer='https://identity.example'\nclient_id='browser'\npublic_url='https://git.example'\nstate_key_file='/run/secrets/state'",
    ).unwrap());
    assert!(config.validate().is_ok());
    for origin in [
        "http://objects.example",
        "https://git.example",
        "https://objects.example/path",
        "https://objects.example?query",
        "https://user@objects.example",
    ] {
        config.storage.lfs_transfer_origin = Some(origin.parse().unwrap());
        assert!(config.validate().is_err(), "{origin}");
    }
    config.storage.lfs_transfer_origin = Some("https://objects.example".parse().unwrap());
    config.storage.url = local_config("gs://bucket/repositories").storage.url;
    assert!(config.validate().is_err());
}

#[test]
fn billing_rejects_unqualified_content_listeners() {
    let billing = crate::BillingConfig {
        database_url_file: "/run/secrets/billing/postgres".into(),
        stripe_key_file: "/run/secrets/billing/stripe".into(),
        stripe_webhook_secret_file: "/run/secrets/billing/webhook".into(),
        stripe_account: "acct_fixture".into(),
        public_url: "https://git.example".parse().unwrap(),
    };
    let mut config = local_config("s3://bucket/repositories");
    config.billing = Some(billing);
    config.auth = Some(toml::from_str(
        "issuer='https://identity.example'\nclient_id='browser'\npublic_url='https://git.example'\nstate_key_file='/run/secrets/state'",
    ).unwrap());
    config.s3 = Some(S3Config {
        listen: "127.0.0.1:8790".parse().unwrap(),
        url: None,
    });
    assert!(config.validate().is_ok());
    let mut hub = config.clone();
    hub.huggingface = Some(HuggingFaceConfig {
        listen: "127.0.0.1:8791".parse().unwrap(),
        url: None,
    });
    let mut cdn = config.clone();
    cdn.downloads = Some(DownloadConfig {
        url: "https://downloads.example".parse().unwrap(),
    });
    let mut gateway = config;
    gateway.s3_gateway = Some("/run/crab/s3-gateway.toml".into());
    for unqualified in [hub, cdn, gateway] {
        assert!(matches!(
            unqualified.validate(),
            Err(Error::Config(message)) if message.starts_with("Managed billing requires")
        ));
    }
}

#[test]
fn browser_cdn_requires_a_distinct_https_origin_and_durable_session_key() {
    let config = |url: &str, key: &str| -> Config {
        toml::from_str(&format!(
            "listen='127.0.0.1:8788'\nmanagement_listen='127.0.0.1:8789'\n[storage]\nurl='s3://bucket/repositories'{CELLS}\n[auth]\nissuer='https://identity.example'\nclient_id='browser'\npublic_url='https://git.example'\n{key}\n[downloads]\nurl='{url}'"
        )).unwrap()
    };
    for (url, key, valid) in [
        (
            "https://downloads.example",
            "state_key_file='/run/secrets/state'",
            true,
        ),
        (
            "http://downloads.example",
            "state_key_file='/run/secrets/state'",
            false,
        ),
        (
            "https://git.example",
            "state_key_file='/run/secrets/state'",
            false,
        ),
        (
            "https://downloads.example/path",
            "state_key_file='/run/secrets/state'",
            false,
        ),
        ("https://downloads.example", "", false),
    ] {
        assert_eq!(config(url, key).validate().is_ok(), valid, "{url}");
    }
}

fn repository() -> RepositoryConfig {
    toml::from_str("owner='team'\nname='project'\nbucket='bucket'\nprefix='project'").unwrap()
}

#[test]
fn repository_members_require_an_explicit_known_permission() {
    for member in [
        "'alice'",
        "{subject='alice'}",
        "{subject='alice',name='Alice',access='owner'}",
        "{subject='alice',name='Alice',access='read',extra=true}",
    ] {
        let source = format!(
            "owner='team'\nname='project'\nbucket='bucket'\nprefix='project'\nmembers=[{member}]"
        );
        assert!(toml::from_str::<RepositoryConfig>(&source).is_err());
    }
    let administrator: RepositoryConfig = toml::from_str(
        "owner='team'\nname='project'\nbucket='bucket'\nprefix='project'\nmembers=[{subject='alice',name='Alice',access='admin'}]",
    )
    .unwrap();
    assert_eq!(administrator.members[0].access, RepositoryAccess::Admin);
}

#[test]
fn repository_default_branch_is_short_valid_and_defaults_to_main() {
    let repository_config = repository();
    assert_eq!(repository_config.default_branch, "main");

    for branch in ["", "refs/heads/main", "release..next"] {
        let mut repository = repository();
        repository.default_branch = branch.into();
        assert!(validate_repository(&repository).is_err(), "{branch}");
    }

    let mut repository = repository();
    repository.default_branch = "trunk".into();
    assert!(validate_repository(&repository).is_ok());
}

#[test]
fn storage_root_accepts_each_cloud_provider() {
    for url in [
        "s3://bucket/repositories",
        "gs://bucket/repositories",
        "az://account/container/repositories",
    ] {
        assert!(local_config(url).validate().is_ok(), "{url}");
    }
    for url in [
        "s3://bucket",
        "file:///repositories",
        "https://example.com/repositories",
    ] {
        assert!(local_config(url).validate().is_err(), "{url}");
    }
}

#[test]
fn cell_durability_defaults_to_fleet_and_accepts_object_proof() {
    let config = local_config("s3://bucket/repositories");
    assert_eq!(config.cells.durability, CellDurabilityMode::Fleet);
    let object = CELLS.replace("peer_ca=", "durability='object'\npeer_ca=");
    let config: Config = toml::from_str(&format!(
        "listen='127.0.0.1:8788'\nmanagement_listen='127.0.0.1:8789'\n[storage]\nurl='s3://bucket/repositories'{object}"
    ))
    .unwrap();
    assert_eq!(config.cells.durability, CellDurabilityMode::Object);
}

#[test]
fn github_authentication_requires_a_secret_and_bounded_endpoints() {
    let mut config = local_config("s3://bucket/repositories");
    config.auth = Some(OidcConfig {
        provider: AuthProvider::GitHub,
        issuer: IssuerUrl::new("https://github.com".into()).unwrap(),
        client_id: "github-client".into(),
        public_url: Url::parse("http://127.0.0.1:8788").unwrap(),
        client_secret_file: Some("/run/secrets/github-client".into()),
        state_key_file: None,
        scim_token_file: None,
        github: None,
    });
    assert!(config.validate().is_ok());

    config.auth.as_mut().unwrap().client_secret_file = None;
    assert!(config.validate().is_err());

    let mut config = local_config("s3://bucket/repositories");
    config.auth = Some(OidcConfig {
        provider: AuthProvider::GitHub,
        issuer: IssuerUrl::new("https://github.com".into()).unwrap(),
        client_id: "github-client".into(),
        public_url: Url::parse("http://127.0.0.1:8788").unwrap(),
        client_secret_file: Some("/run/secrets/github-client".into()),
        state_key_file: None,
        scim_token_file: None,
        github: Some(GitHubConfig {
            api_url: "https://api.github.com/api".into(),
            ..GitHubConfig::default()
        }),
    });
    assert!(config.validate().is_err());
}

#[test]
fn import_allowlist_is_exact_lower_case_host_policy() {
    let mut config = local_config("s3://bucket/repositories");
    config.import.allowed_hosts = vec!["github.com".into(), "git.example.internal".into()];
    assert!(config.validate().is_ok());

    for hosts in [
        vec![],
        vec!["GitHub.com".into()],
        vec!["github.com".into(), "github.com".into()],
        vec!["https://github.com".into()],
    ] {
        config.import.allowed_hosts = hosts;
        assert!(config.validate().is_err());
    }
}

#[test]
fn management_listener_is_separate() {
    let mut config = local_config("s3://bucket/repositories");
    config.management_listen = config.listen;
    assert!(config.validate().is_err());
}

#[test]
fn cells_require_absolute_paths_and_the_management_https_endpoint() {
    let valid = local_config("s3://bucket/repositories");
    assert!(valid.validate().is_ok());

    for endpoint in [
        "http://127.0.0.1:8789",
        "https://127.0.0.1:8788",
        "https://127.0.0.1:8789/path",
        "https://user@127.0.0.1:8789",
    ] {
        let mut config = local_config("s3://bucket/repositories");
        config.cells.peer_advertise = Url::parse(endpoint).unwrap();
        assert!(config.validate().is_err(), "{endpoint}");
    }
    let mut config = local_config("s3://bucket/repositories");
    config.cells.data_dir = "relative".into();
    assert!(config.validate().is_err());

    let mut config = local_config("s3://bucket/repositories");
    config.cells.local_disk_limit_bytes = 0;
    assert!(config.validate().is_err());

    let mut config = local_config("s3://bucket/repositories");
    config.cells.peer_tls_server_name = Some("crab-server-peer".into());
    config.set_peer_advertise_host("10.42.3.17").unwrap();
    assert_eq!(
        config.cells.peer_advertise.as_str(),
        "https://10.42.3.17:8789/"
    );
    config.set_peer_advertise_host("2001:db8::17").unwrap();
    assert_eq!(
        config.cells.peer_advertise.as_str(),
        "https://[2001:db8::17]:8789/"
    );
    config.cells.peer_tls_server_name = Some("https://peer.invalid".into());
    assert!(config.validate().is_err());
}

#[test]
fn cell_failure_zone_is_an_optional_bounded_region_label() {
    let mut config = local_config("s3://bucket/repositories");
    config.set_cell_failure_zone(Some("us-west-2a")).unwrap();
    assert_eq!(config.cells.failure_zone.as_deref(), Some("us-west-2a"));

    config.cells.failure_zone = Some("invalid\nzone".into());
    assert!(config.validate().is_err());
}

#[test]
fn repository_members_require_bounded_unique_subjects_and_names() {
    for members in [
        "[{subject='',name='Alice',access='read'}]".into(),
        "[{subject=' alice',name='Alice',access='read'}]".into(),
        format!(
            "[{{subject='{}',name='Alice',access='read'}}]",
            "a".repeat(513)
        ),
        "[{subject='alice',name='',access='read'}]".into(),
        "[{subject='alice',name=' Alice',access='read'}]".into(),
        format!(
            "[{{subject='alice',name='{}',access='read'}}]",
            "a".repeat(161)
        ),
        "[{subject='alice',name='Alice',access='read'},{subject='bob',name='alice',access='write'}]".into(),
    ] {
        let mut repository = repository();
        repository.members = toml::from_str::<RepositoryConfig>(&format!(
            "owner='team'\nname='project'\nbucket='bucket'\nprefix='project'\nmembers={members}"
        ))
        .unwrap()
        .members;
        assert!(validate_repository(&repository).is_err(), "{members}");
    }
}

#[test]
fn protected_branches_are_exact_valid_branch_names() {
    for branches in [
        "[{branch=''}]",
        "[{branch='refs/heads/main'}]",
        "[{branch='release..next'}]",
        "[{branch='main'},{branch='main'}]",
        "[{branch='main',required_approvals=21}]",
        "[{branch='main',required_checks=['']}]",
        "[{branch='main',required_checks=['ci/test','CI/Test']}]",
        "[{branch='main',required_checks=['ci/test', 'ci/test']} ]",
        "[{branch='main',unexpected=true}]",
    ] {
        let source = format!(
            "owner='team'\nname='project'\nbucket='bucket'\nprefix='project'\nprotected_branches={branches}"
        );
        if let Ok(repository) = toml::from_str::<RepositoryConfig>(&source) {
            assert!(validate_repository(&repository).is_err(), "{branches}");
        }
    }
    let repository: RepositoryConfig = toml::from_str(
        "owner='team'\nname='project'\nbucket='bucket'\nprefix='project'\nprotected_branches=[{branch='main',required_approvals=2,required_checks=['ci/test']},{branch='release/v1'}]",
    )
    .unwrap();
    assert!(validate_repository(&repository).is_ok());
    let main = repository
        .protected_branches
        .iter()
        .find(|rule| rule.branch == "main")
        .unwrap();
    assert_eq!(main.required_approvals, 2);
    assert_eq!(main.required_checks, ["ci/test"]);
    assert!(
        !repository
            .protected_branches
            .iter()
            .any(|rule| rule.branch == "Main")
    );
}

#[test]
fn public_listeners_require_identity_and_https() {
    let base = format!(
        "listen='0.0.0.0:8788'\nmanagement_listen='0.0.0.0:8789'\n[storage]\nurl='s3://bucket/repositories'{CELLS}"
    );
    let identity = "\n[auth]\nissuer='https://identity.example/realm'\nclient_id='crab'\npublic_url='https://git.example'\nstate_key_file='/run/secrets/crab/state-key'\n";
    let config: Config = toml::from_str(&base).unwrap();
    assert!(config.validate().is_err());
    let config: Config = toml::from_str(&format!("{base}{identity}")).unwrap();
    assert!(config.validate().is_ok());
    for replacement in [
        "http://git.example",
        "http://127.0.0.1:8788",
        "https://git.example/path",
        "https://user:password@git.example",
        "https://git.example/#fragment",
    ] {
        let config: Config = toml::from_str(&format!(
            "{base}{}",
            identity.replace("https://git.example", replacement)
        ))
        .unwrap();
        assert!(config.validate().is_err(), "{replacement}");
    }
}

#[test]
fn repository_owners_cannot_shadow_global_server_namespaces() {
    for owner in [
        "api",
        "assets",
        "auth",
        "git",
        "-",
        "0190f3c1a2b37000800000000000001a--tables",
        "0190F3C1A2B37000800000000000001A--TABLES",
    ] {
        let repository: RepositoryConfig = toml::from_str(&format!(
            "owner='{owner}'\nname='project'\nbucket='bucket'\nprefix='project'"
        ))
        .unwrap();
        assert!(validate_repository(&repository).is_err(), "{owner}");
    }
}

#[test]
fn repository_triage_role_round_trips_without_becoming_write_access() {
    let mut repo = repository();
    repo.members.push(RepositoryMember {
        subject: "triager".into(),
        name: "Triager".into(),
        access: RepositoryAccess::Triage,
    });
    validate_repository(&repo).unwrap();
    let json = serde_json::to_value(&repo.members).unwrap();
    assert_eq!(json[0]["access"], "triage");
    assert!(
        RepositoryAccess::Read < RepositoryAccess::Triage
            && RepositoryAccess::Triage < RepositoryAccess::Write
    );
}

#[test]
fn outbound_receivers_require_distinct_https_bindings_and_shared_auth() {
    let mut config = local_config("s3://bucket/repositories");
    let destination = WebhookDestination {
        repository: uuid::Uuid::now_v7(),
        url: Url::parse("https://ci.example.test/events").unwrap(),
    };
    config.outbound_webhooks.push(destination.clone());
    assert!(config.validate().is_err());
    config.auth = Some(OidcConfig {
        provider: AuthProvider::Oidc,
        issuer: IssuerUrl::new("https://idp.example.test".into()).unwrap(),
        public_url: Url::parse("http://127.0.0.1:8788").unwrap(),
        client_id: "fixture-client".into(),
        client_secret_file: None,
        state_key_file: Some("/run/secrets/auth-state".into()),
        scim_token_file: None,
        github: None,
    });
    assert!(config.validate().is_ok());
    config.outbound_webhooks.push(destination.clone());
    assert!(config.validate().is_err());
    config.outbound_webhooks.pop();
    for index in 1..MAX_OUTBOUND_WEBHOOKS {
        config.outbound_webhooks.push(WebhookDestination {
            repository: destination.repository,
            url: Url::parse(&format!("https://ci.example.test/receiver/{index}")).unwrap(),
        });
    }
    assert!(config.validate().is_ok());
    config.outbound_webhooks.push(WebhookDestination {
        repository: destination.repository,
        url: Url::parse("https://ci.example.test/extra").unwrap(),
    });
    assert!(config.validate().is_err());
    config.outbound_webhooks.truncate(1);
    for url in [
        "http://ci.example.test/events",
        "https://user@ci.example.test/events",
        "https://ci.example.test/events?key=fixture",
    ] {
        config.outbound_webhooks[0].url = Url::parse(url).unwrap();
        assert!(config.validate().is_err());
    }
}

#[test]
fn hosted_s3_gateway_config_loads_and_keeps_its_own_listeners() {
    use std::os::unix::fs::PermissionsExt as _;

    let directory = tempfile::tempdir().unwrap();
    let secret = directory.path().join("secret");
    std::fs::write(&secret, "gateway-secret-key-for-tests").unwrap();
    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600)).unwrap();
    let gateway = |listen: &str| {
        let path = directory.path().join(format!("gateway-{listen}.toml"));
        std::fs::write(
            &path,
            format!(
                "listen='{listen}'\nmanagement_listen='127.0.0.1:9001'\n[cache]\ndirectory='{}'\nmax_bytes=134217728\n[[credentials]]\naccess_key='hostedkey'\nsecret_key_file='{}'\nprincipal='tester'\n[[repositories]]\nname='demo'\nprovider='s3'\nbucket='storage'\nprefix='gateway/demo'\nmembers=[{{principal='tester',access='write'}}]\n",
                directory.path().join("cache").display(),
                secret.display(),
            ),
        )
        .unwrap();
        path
    };
    let mut config = local_config("s3://bucket/repositories");
    assert!(config.s3_gateway().unwrap().is_none());
    config.s3_gateway = Some(gateway("127.0.0.1:9000"));
    assert_eq!(
        config.s3_gateway().unwrap().map(|gateway| gateway.listen),
        Some("127.0.0.1:9000".parse().unwrap())
    );
    config.s3_gateway = Some(gateway("127.0.0.1:8789"));
    assert!(matches!(config.s3_gateway(), Err(Error::Config(_))));
}

#[test]
fn s3_listener_needs_a_state_key_its_own_port_and_a_root_url() {
    let base = format!(
        "listen='0.0.0.0:8788'\nmanagement_listen='0.0.0.0:8789'\n[storage]\nurl='s3://bucket/repositories'{CELLS}"
    );
    let identity = |state_key: &str| {
        format!(
            "\n[auth]\nissuer='https://identity.example/realm'\nclient_id='crab'\npublic_url='https://git.example'\n{state_key}\n"
        )
    };
    let config = |state_key: &str, s3: &str| -> Config {
        toml::from_str(&format!("{base}{}\n[s3]\n{s3}\n", identity(state_key))).unwrap()
    };
    let key = "state_key_file='/run/secrets/crab/state-key'";
    assert!(config(key, "listen='0.0.0.0:9000'").validate().is_ok());
    assert!(
        config(key, "listen='0.0.0.0:9000'\nurl='https://s3.git.example'")
            .validate()
            .is_ok()
    );
    for (state_key, s3) in [
        ("", "listen='0.0.0.0:9000'"),
        (key, "listen='0.0.0.0:8788'"),
        (key, "listen='0.0.0.0:8789'"),
        (
            key,
            "listen='0.0.0.0:9000'\nurl='https://s3.git.example/path'",
        ),
        (key, "listen='0.0.0.0:9000'\nurl='ftp://s3.git.example'"),
        (
            key,
            "listen='0.0.0.0:9000'\nurl='https://key:secret@s3.git.example'",
        ),
    ] {
        assert!(
            config(state_key, s3).validate().is_err(),
            "{state_key} {s3}"
        );
    }
}

#[test]
fn pipeline_bindings_are_tagged_by_provider_and_unique() {
    let buildkite = format!(
        "organization='acme'\npipeline='crab-ci'\npipeline_id='{}'\ntoken_file='/run/secrets/ci-token'\n",
        uuid::Uuid::from_u128(3),
    );
    let github = "app_id=7\nprivate_key_file='/run/secrets/app.pem'\ninstallation=42\nrepository='acme/ci'\nrepository_id=123\nworkflow=456\n";
    let external = "label='Local CI'\nendpoint='https://ci.example/crab'\njob='checks'\nrevision='2026-12-01'\ntoken_file='/run/secrets/connector'\n";
    let binding = |provider: &str, fields: &str| {
        let control = if provider == "external" {
            String::new()
        } else {
            format!("branch='main'\ncommit='{}'\n", "a".repeat(40))
        };
        format!(
            "\n[[pipelines]]\nprovider='{provider}'\nid='{}'\ncrab_repository='{}'\n{control}{fields}",
            uuid::Uuid::from_u128(1),
            uuid::Uuid::from_u128(2),
        )
    };
    let parse = |pipelines: String| {
        toml::from_str::<Config>(&format!(
            "listen='127.0.0.1:8788'\nmanagement_listen='127.0.0.1:8789'\n[storage]\nurl='s3://bucket/repositories'{CELLS}{pipelines}"
        ))
    };
    let valid = |pipelines: String| {
        let mut config = parse(pipelines).unwrap();
        config.auth = Some(toml::from_str(
            "issuer='https://idp.example/'\nclient_id='crab'\npublic_url='https://crab.example/'\nstate_key_file='/run/secrets/state'",
        ).unwrap());
        config.validate().is_ok()
    };
    // Each provider takes only its own fields.
    for (provider, fields) in [
        ("jenkins", buildkite.as_str()),
        ("buildkite", github),
        ("github_actions", &buildkite),
        ("external", github),
    ] {
        assert!(parse(binding(provider, fields)).is_err(), "{provider}");
    }
    for (provider, fields) in [
        ("buildkite", buildkite.as_str()),
        ("github_actions", github),
        ("external", external),
    ] {
        assert!(valid(binding(provider, fields)), "{provider}");
        assert!(!valid(binding(provider, fields).repeat(2)), "{provider}");
    }
    for (field, invalid) in [
        ("app_id=7", "app_id=0"),
        ("repository='acme/ci'", "repository='acme'"),
        ("repository='acme/ci'", "repository='acme/ci/tools'"),
        (
            "private_key_file='/run/secrets/app.pem'",
            "private_key_file=''",
        ),
    ] {
        let fields = github.replace(field, invalid);
        assert!(!valid(binding("github_actions", &fields)), "{invalid}");
    }
    for (endpoint, expected) in [
        ("http://127.0.0.1:8787", true),
        ("http://ci.example/crab", false),
        ("https://user@ci.example/crab", false),
        ("https://ci.example/crab?token=query", false),
        ("https://ci.example/crab#fragment", false),
    ] {
        let fields = external.replace("https://ci.example/crab", endpoint);
        assert_eq!(valid(binding("external", &fields)), expected, "{endpoint}");
    }
    assert!(!valid(binding(
        "external",
        &external.replace("revision='2026-12-01'", "revision=''")
    )));
}
