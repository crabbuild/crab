use axum::http::{StatusCode, header};
use reqwest::{Client, Method};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;

use super::process::{
    PUBLIC_ORIGIN, ProcessFixture, get_session, git, git_replica, issue_git_token, login,
    provision, run, scim_response, stop,
};
use crate::tests::http::TEST_SCIM_TOKEN;

const REPO: &str = "/api/repos/team/private/refs";

async fn set_active(client: &Client, user: &str, active: bool) {
    let request = client
        .patch(format!("{PUBLIC_ORIGIN}/scim/v2/Users/{user}"))
        .bearer_auth(TEST_SCIM_TOKEN)
        .header(header::CONTENT_TYPE, "application/scim+json")
        .json(&json!({
            "schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"],
            "Operations": [{"op":"replace", "path":"active", "value":active}],
        }));
    let response: Value = scim_response(request)
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response["active"], active);
}

async fn sign_in(client: &Client, access: &str) -> (String, String) {
    let cookie = login(client, PUBLIC_ORIGIN, "/team/private").await;
    let session = get_session(client, PUBLIC_ORIGIN, &cookie).await;
    let request = client
        .request(Method::POST, format!("{PUBLIC_ORIGIN}/api/git-token"))
        .header(header::ORIGIN, PUBLIC_ORIGIN)
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", session["csrf"].as_str().unwrap())
        .json(&json!({"owner":"team", "repository":"private", "access":access}));
    let token = issue_git_token(request).await;
    (cookie, token["token"].as_str().unwrap().to_owned())
}

async fn check_access(
    client: &Client,
    origin: &str,
    credentials: &(String, String),
    expected_head: Option<&str>,
) {
    let (cookie, token) = credentials;
    assert_eq!(
        get_session(client, PUBLIC_ORIGIN, cookie).await["authenticated"],
        expected_head.is_some()
    );
    let response = client
        .get(format!("{PUBLIC_ORIGIN}{REPO}"))
        .header(header::COOKIE, cookie)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let remote = format!("{origin}/git/team/private.git");
    let git = git_replica(token)
        .args(["ls-remote", &remote, "refs/heads/main"])
        .output()
        .await
        .unwrap();
    let lfs = client
        .post(format!("{PUBLIC_ORIGIN}/git/team/private.git/info/lfs/objects/batch"))
        .basic_auth("crab", Some(token))
        .header(header::ACCEPT, "application/vnd.git-lfs+json")
        .header(header::CONTENT_TYPE, "application/vnd.git-lfs+json")
        .json(&json!({"operation":"download","transfers":["basic"],"hash_algo":"sha256","objects":[]}))
        .send()
        .await
        .unwrap();
    match expected_head {
        Some(head) => {
            assert_eq!(
                status,
                StatusCode::OK,
                "repository access on {origin}: {}",
                response.text().await.unwrap()
            );
            assert_eq!(lfs.status(), StatusCode::OK);
            assert_eq!(
                lfs.json::<Value>().await.unwrap(),
                json!({"transfer":"basic","hash_algo":"sha256","objects":[]})
            );
            assert!(git.status.success());
            assert_eq!(
                String::from_utf8(git.stdout).unwrap().trim_end(),
                format!("{head}\trefs/heads/main")
            );
        }
        None => {
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert_eq!(lfs.status(), StatusCode::UNAUTHORIZED);
            assert!(!git.status.success() && git.stdout.is_empty());
            assert_eq!(
                client
                    .get(format!(
                        "{PUBLIC_ORIGIN}/git/team/private.git/info/refs?service=git-upload-pack"
                    ))
                    .basic_auth("crab", Some(token))
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::UNAUTHORIZED
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a built crab-server and an isolated RustFS bucket"]
async fn rustfs_scim_revocation_reaches_both_serving_processes_and_survives_restart() {
    let fixture = ProcessFixture::with_shared_origin("scim").await;
    let client_a = fixture.first.public_client();
    let client_b = fixture.second.public_client();
    let origin_a = &fixture.first.origin;
    let origin_b = &fixture.second.origin;
    let first_process = fixture.start(&fixture.first).await;
    run(fixture
        .command(&fixture.first)
        .args(["cells", "initialize-directory"]))
    .await;
    fixture.prepare_account_audit(&fixture.first).await;
    let second_process = fixture.start(&fixture.second).await;
    provision(&client_a, PUBLIC_ORIGIN, "alice-id").await;
    let bob_id = provision(&client_a, PUBLIC_ORIGIN, "bob-id").await;
    let alice = sign_in(&client_a, "write").await;
    let source = fixture.local.path().join("git");
    run(git()
        .args(["init", "--initial-branch=main", "--object-format=sha1"])
        .arg(&source))
    .await;
    run(git().current_dir(&source).args([
        "-c",
        "user.name=SCIM Fixture",
        "-c",
        "user.email=scim@example.test",
        "commit",
        "--allow-empty",
        "-m",
        "Seed private repository",
    ]))
    .await;
    let head = run(git().current_dir(&source).args(["rev-parse", "HEAD"])).await;
    run(git_replica(&alice.1).current_dir(&source).args([
        "push",
        &format!("{origin_a}/git/team/private.git"),
        "main",
    ]))
    .await;
    *fixture.provider.mode.lock().await = "member".into();
    let bob = sign_in(&client_a, "read").await;
    let replicas = [(&client_a, origin_a), (&client_b, origin_b)];
    for (client, origin) in replicas {
        check_access(client, origin, &bob, Some(&head)).await;
    }

    // Deactivate through the other replica after both have served these credentials.
    set_active(&client_b, &bob_id, false).await;
    for (client, origin) in replicas {
        check_access(client, origin, &bob, None).await;
        check_access(client, origin, &alice, Some(&head)).await;
    }
    stop(second_process).await;
    fixture
        .provider
        .metadata_unavailable
        .store(true, Ordering::SeqCst);
    let metadata_requests = fixture.provider.metadata_requests.load(Ordering::SeqCst);
    let keys_requests = fixture.provider.keys_requests.load(Ordering::SeqCst);
    let second_process = fixture.start(&fixture.second).await;
    check_access(&client_b, origin_b, &bob, None).await;
    check_access(&client_b, origin_b, &alice, Some(&head)).await;

    // Durable credential checks and SCIM continue on the restarted process
    // while provider discovery is unavailable; old credentials stay retired.
    set_active(&client_b, &bob_id, true).await;
    for (client, origin) in replicas {
        check_access(client, origin, &bob, None).await;
        check_access(client, origin, &alice, Some(&head)).await;
    }
    assert_eq!(
        fixture.provider.metadata_requests.load(Ordering::SeqCst),
        metadata_requests
    );
    assert_eq!(
        fixture.provider.keys_requests.load(Ordering::SeqCst),
        keys_requests
    );
    let denied_login = client_b
        .get(format!("{PUBLIC_ORIGIN}/auth/login"))
        .send()
        .await
        .unwrap();
    assert_eq!(denied_login.status(), StatusCode::BAD_GATEWAY);
    assert!(!denied_login.headers().contains_key(header::SET_COOKIE));
    fixture
        .provider
        .metadata_unavailable
        .store(false, Ordering::SeqCst);
    let fresh = sign_in(&client_b, "read").await;
    for (client, origin) in replicas {
        check_access(client, origin, &bob, None).await;
        check_access(client, origin, &fresh, Some(&head)).await;
    }
    stop(second_process).await;
    stop(first_process).await;
}
