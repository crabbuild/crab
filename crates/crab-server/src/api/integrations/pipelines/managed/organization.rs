use super::*;
use crate::{
    api::organizations::{actor, properties::policy_write, read_error, require_owner, target},
    cells::organization::integrations::{
        Action, Change, Configuration as Encrypted, Edit, Entry, List, Outcome,
    },
    repository::commit_closures::current_scope,
};
use hmac::Mac;

mod discovery;
mod github_setup;
mod manage;
mod netlify;
pub(super) mod vault;

pub(in crate::api::integrations) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/organizations/{id}/integrations",
            get(list).post(save).layer(DefaultBodyLimit::max(32 * 1024)),
        )
        .route(
            "/api/repos/{owner}/{name}/settings/integrations/resources",
            axum::routing::post(repository_resources).layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/api/organizations/{id}/integrations/resources",
            axum::routing::post(resources).layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/api/organizations/{id}/integrations/{binding}",
            axum::routing::delete(remove)
                .put(manage::update)
                .layer(DefaultBodyLimit::max(32 * 1024)),
        )
        .route(
            "/api/organizations/{id}/integrations/{binding}/test",
            axum::routing::post(manage::test_connection).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/api/organizations/{id}/integrations/setup",
            axum::routing::post(discovery::setup).layer(DefaultBodyLimit::max(8192)),
        )
        .route(
            "/api/organizations/{id}/integrations/github/connections",
            axum::routing::post(vault::manage).layer(DefaultBodyLimit::max(32 * 1024)),
        )
        .route(
            "/api/organizations/{id}/integrations/github/setup",
            axum::routing::post(github_setup::setup).layer(DefaultBodyLimit::max(32 * 1024)),
        )
        .route(
            "/api/organizations/{id}/integrations/netlify/oauth",
            axum::routing::post(netlify::authorize).layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/api/repos/{owner}/{name}/settings/integrations/attach",
            axum::routing::post(attach).layer(DefaultBodyLimit::max(2048)),
        )
}

fn key(server: &Server) -> Result<[u8; 32]> {
    Ok(blake3::derive_key(
        "crab organization CI configuration encryption v1",
        &encryption_key(server)?,
    ))
}

#[derive(Deserialize, Serialize)]
struct Receipt<T> {
    value: T,
    expires: i64,
}

fn now() -> Result<i64> {
    crate::cells::unix_now_ms().map_err(|_| Error::CellContract("Clock unavailable"))
}

fn context(org: Uuid, actor: Uuid, kind: &[u8]) -> Vec<u8> {
    [
        b"organization-connector-v1".as_slice(),
        org.as_bytes(),
        actor.as_bytes(),
        kind,
    ]
    .concat()
}

fn issue<T: Serialize>(
    server: &Server,
    org: Uuid,
    actor: Uuid,
    kind: &[u8],
    value: T,
) -> Result<String> {
    let receipt = Receipt {
        value,
        expires: now()?.saturating_add(600_000),
    };
    encrypt(
        &key(server)?,
        &context(org, actor, kind),
        &serde_json::to_vec(&receipt)?,
    )
}

fn read<T: serde::de::DeserializeOwned>(
    server: &Server,
    org: Uuid,
    actor: Uuid,
    kind: &[u8],
    sealed: &str,
) -> Result<T> {
    let invalid = || Error::Invalid("Provider authorization expired or changed. Connect again.");
    let receipt: Receipt<T> =
        decrypt(&key(server)?, &context(org, actor, kind), sealed).map_err(|_| invalid())?;
    if receipt.expires <= now()? {
        return Err(invalid());
    }
    Ok(receipt.value)
}

async fn owner(server: &Server, principal: &Principal, id: Uuid) -> Result<Uuid> {
    if !(principal.has_browser_session() || principal.is_local()) {
        return Err(Error::NotFound);
    }
    let actor = actor(server, principal).await?;
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    require_owner(&cells, target(id)?, actor).await?;
    Ok(actor)
}

