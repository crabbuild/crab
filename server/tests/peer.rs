//! Exercise peer configuration through the server executable without a live cluster.

use std::process::{Command, Output};

fn invoke(endpoint: &str, tls_name: &str, args: &[&str]) -> Output {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("server.toml");
    let mut config: toml::Table =
        toml::from_str(include_str!("../deploy/compose.server.toml")).unwrap();
    let cells = config["cells"].as_table_mut().unwrap();
    cells.insert("peer_advertise".into(), endpoint.into());
    cells.insert("peer_tls_server_name".into(), tls_name.into());
    std::fs::write(&path, toml::to_string(&config).unwrap()).unwrap();

    // Keep discovery offline even when the test runs inside an ECS task.
    Command::new(env!("CARGO_BIN_EXE_crab-server"))
        .env_remove("ECS_CONTAINER_METADATA_URI_V4")
        .arg("--config")
        .arg(path)
        .args(args)
        .output()
        .unwrap()
}

fn runtime(endpoint: &str, tls_name: &str, host: &str) -> Output {
    invoke(
        endpoint,
        tls_name,
        &["cells", "runtime", "--peer-advertise-host", host],
    )
}

#[test]
fn peer_advertise_host_is_a_global_option() {
    const ECS: &str = "--peer-advertise-host-from-ecs-metadata";
    const HOST: &str = "--peer-advertise-host";

    // A bad host must reach the override after subcommand parsing and fail
    // before healthcheck attempts to contact a listener.
    for (args, reason) in [
        (
            &["healthcheck", HOST, "invalid host"][..],
            "peer advertise host",
        ),
        (
            &[ECS, "cells", "runtime"],
            "requires ECS_CONTAINER_METADATA_URI_V4",
        ),
        (
            &[HOST, "10.42.3.17", ECS, "cells", "runtime"],
            "cannot be used with",
        ),
    ] {
        let output = invoke("https://localhost:8789", "crab-server-peer", args);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && error.contains(reason),
            "{args:?}: {error}"
        );
    }
}

#[test]
fn runtime_accepts_node_addresses_with_a_stable_peer_tls_name() {
    for host in ["10.42.3.17", "2001:db8::17"] {
        let output = runtime("https://localhost:8789", "crab-server-peer", host);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["runtime"], "cellar");
    }
}

#[test]
fn runtime_applies_the_peer_host_override() {
    let output = runtime("https://localhost:8789", "crab-server-peer", "invalid host");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && error.contains("peer advertise host"),
        "{error}"
    );
}

#[test]
fn host_override_cannot_hide_an_invalid_peer_endpoint() {
    for endpoint in [
        "http://127.0.0.1:8789",
        "https://127.0.0.1:8788",
        "https://127.0.0.1:8789/path",
        "https://user@127.0.0.1:8789",
    ] {
        let output = runtime(endpoint, "crab-server-peer", "10.42.3.17");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && error.contains("cells.peer_advertise"),
            "{endpoint}: {error}"
        );
    }
}

#[test]
fn runtime_rejects_a_url_in_place_of_a_peer_tls_name() {
    let output = runtime(
        "https://localhost:8789",
        "https://peer.invalid",
        "10.42.3.17",
    );
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && error.contains("cells.peer_tls_server_name"),
        "{error}"
    );
}
