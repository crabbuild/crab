use super::*;
use crate::{
    api::organizations::{actor, properties::policy_write, read_error, require_owner, target},
    cells::organization::integrations::{
        Action, Change, Configuration as Encrypted, Edit, Entry, List, Outcome,
    },
    repository::commit_closures::current_scope,
};
use hmac::Mac;

pub(in crate::api::integrations) fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route(
            "/api/organizations/{id}/integrations",
            get(list).post(save).layer(DefaultBodyLimit::max(32 * 1024)),
        )
        .route(
            "/api/organizations/{id}/integrations/resources",
            axum::routing::post(resources).layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/api/organizations/{id}/integrations/{binding}",
            axum::routing::delete(remove),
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
) -> Result<Json<Vec<Resource>>> {
    owner(&server, &principal, id).await?;
    let jobs = match input {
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
    owner(&server, &principal, id).await?;
    Ok(Json(jobs))
}

async fn list(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>> {
    owner(&server, &principal, id).await?;
    let items: Vec<_> = entries(&server, id)
        .await?
        .into_iter()
        .map(|entry| {
            json!({
                "id":entry.id,"name":entry.name,"provider":entry.provider,"label":entry.label
            })
        })
        .collect();
    Ok(Json(
        json!({"items":items,"available":shared_key(&server).is_some()}),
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

async fn save(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(input): Json<Setup>,
) -> Result<Json<Value>> {
    let actor = owner(&server, &principal, id).await?;
    if input.reviewer.is_some() {
        return Err(Error::Invalid(
            "Configure advisory reviews on a repository connection",
        ));
    }
    let (adapter, revision, sealed) =
        seal(&server, key(&server)?, id, input.id, input.configuration)?;
    let entry = Entry {
        id: input.id,
        name: input.name,
        provider: adapter.provider(),
        label: adapter.label(),
        revision,
    };
    let root = shared_key(&server).ok_or(Error::CellContract("Missing CI key"))?;
    let token = transport::organization_key(root, id, input.id, b"ci")?
        .finalize()
        .into_bytes();
    write(
        server,
        principal,
        id,
        Change {
            actor,
            action: Action::Add(entry, sealed),
        },
    )
    .await?;
    Ok(Json(json!({"ci_token":crate::api::encode_hex(&token)})))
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
    name: String,
    provider: Provider,
    pub label: String,
    #[serde(skip)]
    organization: Uuid,
    #[serde(skip)]
    pub revision: [u8; 32],
    #[serde(skip)]
    original: [u8; 32],
}

impl JobOption {
    pub(in crate::api::integrations) fn matches(&self, row: &stored::Connection) -> bool {
        row.organization == Some(self.organization)
            && row.pipeline.binding == self.id
            && row.pipeline.provider == self.provider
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
                name: entry.name,
                provider: entry.provider,
                label: entry.label,
                organization,
                revision: *scope.finalize().as_bytes(),
                original: entry.revision,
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
        organization: Some(job.organization),
        pipeline: cell::Pipeline {
            provider: job.provider,
            binding: job.id,
            revision: job.revision,
            reviewer: None,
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
) -> Result<Option<Box<dyn Adapter>>> {
    let Some(job) = options(server, repo)
        .await?
        .into_iter()
        .find(|job| job.matches(row))
    else {
        return Ok(None);
    };
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let Some(sealed) = cells
        .query::<Encrypted>(target(org)?, None, job.id)
        .await
        .map_err(read_error)?
        .output
    else {
        return Ok(None);
    };
    open(server, key(server)?, org, job.id, &job.original, sealed).map(Some)
}