async fn entries(server: &Server, id: Uuid) -> Result<Vec<Entry>> {
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    Ok(cells
        .query::<List>(target(id)?, None, ())
        .await
        .map_err(read_error)?
        .output)
}

#[derive(Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case", deny_unknown_fields)]
enum Lookup {
    Vercel {
        team_id: String,
        secret: String,
    },
    Netlify {
        secret: String,
    },
    CloudflarePages {
        account_id: String,
        secret: String,
    },
    Render {
        secret: String,
    },
    GithubChecks {
        github_app: Option<String>,
        repository: String,
        sha: String,
        secret: String,
    },
    GitlabStatus {
        project_id: u64,
        sha: String,
        secret: String,
    },
    Gitlab {
        secret: String,
    },
    AzurePipelines {
        organization: String,
        project: String,
        secret: String,
    },
}

async fn resources(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(input): Json<Lookup>,
) -> Result<Json<Value>> {
    let actor = owner(&server, &principal, id).await?;
    let input = match input {
        Lookup::Netlify { secret } => Lookup::Netlify {
            secret: netlify::resolve(&server, id, actor, secret)?,
        },
        other => other,
    };
    let jobs = discover(input).await?;
    owner(&server, &principal, id).await?;
    Ok(Json(jobs))
}

async fn repository_resources(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(path): Path<(String, String)>,
    Json(input): Json<Lookup>,
) -> Result<Json<Value>> {
    let repo = admin(&server, &principal, &path)?;
    require_admin(&server, &principal, &repo).await?;
    let jobs = discover(input).await?;
    require_admin(&server, &principal, &repo).await?;
    Ok(Json(jobs))
}

async fn discover(input: Lookup) -> Result<Value> {
    use deployments::Account;
    let jobs = match input {
        Lookup::Vercel { team_id, secret } => {
            return Account::Vercel(team_id).resources(&secret).await;
        }
        Lookup::Netlify { secret } => return Account::Netlify.resources(&secret).await,
        Lookup::CloudflarePages { account_id, secret } => {
            return Account::CloudflarePages(account_id)
                .resources(&secret)
                .await;
        }
        Lookup::Render { secret } => return Account::Render.resources(&secret).await,
        Lookup::GithubChecks {
            github_app,
            repository,
            sha,
            secret,
        } => {
            results::resources(
                results::Mirror::Github(repository, github_app),
                &sha,
                &secret,
            )
            .await?
        }
        Lookup::GitlabStatus {
            project_id,
            sha,
            secret,
        } => results::resources(results::Mirror::Gitlab(project_id), &sha, &secret).await?,
        Lookup::Gitlab { secret } if http::valid_token(&secret) => {
            gitlab::resources(&secret).await?
        }
        Lookup::AzurePipelines {
            organization,
            project,
            secret,
        } if http::valid_token(&secret) => {
            azure::resources(&organization, &project, &secret).await?
        }
        _ => return Err(Error::Invalid("Enter a provider API token")),
    };
    Ok(json!(jobs))
}

