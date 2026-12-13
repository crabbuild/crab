use base64::{Engine as _, engine::general_purpose::STANDARD};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use serde::{Deserialize, Serialize};

use super::*;
use crate::config::{BuildkiteJob, ExternalJob, GitHubActionsJob};

pub(in crate::api::integrations) mod organization;

#[derive(Deserialize, Serialize)]
pub(super) struct Resource {
    pub id: u64,
    pub name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::api::integrations) struct Setup<T = String> {
    id: Uuid,
    name: String,
    reviewer: Option<Reviewer>,
    configuration: Configuration<T>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Configuration<T = String> {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    policies: Vec<String>,
    job: Job,
    secret: T,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Target<T> {
    authorization: Option<Uuid>,
    job: T,
    policies: Vec<String>,
}

fn credential_key(key: &[u8; 32]) -> [u8; 32] {
    blake3::derive_key("crab CI credential vault v2", key)
}

// Bind retries to the originally supplied secret without using a stable,
// cross-job token fingerprint as a public identifier.
fn credential_id(key: &[u8; 32], scope: Uuid, id: Uuid, secret: &str) -> Uuid {
    let mut hash = blake3::Hasher::new_keyed(&credential_key(key));
    hash.update(scope.as_bytes())
        .update(id.as_bytes())
        .update(secret.as_bytes());
    let mut bytes = [0; 16];
    hash.finalize_xof().fill(&mut bytes);
    Uuid::from_bytes(bytes)
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "provider", rename_all = "snake_case")]
enum Job {
    Vercel(deployments::Vercel),
    Netlify(deployments::Netlify),
    CloudflarePages(deployments::CloudflarePages),
    Render(deployments::Render),

    Sonarqube(sonar::Job),
    Codecov(results::Codecov),
    Circleci(workflows::Circle),
    Bitrise(workflows::Bitrise),
    GithubChecks(results::GithubChecks),
    GitlabStatus(results::GitlabStatus),
    GithubActions(GitHubActionsJob),
    Buildkite(BuildkiteJob),
    External(ExternalJob),
    Gitlab(gitlab::Job),
    AzurePipelines(azure::Job),
}

pub(super) enum Source {
    Pipeline(Box<dyn Adapter>),
    Results(results::Reader),
}

impl Source {
    fn provider(&self) -> Provider {
        match self {
            Self::Pipeline(adapter) => adapter.provider(),
            Self::Results(reader) => reader.provider(),
        }
    }

    fn label(&self, policies: &[String]) -> String {
        let mut label = match self {
            Self::Pipeline(adapter) => adapter.label(),
            Self::Results(reader) => reader.label(),
        };
        for policy in policies.iter().filter_map(|id| stored::policies::find(id)) {
            label.push_str(" · ");
            label.push_str(policy.name);
        }
        label
    }
}

impl Configuration {
    fn adapter(self, server: &Server) -> Result<Source> {
        let invalid = Error::Invalid("Invalid pipeline settings or provider credential");
        let read =
            |source, secret| results::Reader::new(server, source, secret).map(Source::Results);
        let deployment = |target, secret| read(results::Source::Deployment(target), secret);
        let pipeline: Box<dyn Adapter> = match self.job {
            Job::Vercel(job) => return deployment(deployments::Target::Vercel(job), self.secret),
            Job::Netlify(job) => return deployment(deployments::Target::Netlify(job), self.secret),
            Job::CloudflarePages(job) => {
                return deployment(deployments::Target::CloudflarePages(job), self.secret);
            }
            Job::Render(job) => return deployment(deployments::Target::Render(job), self.secret),
            Job::Sonarqube(job) => return read(results::Source::Sonar(job), self.secret),
            Job::Circleci(job) => return read(results::Source::Circle(job), self.secret),
            Job::Bitrise(job) => return read(results::Source::Bitrise(job), self.secret),
            Job::Codecov(job) => return read(results::Source::Codecov(job), self.secret),
            Job::GithubChecks(job) => return read(results::Source::Github(job), self.secret),
            Job::GitlabStatus(job) => return read(results::Source::Gitlab(job), self.secret),
            Job::Gitlab(job) => Box::new(gitlab::GitLab::new(job, self.secret)?),
            Job::AzurePipelines(job) => Box::new(azure::Azure::new(job, self.secret)?),
            Job::GithubActions(job) if job.valid() && self.secret.len() <= 16 * 1024 => Box::new(
                github::GitHubActions::from_pem(&job, self.secret.as_bytes())
                    .map_err(|_| invalid)?,
            ),
            Job::Buildkite(job) if job.valid() && http::valid_token(&self.secret) => {
                Box::new(buildkite::Buildkite::new(&job, self.secret).map_err(|_| invalid)?)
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
                Box::new(external::External::new(&job, self.secret, client))
            }
            _ => return Err(invalid),
        };
        Ok(Source::Pipeline(pipeline))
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

fn aad(repo: Uuid, id: Uuid, revision: &[u8]) -> Vec<u8> {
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
    let policies = input.configuration.policies.clone();
    let key = encryption_key(&server)?;
    let secret = &input.configuration.secret;
    let authorization =
        (!secret.is_empty()).then(|| credential_id(&key, repo.id, input.id, secret));
    let credential = authorization
        .map(|id| {
            encrypt(
                &credential_key(&key),
                &aad(repo.id, input.id, id.as_bytes()),
                &serde_json::to_vec(secret)?,
            )
        })
        .transpose()?;
    let (adapter, revision, sealed) = seal(
        &server,
        key,
        repo.id,
        input.id,
        input.configuration,
        input.reviewer,
        authorization,
    )?;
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
        managed_label: Some(adapter.label(&policies)),
        policies,
        organization: None,
    };
    let routed = app::repository_cell(&server, &repo)?;
    let outcome = app::command_output(
        routed
            .client
            .command::<stored::Configure>(
                routed.target,
                app::mutation_identity()?,
                (
                    row,
                    Some(stored::Sealed {
                        job: sealed,
                        credential,
                    }),
                ),
            )
            .await,
    )?;
    super::super::changed(&server, &repo, outcome)
}

fn seal(
    server: &Server,
    key: [u8; 32],
    scope: Uuid,
    id: Uuid,
    config: Configuration,
    reviewer: Option<Reviewer>,
    authorization: Option<Uuid>,
) -> Result<(Source, [u8; 32], String)> {
    let bytes = serde_json::to_vec(&Target {
        authorization,
        job: &config.job,
        policies: config.policies.clone(),
    })?;
    let policies = &config.policies;
    if policies.len() > stored::policies::CATALOG.len()
        || policies
            .iter()
            .enumerate()
            .any(|(i, id)| stored::policies::find(id).is_none() || policies[..i].contains(id))
    {
        return Err(Error::Invalid("Choose distinct supported policy results"));
    }
    let requires_job = reviewer.is_some() || !policies.is_empty();
    let adapter = config.adapter(server)?;
    if requires_job && adapter.provider().reads_results() {
        return Err(Error::Invalid(
            "Advisory reviews and policy reports require a CI job",
        ));
    }
    // Linked jobs identify the authorization, never its rotating key. A retry
    // compares the saved target independently of the encryption nonce.
    let revision = *blake3::keyed_hash(
        &blake3::derive_key("crab CI configuration identity v1", &key),
        &bytes,
    )
    .as_bytes();
    let sealed = encrypt(&key, &aad(scope, id, &revision), &bytes)?;
    Ok((adapter, revision, sealed))
}

fn encrypt(key: &[u8; 32], context: &[u8], bytes: &[u8]) -> Result<String> {
    let nonce: [u8; 24] = rand::random();
    let ciphertext = XChaCha20Poly1305::new(key.into())
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: bytes,
                aad: context,
            },
        )
        .map_err(|_| Error::CellContract("Could not encrypt CI configuration"))?;
    Ok(STANDARD.encode([nonce.as_slice(), &ciphertext].concat()))
}

