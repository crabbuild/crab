use super::*;
use crate::tests::http::Harness;

async fn commit(h: &Harness, org: Uuid, actor: Uuid, action: Action) {
    let output = h
        .server
        .cells()
        .unwrap()
        .command::<Edit>(
            target(org).unwrap(),
            app::mutation_identity().unwrap(),
            Change { actor, action },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(output, Outcome::Saved));
}

fn private_key() -> String {
    let key = std::process::Command::new("openssl")
        .args(["genpkey", "-algorithm", "RSA"])
        .output()
        .unwrap();
    assert!(key.status.success());
    String::from_utf8(key.stdout).unwrap()
}

#[tokio::test]
async fn github_manifest_binds_discovery_and_saved_targets_to_the_authorizing_owner() {
    let h = Harness::with_pipelines(|_| async { Pipelines::default() }).await;
    let (org, alice, bob) = crate::tests::http::organizations::bootstrap(&h).await;
    let session = h.login().await;
    let pem = private_key();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let handler = move |request: axum::extract::Request| {
        let pem = pem.clone();
        async move {
            let path = request
                .uri()
                .path()
                .strip_prefix("/api.github.com/")
                .unwrap()
                .to_owned();
            let sha = "a".repeat(40);
            Json(match path.as_str() {
                "app-manifests/code/conversions" => {
                    json!({"id":7,"slug":"demo","pem":pem,"client_secret":"unused"})
                }
                "app/installations" => {
                    json!([{"id":8,"app_id":7,"app_slug":"demo","account":{"login":"team"},"permissions":{"actions":"write","checks":"read","contents":"read"}}])
                }
                "app/installations/8/access_tokens" => {
                    let bytes = axum::body::to_bytes(request.into_body(), 2048)
                        .await
                        .unwrap();
                    let input: Value = serde_json::from_slice(&bytes).unwrap();
                    if input["permissions"]["metadata"].is_null() {
                        assert_eq!(input["repository_ids"], json!([42]));
                        assert_ne!(input["permissions"]["actions"], "write");
                    }
                    json!({"token":"fixture-token"})
                }
                "installation/repositories" => json!({"repositories":[
                    {"id":42,"full_name":"team/ci","private":true,"default_branch":"main"},
                    {"id":43,"full_name":"team/public","private":false,"default_branch":"main"}
                ]}),
                "repos/team/ci/commits" => json!([{"sha":sha}]),
                "repos/team/ci/branches" => json!([
                    {"name":"feature/ui","commit":{"sha":"b".repeat(40)}},
                    {"name":"broken","commit":{"sha":"HEAD"}}
                ]),
                path if path == format!("repos/team/ci/commits/{}/check-runs", "b".repeat(40)) => {
                    json!({"total_count":2,"check_runs":[
                        {"id":15,"app":{"id":21,"slug":"other"},"head_sha":"b".repeat(40),"name":"Visual","status":"completed","conclusion":"success"},
                        {"id":16,"app":{"id":22,"slug":"chromatic-com"},"head_sha":"b".repeat(40),"name":"Visual","status":"completed","conclusion":"success"}
                    ]})
                }
                "repos/team/ci/actions/workflows" => {
                    json!({"workflows":[{"id":13,"state":"active","name":"CI"}]})
                }
                path if path == format!("repos/team/ci/commits/{sha}/check-runs") => {
                    json!({"total_count":1,"check_runs":[
                        {"id":14,"app":{"id":13,"slug":"socket-security"},"head_sha":sha,"name":"CI","status":"completed","conclusion":"success"}
                    ]})
                }
                _ => panic!("unexpected GitHub request"),
            })
        }
    };
    let task = tokio::spawn(async move {
        axum::serve(listener, Router::new().fallback(handler))
            .await
            .unwrap()
    });
    deployments::tests::FIXTURE
        .scope(origin, async {
            for provider in [Purpose::GithubActions, Purpose::GithubChecks] {
                let run = |actor, step| exchange(&h.server, org, actor, step);
                let path = format!("/api/organizations/{org}/integrations");
                let mutation = if matches!(provider, Purpose::GithubActions) {
                    let start = run(
                        alice,
                        Step::Register {
                            code: "code".into(),
                            provider,
                        },
                    )
                    .await
                    .unwrap();
                    assert!(!start.to_string().contains("PRIVATE KEY"));
                    let registration = start["state"].as_str().unwrap();
                    assert!(
                        vault::prepare(
                            &h.server,
                            org,
                            bob,
                            vault::Request::Connect {
                                state: registration.into()
                            }
                        )
                        .await
                        .is_err()
                    );
                    vault::Request::Connect {
                        state: registration.into(),
                    }
                } else {
                    let apps = vault::list(&h.server, org).await.unwrap();
                    assert_eq!(apps.len(), 1);
                    vault::Request::Use {
                        id: apps[0].id,
                        expected: 0,
                        provider,
                    }
                };
                let (action, selection) = vault::prepare(&h.server, org, alice, mutation)
                    .await
                    .unwrap();
                if let Some(action) = action {
                    commit(&h, org, alice, action).await;
                }
                let state = selection["state"].as_str().unwrap().to_owned();
                assert!(
                    run(
                        bob,
                        Step::Repositories {
                            state: state.clone()
                        }
                    )
                    .await
                    .is_err()
                );
                let repos = run(
                    alice,
                    Step::Repositories {
                        state: state.clone(),
                    },
                )
                .await
                .unwrap();
                let actions = matches!(provider, Purpose::GithubActions);
                assert_eq!(
                    repos["repositories"].as_array().unwrap().len(),
                    if actions { 1 } else { 2 }
                );
                let select = |id| Step::Choices {
                    state: state.clone(),
                    repository_id: id,
                    github_app: (!actions).then(|| "socket-security".into()),
                    sample_branch: None,
                };
                assert!(run(alice, select(99)).await.is_err());
                let targets = run(alice, select(42)).await.unwrap();
                assert!(!targets.to_string().contains("PRIVATE KEY"));
                let sample = |branch: &str| Step::Choices {
                    state: state.clone(),
                    repository_id: 42,
                    github_app: Some("chromatic-com".into()),
                    sample_branch: Some(branch.to_owned()),
                };
                if actions {
                    assert!(run(alice, sample("feature/ui")).await.is_err());
                } else {
                    assert_eq!(targets["branches"], json!(["main", "feature/ui"]));
                    assert!(run(alice, sample("missing")).await.is_err());
                    let visual = run(alice, sample("feature/ui")).await.unwrap();
                    assert_eq!(visual["sha"], "b".repeat(40));
                    assert_eq!(visual["choices"].as_array().unwrap().len(), 1);
                    let choice = &visual["choices"][0];
                    assert_eq!(choice["id"], 22);
                    let config: vault::Choice = read(
                        &h.server,
                        org,
                        alice,
                        b"setup-choice",
                        choice["grant"].as_str().unwrap(),
                    )
                    .unwrap();
                    let Job::GithubChecks(job) = config.job else {
                        panic!()
                    };
                    assert_eq!(job.github_app.as_deref(), Some("chromatic-com"));
                    assert_eq!(job.check_name, "Visual");
                }
                let grant = targets["choices"][0]["grant"].as_str().unwrap();
                assert!(
                    read::<vault::Choice>(&h.server, org, bob, b"setup-choice", grant).is_err()
                );
                assert!(
                    read::<vault::Choice>(&h.server, Uuid::now_v7(), alice, b"setup-choice", grant)
                        .is_err()
                );
                let config: vault::Choice =
                    read(&h.server, org, alice, b"setup-choice", grant).unwrap();
                if let Job::GithubActions(job) = &config.job {
                    assert_eq!(
                        (
                            job.app_id,
                            job.installation,
                            job.repository_id,
                            job.workflow
                        ),
                        (7, 8, 42, 13)
                    );
                    assert_eq!(job.commit, "a".repeat(40));
                } else {
                    let (_, secret) = vault::resolve(&h.server, org, config.reference)
                        .await
                        .unwrap();
                    let config = Configuration {
                        job: config.job,
                        secret,
                        policies: vec![],
                    };
                    let Source::Results(reader) = config.adapter(&h.server).unwrap() else {
                        panic!()
                    };
                    reader.inspect(Some(&"a".repeat(40))).await.unwrap();
                }
                let response = h
                    .write(
                        Method::POST,
                        &path,
                        &session,
                        json!({"id":Uuid::now_v7(),"name":provider,"setup_grant":grant}),
                    )
                    .await
                    .error_for_status()
                    .unwrap();
                let body: Value = response.json().await.unwrap();
                assert_eq!(body["ci_token"].is_string(), actions);
            }
            let path = format!("/api/organizations/{org}/integrations");
            let catalog = h.json(&path, &session).await;
            let apps = vault::list(&h.server, org).await.unwrap();
            assert_eq!(apps.len(), 1);
            let id = apps[0].id;
            let entries = entries(&h.server, org).await.unwrap();
            assert_eq!(entries.len(), 2);
            for entry in &entries {
                assert_eq!(entry.authorization, Some(id));
                let config = vault::configuration(
                    &h.server,
                    org,
                    entry.id,
                    &entry.revision,
                    entry.authorization,
                )
                .await
                .unwrap();
                assert!(config.secret.contains("PRIVATE KEY"));
                let persisted = h
                    .server
                    .cells()
                    .unwrap()
                    .query::<Encrypted>(target(org).unwrap(), None, entry.id)
                    .await
                    .unwrap()
                    .output
                    .unwrap();
                let plain: Value = decrypt(
                    &super::super::key(&h.server).unwrap(),
                    &aad(org, entry.id, &entry.revision),
                    &persisted,
                )
                .unwrap();
                assert!(plain.get("secret").is_none());
            }
            assert!(!catalog.to_string().contains("PRIVATE KEY"));
            let url = format!("{path}/github/connections");
            let bad = h
                .write(
                    Method::POST,
                    &url,
                    &session,
                    json!({"action":"rotate","id":id,"expected":0,"pem":"invalid"}),
                )
                .await;
            assert!(bad.status().is_client_error());
            let replacement = private_key();
            let (change, _) = vault::prepare(
                &h.server,
                org,
                alice,
                vault::Request::Rotate {
                    id,
                    expected: 0,
                    pem: replacement.clone(),
                },
            )
            .await
            .unwrap();
            commit(&h, org, alice, change.unwrap()).await;
            assert!(
                vault::resolve(&h.server, org, vault::Reference { id, version: 0 })
                    .await
                    .is_err()
            );
            let updated = super::super::entries(&h.server, org).await.unwrap();
            for (before, after) in entries.iter().zip(updated.iter()) {
                assert_eq!(before.revision, after.revision);
                assert_eq!(after.version, before.version + 1);
                let config = vault::configuration(
                    &h.server,
                    org,
                    after.id,
                    &after.revision,
                    after.authorization,
                )
                .await
                .unwrap();
                assert!(config.secret == replacement);
            }
            let remove = |jobs: Vec<Uuid>| {
                h.write(
                    Method::POST,
                    &url,
                    &session,
                    json!({"action":"revoke","id":id,"expected":1,"jobs":jobs}),
                )
            };
            assert_eq!(remove(vec![]).await.status(), reqwest::StatusCode::CONFLICT);
            remove(entries.iter().map(|e| e.id).collect())
                .await
                .error_for_status()
                .unwrap();
            assert!(vault::list(&h.server, org).await.unwrap().is_empty());
            assert!(
                super::super::entries(&h.server, org)
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert!(
                vault::resolve(&h.server, org, vault::Reference { id, version: 1 })
                    .await
                    .is_err()
            );
        })
        .await;
    task.abort();
    h.close().await;
}

#[tokio::test]
async fn adopting_a_dedicated_key_preserves_the_job_but_disallows_individual_replacement() {
    let h = Harness::with_pipelines(|_| async { Pipelines::default() }).await;
    let (org, alice, _) = crate::tests::http::organizations::bootstrap(&h).await;
    let session = h.login().await;
    let path = format!("/api/organizations/{org}/integrations");
    let binding = Uuid::now_v7();
    let pem = private_key();
    let job = json!({"provider":"github_actions","repository":"team/ci","repository_id":42,
        "app_id":7,"installation":8,"workflow":13,"branch":"main","commit":"a".repeat(40)});
    h.write(
        Method::POST,
        &path,
        &session,
        json!({"id":binding,"name":"Original","configuration":{"job":job,"secret":pem}}),
    )
    .await
    .error_for_status()
    .unwrap();
    let before = manage::current(&h.server, org, binding, 0).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let app=Router::new().route("/api.github.com/app/installations",get(|| async {
            Json(json!([{"id":8,"app_id":7,"app_slug":"demo","account":{"login":"team"},"permissions":{"actions":"write","contents":"read"}}]))
        }));
        axum::serve(listener, app).await.unwrap();
    });
    let (action, _) = deployments::tests::FIXTURE
        .scope(
            origin,
            vault::prepare(
                &h.server,
                org,
                alice,
                vault::Request::Adopt {
                    binding,
                    expected: 0,
                },
            ),
        )
        .await
        .unwrap();
    commit(&h, org, alice, action.unwrap()).await;
    let after = manage::current(&h.server, org, binding, 1).await.unwrap();
    assert_eq!(before.revision, after.revision);
    let app = after.authorization.unwrap();
    assert!(
        vault::prepare(
            &h.server,
            org,
            alice,
            vault::Request::Use {
                id: app,
                expected: 0,
                provider: Purpose::GithubChecks
            }
        )
        .await
        .is_err()
    );
    let loaded = vault::configuration(&h.server, org, binding, &after.revision, Some(app))
        .await
        .unwrap();
    assert!(loaded.secret == pem);
    assert_eq!(serde_json::to_value(loaded.job).unwrap(), job);
    let response = h
        .write(
            Method::PUT,
            &format!("{path}/{binding}"),
            &session,
            json!({"expected":1,"name":"Original","secret":pem}),
        )
        .await;
    assert!(response.status().is_client_error());
    task.abort();
    h.close().await;
}
