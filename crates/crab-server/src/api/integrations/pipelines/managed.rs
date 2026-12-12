use base64::{Engine as _, engine::general_purpose::STANDARD};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use serde::{Deserialize, Serialize};

use super::*;
use crate::config::{BuildkiteJob, ExternalJob, GitHubActionsJob};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::api::integrations) struct Setup {
    id: Uuid,
    name: String,
    reviewer: Option<Reviewer>,
    configuration: Configuration,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Configuration {
    job: Job,
    secret: String,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "provider", rename_all = "snake_case")]
enum Job {
    GithubActions(GitHubActionsJob),
    Buildkite(BuildkiteJob),
    External(ExternalJob),
}

impl Configuration {
    fn adapter(&self, server: &Server) -> Result<Box<dyn Adapter>> {
        let invalid = Error::Invalid("Invalid pipeline settings or provider credential");
        match &self.job {
            Job::GithubActions(job) if job.valid() && self.secret.len() <= 16 * 1024 => {
                github::GitHubActions::from_pem(job, self.secret.as_bytes())
                    .map(|a| Box::new(a) as Box<dyn Adapter>)
                    .map_err(|_| invalid)
            }
            Job::Buildkite(job) if job.valid() && http::valid_token(&self.secret) => {
                buildkite::Buildkite::new(job, self.secret.clone())
                    .map(|a| Box::new(a) as Box<dyn Adapter>)
                    .map_err(|_| invalid)
            }
            Job::External(job) if job.valid() && http::valid_token(&self.secret) => {
                let policy = server
                    .webhook_sender
                    .as_ref()
                    .ok_or(Error::CellContract("Outbound policy unavailable"))?;
                policy.validate_managed_url(job.endpoint.as_str())
                    .map_err(|_| Error::Invalid("Use a public HTTPS connector endpoint without credentials, query or fragment"))?;
                let client = http::managed_client(policy.allow_private_http())
                    .map_err(|_| Error::CellContract("Connector client unavailable"))?;
                Ok(Box::new(external::External::new(
                    job,
                    self.secret.clone(),
                    client,
                )))
            }
            _ => Err(invalid),
        }
    }
}

fn encryption_key(server: &Server) -> Result<[u8; 32]> {
    let root = shared_key(server).ok_or(Error::Invalid(
        "CI connections require a shared authentication state key",
    ))?;
    Ok(blake3::derive_key(
        "crab repository CI configuration encryption v1",
        root,
    ))
}

fn aad(repo: Uuid, id: Uuid, revision: &[u8; 32]) -> Vec<u8> {
    [repo.as_bytes().as_slice(), id.as_bytes(), revision].concat()
}

pub(in crate::api::integrations) async fn configure(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(key): Path<(String, String)>,
    Json(input): Json<Setup>,
) -> Result<Json<Value>> {
    let repo = admin(&server, &principal, &key)?;
    require_admin(&server, &principal, &repo).await?;
    let key = encryption_key(&server)?;
    let adapter = input.configuration.adapter(&server)?;
    let bytes = serde_json::to_vec(&input.configuration)?;
    // A retry reuses its connection ID. Compare the entire request, including
    // its credential, independently of the randomized encryption nonce.
    let revision = *blake3::keyed_hash(
        &blake3::derive_key("crab CI configuration identity v1", &key),
        &bytes,
    )
    .as_bytes();
    let nonce: [u8; 24] = rand::random();
    let ciphertext = XChaCha20Poly1305::new((&key).into())
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: &bytes,
                aad: &aad(repo.id, input.id, &revision),
            },
        )
        .map_err(|_| Error::CellContract("Could not encrypt CI configuration"))?;
    let sealed = STANDARD.encode([nonce.as_slice(), &ciphertext].concat());
    let row = stored::Connection {
        id: input.id,
        name: input.name,
        credential: input.id,
        pipeline: cell::Pipeline {
            provider: adapter.provider(),
            binding: input.id,
            revision,
            reviewer: input.reviewer,
        },
        managed_label: Some(adapter.label()),
    };
    let routed = app::repository_cell(&server, &repo)?;
    let outcome = app::command_output(
        routed
            .client
            .command::<stored::Configure>(routed.target, app::mutation_identity()?, (row, sealed))
            .await,
    )?;
    super::super::changed(&server, &repo, outcome)
}

pub(super) async fn adapter(
    server: &Server,
    repo: &Repository,
    row: &stored::Connection,
) -> Result<Option<Box<dyn Adapter>>> {
    let routed = app::repository_cell(server, repo)?;
    let Some(sealed) = app::query_output(
        routed
            .client
            .query::<stored::Configuration>(routed.target, None, row.id)
            .await,
    )?
    else {
        return Ok(None);
    };
    let unreadable = || Error::CellContract("Could not read the stored CI configuration");
    let bytes = STANDARD.decode(sealed).map_err(|_| unreadable())?;
    let (nonce, ciphertext) = bytes.split_at_checked(24).ok_or_else(unreadable)?;
    let key = encryption_key(server)?;
    let plaintext = XChaCha20Poly1305::new((&key).into())
        .decrypt(
            XNonce::from_slice(nonce),
            Payload {
                msg: ciphertext,
                aad: &aad(repo.id, row.id, &row.pipeline.revision),
            },
        )
        .map_err(|_| unreadable())?;
    let config: Configuration = serde_json::from_slice(&plaintext).map_err(|_| unreadable())?;
    config.adapter(server).map(Some)
}

#[cfg(test)]
mod tests {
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
            assert_eq!(saved["connection"]["pipeline"]["label"], adapter.label());
            let stored = async || {
                app::query_output(
                    cell.client
                        .query::<stored::Configuration>(cell.target, None, id)
                        .await,
                )
                .unwrap()
            };
            let ciphertext = STANDARD.decode(stored().await.unwrap()).unwrap();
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
}