pub(super) async fn adapter(
    server: &Server,
    repo: &Repository,
    row: &stored::Connection,
) -> Result<Option<Source>> {
    if let Some(org) = row.organization {
        return organization::adapter(server, repo, org, row).await;
    }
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
    open(
        server,
        encryption_key(server)?,
        repo.id,
        row.id,
        &row.pipeline.revision,
        sealed,
    )
    .map(Some)
}

fn open(
    server: &Server,
    key: [u8; 32],
    scope: Uuid,
    id: Uuid,
    revision: &[u8; 32],
    sealed: stored::Sealed,
) -> Result<Source> {
    let target: Target<Job> = decrypt(&key, &aad(scope, id, revision), &sealed.job)?;
    let secret = match (target.authorization, sealed.credential) {
        (Some(reference), Some(data)) => decrypt(
            &credential_key(&key),
            &aad(scope, id, reference.as_bytes()),
            &data,
        )?,
        (None, None) => String::new(),
        _ => return Err(Error::Conflict),
    };
    Configuration {
        job: target.job,
        policies: target.policies,
        secret,
    }
    .adapter(server)
}

fn decrypt<T: serde::de::DeserializeOwned>(
    key: &[u8; 32],
    context: &[u8],
    sealed: &str,
) -> Result<T> {
    let unreadable = || Error::CellContract("Could not read the stored CI configuration");
    let bytes = STANDARD.decode(sealed).map_err(|_| unreadable())?;
    let (nonce, ciphertext) = bytes.split_at_checked(24).ok_or_else(unreadable)?;
    let plaintext = XChaCha20Poly1305::new(key.into())
        .decrypt(
            XNonce::from_slice(nonce),
            Payload {
                msg: ciphertext,
                aad: context,
            },
        )
        .map_err(|_| unreadable())?;
    serde_json::from_slice(&plaintext).map_err(|_| unreadable())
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
}
