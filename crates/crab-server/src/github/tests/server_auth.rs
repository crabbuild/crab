//! Exercise the CLI against expiring, revoked, restricted and Git-only credentials.
use super::*;
use std::{path::Path, process::Stdio};
use tokio::io::AsyncWriteExt;

struct Cli<'a> {
    home: &'a Path,
    host: &'a str,
    secrets: Vec<&'a str>,
}

impl Cli<'_> {
    async fn run(&self, args: &[&str], input: &str, trust: bool, code: i32) -> String {
        let binary =
            std::env::var_os("CRAB_TEST_CLI").expect("set CRAB_TEST_CLI to the crab binary");
        assert!(Path::new(&binary).is_absolute());
        let mut cmd = tokio::process::Command::new(binary);
        cmd.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", self.home)
            .env("USERPROFILE", self.home)
            .env("CRAB_NO_KEYCHAIN", "1")
            .env("TMPDIR", self.home)
            .current_dir(self.home.join("project"))
            .args(["--log-level", "trace"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if trust {
            cmd.env("SSL_CERT_FILE", self.home.join("ca.crt"));
        }
        let mut child = cmd.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .await
            .unwrap();
        let out =
            tokio::time::timeout(std::time::Duration::from_secs(45), child.wait_with_output())
                .await
                .unwrap()
                .unwrap();
        let stdout = String::from_utf8(out.stdout).unwrap();
        let stderr = String::from_utf8(out.stderr).unwrap();
        for secret in &self.secrets {
            assert!(
                !stdout.contains(secret) && !stderr.contains(secret),
                "credential exposed in CLI output"
            );
        }
        assert_eq!(out.status.code(), Some(code), "{args:?} {stderr} {stdout}");
        stdout
    }

    async fn login(&self, token: &str, trust: bool, code: i32) {
        self.run(
            &[
                "auth",
                "login",
                "--hostname",
                self.host,
                "--with-token",
                "--json",
            ],
            token,
            trust,
            code,
        )
        .await;
    }

    async fn check(&self, args: &[&str], code: i32) -> String {
        self.run(args, "", true, code).await
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires CRAB_TEST_CLI and openssl"]
async fn server_login_lifecycle() {
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path();
    std::fs::create_dir(home.join("project")).unwrap();
    std::fs::write(
        home.join("project/.env"),
        format!("SSL_CERT_FILE={}\n", home.join("ca.crt").display()),
    )
    .unwrap();
    let h = rooted().await;
    // Keep browser login and the development identity provider on loopback HTTP.
    // Only CLI connections go through the TLS relay.
    let upstream = h.origin.strip_prefix("http://").unwrap().parse().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let acceptor = https::certificates(home);
    let relay = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                if let Ok(stream) = acceptor.accept(stream).await {
                    let _ = https::relay(stream, upstream).await;
                }
            });
        }
    });
    let expired = h.expired_personal_token().await;
    let (cookie, pat) = alice(&h).await;
    let inventory = h.json("/api/personal-access-tokens", &cookie).await;
    let id = inventory["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["expired"] == false)
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let restricted = token(&h, &cookie, &["read:org"]).await;
    let git: Value = h
        .write(
            Method::POST,
            "/api/git-token",
            &cookie,
            json!({"owner":"team","repository":"private","access":"read"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let git = git["token"].as_str().unwrap();
    let host = address.as_str();
    let cli = Cli {
        home,
        host,
        secrets: vec![&expired, &pat, &restricted, git],
    };
    cli.login(&pat, false, 5).await;
    cli.login(&pat, true, 0).await;
    cli.login(&format!("{pat}\n{pat}"), true, 6).await;
    cli.login(&"a".repeat(8193), true, 6).await;
    for invalid in [git, &expired, &format!("{pat}0")] {
        cli.login(invalid, true, 7).await;
    }
    let status = ["auth", "status", "--json"];
    let viewer: Value = serde_json::from_str(&cli.check(&status, 0).await).unwrap();
    assert_eq!(viewer["schema"], "server.auth.status");
    assert_eq!(viewer["data"]["host"], host);
    assert_eq!(viewer["data"]["login"], "alice");
    assert_eq!(
        viewer["data"]["scopes"],
        json!(["repo", "read:org", "gist"])
    );
    let protected = std::fs::read(home.join(".config/crab/server/accounts-v1.enc")).unwrap();
    assert!(
        !protected
            .windows(pat.len())
            .any(|part| part == pat.as_bytes())
    );
    let user: Value = serde_json::from_str(&cli.check(&["api", "user"], 0).await).unwrap();
    assert_eq!(viewer["data"]["login"], user["login"]);
    let query = r#"{"query":"query { viewer { login } }"}"#;
    let response: Value = serde_json::from_str(
        &cli.run(&["api", "graphql", "--input", "-"], query, true, 0)
            .await,
    )
    .unwrap();
    assert_eq!(response["data"]["viewer"]["login"], "alice");
    let bad_query = r#"{"query":"query { viewer { unknownField } }"}"#;
    assert!(
        cli.run(&["api", "graphql", "--input", "-"], bad_query, true, 8)
            .await
            .is_empty()
    );
    cli.check(&["auth", "status", "--hostname", "127.0.0.1:1"], 7)
        .await;
    let private = ["api", "repos/team/private"];
    let catalog = h.server.catalog().unwrap();
    catalog
        .mark_cell_ready(h.server.repositories.values()[0].id)
        .await
        .unwrap();
    h.server
        .install_catalog(catalog.load().await.unwrap().0)
        .await
        .unwrap();
    cli.check(&private, 0).await;
    cli.login(&restricted, true, 0).await;
    cli.check(&private, 1).await;
    cli.login(&pat, true, 0).await;
    cli.check(&private, 0).await;
    let revoked = h
        .write(
            Method::DELETE,
            &format!("/api/personal-access-tokens/{id}"),
            &cookie,
            json!({}),
        )
        .await;
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    cli.check(&status, 7).await;
    cli.check(&private, 7).await;
    cli.login(&restricted, true, 0).await;
    cli.check(&["auth", "logout"], 0).await;
    cli.check(&status, 7).await;
    cli.login(&restricted, true, 0).await;
    let auth = h.server.auth.as_ref().unwrap();
    let state = auth.account_state("alice-id").await.unwrap();
    auth.set_account_suspended([1; 32], "alice-id", state.revision, true)
        .await
        .unwrap();
    cli.check(&status, 7).await;
    relay.abort();
    h.close().await;
    cli.run(&["auth", "logout"], "", false, 0).await;
    cli.check(&status, 7).await;
}