async fn list(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>> {
    owner(&server, &principal, id).await?;
    let entries = entries(&server, id).await?;
    let accounts = vault::list(&server, id).await?;
    owner(&server, &principal, id).await?;
    let items: Vec<_> = entries
        .into_iter()
        .map(|entry| {
            let mut item = json!({
                "id":entry.id,"version":entry.version,"name":entry.name,"provider":entry.provider,"label":entry.label,"reviewer":entry.reviewer
            });
            if let Some(id) = entry.authorization {
                item["authorization"] = json!(id);
            }
            // Only the owner needs the reader App ID to rotate its key.
            if let Some(id) = entry.reader_app_id {
                item["reader_app_id"] = json!(id);
            }
            item
        })
        .collect();
    Ok(Json(
        json!({"accounts":accounts,"items":items,"available":shared_key(&server).is_some(),"reviewers":Reviewer::ALL,"policies":stored::policies::CATALOG}),
    ))
}

async fn write(server: Arc<Server>, principal: Principal, id: Uuid, change: Change) -> Result<()> {
    let identity = app::mutation_identity()?;
    // Serialize revocation with publication under organization merge rules.
    let outcome = policy_write(server, id, move |server, address, cancel| async move {
        app::account(&principal)?;
        if cancel.is_cancelled() {
            return Err(Error::MergeBusy);
        }
        let cells = server.cells().ok_or(Error::CellUnavailable)?;
        Ok(cells
            .command::<Edit>(address, identity, change)
            .await
            .map_err(read_error)?
            .output)
    })
    .await?;
    match outcome {
        Outcome::Saved => Ok(()),
        Outcome::Conflict => Err(Error::Conflict),
        Outcome::Invalid => Err(Error::Invalid(
            "Choose up to 32 CI connections with unique names of 1–100 characters",
        )),
    }
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Connection {
    Manual(Setup),
    Guided {
        id: Uuid,
        name: String,
        setup_grant: String,
        reviewer: Option<Reviewer>,
        #[serde(default)]
        policies: Vec<String>,
    },
}

async fn save(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(input): Json<Connection>,
) -> Result<Json<Value>> {
    let actor = owner(&server, &principal, id).await?;
    let mut reference = None;
    let mut input = match input {
        Connection::Manual(setup) => setup,
        Connection::Guided {
            id: binding,
            name,
            setup_grant,
            reviewer,
            policies,
        } => {
            #[derive(Deserialize)]
            #[serde(untagged)]
            enum Selection {
                Linked(vault::Choice),
                Inline(Configuration),
            }
            let mut configuration = match read(&server, id, actor, b"setup-choice", &setup_grant)? {
                Selection::Inline(config) => config,
                Selection::Linked(choice) => {
                    let (_, secret) = vault::resolve(&server, id, choice.reference).await?;
                    reference = Some(choice.reference);
                    Configuration {
                        job: choice.job,
                        secret,
                        policies: vec![],
                    }
                }
            };
            configuration.policies = policies;
            Setup {
                id: binding,
                name,
                reviewer,
                configuration,
            }
        }
    };
    if matches!(&input.configuration.job, Job::Netlify(_)) {
        input.configuration.secret =
            netlify::resolve(&server, id, actor, input.configuration.secret)?;
    }
    let reader_app_id = match &input.configuration.job {
        Job::GithubChecks(job) => job.reader.as_ref().map(|reader| reader.app_id),
        _ => None,
    };
    let policies = input.configuration.policies.clone();
    let (adapter, revision, sealed) = seal(
        &server,
        key(&server)?,
        id,
        input.id,
        input.configuration,
        input.reviewer,
        reference.map(|r| r.id),
    )?;
    let entry = Entry {
        authorization: reference.map(|r| r.id),
        id: input.id,
        name: input.name,
        provider: adapter.provider(),
        label: adapter.label(&policies),
        reader_app_id,
        policies,
        reviewer: input.reviewer,
        revision,
        version: 0,
    };
    let response = if entry.provider.reads_results() {
        json!({"attached":true})
    } else {
        let root = shared_key(&server).ok_or(Error::CellContract("Missing CI key"))?;
        let token = |scope: &[u8]| -> Result<String> {
            let mac = transport::organization_key(root, id, input.id, scope)?;
            Ok(crate::api::encode_hex(&mac.finalize().into_bytes()))
        };
        let review = input.reviewer.map(|_| token(b"review")).transpose()?;
        json!({"ci_token":token(b"ci")?, "review_token":review})
    };
    write(
        server,
        principal,
        id,
        Change {
            actor,
            action: Action::Add(entry, sealed, reference.map(|r| r.version)),
        },
    )
    .await?;
    Ok(Json(response))
}

async fn remove(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((id, binding)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>> {
    let actor = owner(&server, &principal, id).await?;
    write(
        server,
        principal,
        id,
        Change {
            actor,
            action: Action::Remove(binding),
        },
    )
    .await?;
    Ok(Json(json!({"disconnected":true})))
}

#[derive(Serialize)]
pub(in crate::api::integrations) struct JobOption {
    pub id: Uuid,
    version: u64,
    name: String,
    provider: Provider,
    pub label: String,
    reviewer: Option<Reviewer>,
    #[serde(skip)]
    organization: Uuid,
    #[serde(skip)]
    policies: Vec<String>,
    #[serde(skip)]
    pub revision: [u8; 32],
    #[serde(skip)]
    original: [u8; 32],
    #[serde(skip)]
    authorization: Option<Uuid>,
}

impl JobOption {
    pub(in crate::api::integrations) fn matches(&self, row: &stored::Connection) -> bool {
        row.organization == Some(self.organization)
            && row.pipeline.binding == self.id
            && row.pipeline.provider == self.provider
            && row.policies == self.policies
            && row.pipeline.reviewer == self.reviewer
            && row.pipeline.revision == self.revision
    }
}

pub(in crate::api::integrations) async fn options(
    server: &Server,
    repo: &Repository,
) -> Result<Vec<JobOption>> {
    let Some(organization) = repo.organization else {
        return Ok(vec![]);
    };
    if !current_scope(server, repo, organization).await? {
        return Ok(vec![]);
    }
    Ok(entries(server, organization)
        .await?
        .into_iter()
        .map(|entry| {
            // A transfer out and back must not restore old merge evidence or run access.
            let mut scope = blake3::Hasher::new_derive_key("crab CI organization attachment v1");
            scope.update(organization.as_bytes());
            scope.update(&repo.ownership_epoch.to_be_bytes());
            scope.update(&entry.revision);
            JobOption {
                id: entry.id,
                version: entry.version,
                name: entry.name,
                provider: entry.provider,
                label: entry.label,
                reviewer: entry.reviewer,
                policies: entry.policies,
                organization,
                revision: *scope.finalize().as_bytes(),
                original: entry.revision,
                authorization: entry.authorization,
            }
        })
        .collect())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Attach {
    id: Uuid,
    binding: Uuid,
}

async fn attach(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(path): Path<(String, String)>,
    Json(input): Json<Attach>,
) -> Result<Json<Value>> {
    let repo = admin(&server, &principal, &path)?;
    require_admin(&server, &principal, &repo).await?;
    key(&server)?;
    let job = options(&server, &repo)
        .await?
        .into_iter()
        .find(|job| job.id == input.binding)
        .ok_or(Error::NotFound)?;
    let row = stored::Connection {
        id: input.id,
        credential: input.id,
        name: job.name,
        managed_label: None,
        policies: job.policies,
        organization: Some(job.organization),
        pipeline: cell::Pipeline {
            provider: job.provider,
            binding: job.id,
            revision: job.revision,
            reviewer: job.reviewer,
        },
    };
    let routed = app::repository_cell(&server, &repo)?;
    let outcome = app::command_output(
        routed
            .client
            .command::<stored::Configure>(routed.target, app::mutation_identity()?, (row, None))
            .await,
    )?;
    crate::api::integrations::changed(&server, &repo, outcome)
}

pub(super) async fn adapter(
    server: &Server,
    repo: &Repository,
    org: Uuid,
    row: &stored::Connection,
) -> Result<Option<Source>> {
    let Some(job) = options(server, repo)
        .await?
        .into_iter()
        .find(|job| job.matches(row))
    else {
        return Ok(None);
    };
    let config =
        vault::configuration(server, org, job.id, &job.original, job.authorization).await?;
    config.adapter(server).map(Some)
}
