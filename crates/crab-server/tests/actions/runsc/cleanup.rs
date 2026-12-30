//! Teardown for disposable Linux test hosts after their last shutdown.
use serde_json::{Value, json};
use std::{process::Command, time::Duration};

pub(crate) fn docker(args: &[&str]) -> String {
    let output = Command::new("docker")
        .args(["--host", "unix:///var/run/docker.sock"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

pub(super) async fn finish_test_host(host: &str) {
    let host = host.to_owned();
    tokio::task::spawn_blocking(move || retire_bridges(&host))
        .await
        .unwrap();
}

fn retire_bridges(host: &str) {
    assert!(host.len() == 64 && host.bytes().all(|c| c.is_ascii_hexdigit()));
    let filter = format!("label=cellule.host={host}");
    // A late helper may appear after the first empty list. Observe through
    // Cellar's ten-second cleanup budget without removing any containers.
    let until = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let remaining = docker(&[
            "ps",
            "--all",
            "--no-trunc",
            "--filter",
            &filter,
            "--format",
            "{{.ID}} {{.State}} {{.Image}}",
        ]);
        assert!(
            remaining.is_empty(),
            "Cellar resources after shutdown: {remaining}"
        );
        if std::time::Instant::now() >= until {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }

    // The SDK retains both bridges for restart. Verify the whole pair
    // before removing either by immutable ID. A changed SDK must fail here.
    let networks = || docker(&["network", "ls", "--no-trunc", "-q", "--filter", &filter]);
    let ids = networks();
    let mut seen = [false; 2];
    for id in ids.lines() {
        assert!(id.len() == 64 && id.bytes().all(|c| c.is_ascii_hexdigit()));
        let [network]: [Value; 1] =
            serde_json::from_str(&docker(&["network", "inspect", id])).unwrap();
        let internal = network["Internal"].as_bool().unwrap();
        let suffix = if internal { "-internal" } else { "" };
        assert_eq!(network["Id"], id);
        assert_eq!(network["Driver"], "bridge");
        assert_eq!(network["Name"], format!("cellule-{}{suffix}", &host[..24]));
        assert_eq!(network["Labels"]["cellule.host"], host);
        assert_eq!(network["Containers"], json!({}));
        let index = usize::from(internal);
        assert!(!seen[index], "duplicate disposable Cellar bridge");
        seen[index] = true;
    }
    assert_eq!(seen, [true, true], "missing disposable Cellar bridge");
    for id in ids.lines() {
        assert_eq!(docker(&["network", "rm", id]), id);
    }
    assert!(networks().is_empty());
}
