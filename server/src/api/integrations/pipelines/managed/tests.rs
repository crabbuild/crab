use super::*;
use crate::tests::http::Harness;
use reqwest::Method;

#[tokio::test]
async fn saved_jobs_replay_only_with_the_same_credential_and_disconnect_atomically() {
    let h = Harness::with_pipelines(|_| async { Pipelines::default() }).await;
    let session = h.login().await;
    let repo = &h.server.repositories.values()[0];
    let cell = app::repository_cell(&h.server, repo).unwrap();
    let key = std::process::Command::new("openssl")
        .args([
            "genpkey",
            "-algorithm",
            "RSA",
            "-pkeyopt",
            "rsa_keygen_bits:2048",
        ])
        .output()
        .unwrap();
    assert!(key.status.success());
    let pem = String::from_utf8(key.stdout).unwrap();
    let settings = super::super::tests::SETTINGS;
    let path = format!("{settings}/configure");
    for (job, secret) in [
        (
            json!({"provider":"github_actions", "repository":"org/ci", "repository_id":123,
            "workflow":456, "app_id":7, "installation":42, "branch":"main","commit":"a".repeat(40)}),
            pem.as_str(),
        ),
        (
            json!({"provider":"buildkite","organization":"org","pipeline":"ci","pipeline_id":Uuid::now_v7(),
            "branch":"main","commit":"a".repeat(40)}),
            "fixture-provider-secret",
        ),
    ] {
        let id = Uuid::now_v7();
        let input = json!({"id":id,"name":"CI","configuration":{"job":job,"secret":secret}});
        let save = async |input| h.write(Method::POST, &path, &session, input).await;
        let saved: Value = save(input.clone())
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let repeated: Value = save(input.clone())
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(saved == repeated, "Replay must return the same credentials");
        let mut file = input.clone();
        file["configuration"]["job"]["token_file"] = json!("/operator/secret");
        assert!(save(file).await.status().is_client_error());
        let mut changed_secret = input.clone();
        changed_secret["configuration"]["secret"] = if secret == pem {
            json!(format!("{secret}\n"))
        } else {
            json!("replacement-fixture-token")
        };
        assert_eq!(save(changed_secret).await.status(), StatusCode::CONFLICT);
        let mut changed = input;
        changed["configuration"]["job"]["commit"] = json!("b".repeat(40));
        assert_eq!(save(changed).await.status(), StatusCode::CONFLICT);
        let rows = connections(&h.server, repo).await.unwrap();
        let adapter = adapter(&h.server, repo, &rows[0]).await.unwrap().unwrap();
        assert_eq!(saved["connection"]["pipeline"]["label"], adapter.label(&[]));
        let stored = async || {
            app::query_output(
                cell.client
                    .query::<stored::Configuration>(cell.target, None, id)
                    .await,
            )
            .unwrap()
        };
        let saved = stored().await.unwrap();
        let target: Target<Job> = decrypt(
            &encryption_key(&h.server).unwrap(),
            &aad(repo.id, id, &rows[0].pipeline.revision),
            &saved.job,
        )
        .unwrap();
        assert!(target.authorization.is_some());
        let ciphertext = STANDARD.decode(saved.credential.unwrap()).unwrap();
        assert!(
            !ciphertext
                .windows(secret.len())
                .any(|part| part == secret.as_bytes())
        );
        assert!(
            !h.json(settings, &session)
                .await
                .to_string()
                .contains(secret)
        );
        h.write(
            Method::POST,
            settings,
            &session,
            json!({"kind":"disconnect","id":id,"expected":id}),
        )
        .await
        .error_for_status()
        .unwrap();
        assert!(stored().await.is_none());
    }
    h.close().await;
}
