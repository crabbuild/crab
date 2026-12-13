//! Owner-authorized GitHub installation credentials, independent of job revisions.
use super::github_setup::{Purpose, Registration};
use super::*;
use crate::cells::organization::integrations::{Credential, GithubApp, Providers};

#[derive(Serialize, Deserialize, Clone, Copy)]
pub(super) struct Reference {
    pub id: Uuid,
    pub version: u64,
}

impl From<&GithubApp> for Reference {
    fn from(app: &GithubApp) -> Self {
        Self {
            id: app.id,
            version: app.version,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Choice {
    pub job: Job,
    pub reference: Reference,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Linked<T> {
    authorization: Uuid,
    job: T,
    policies: Vec<String>,
}

pub(in crate::api::integrations::pipelines::managed) fn encode(
    id: Uuid,
    config: &Configuration,
) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&Linked {
        authorization: id,
        job: &config.job,
        policies: config.policies.clone(),
    })?)
}

fn vault_key(server: &Server) -> Result<[u8; 32]> {
    Ok(blake3::derive_key(
        "crab organization provider credential v1",
        &key(server)?,
    ))
}

fn context(org: Uuid, app: &GithubApp) -> Result<Vec<u8>> {
    // Bind the stable identity, not mutable display attributes or struct layout.
    Ok(serde_json::to_vec(&(
        org,
        app.id,
        app.app_id,
        app.installation,
        app.version,
    ))?)
}

fn seal_key(server: &Server, org: Uuid, app: &GithubApp, pem: &str) -> Result<String> {
    encrypt(
        &vault_key(server)?,
        &context(org, app)?,
        &serde_json::to_vec(pem)?,
    )
}

pub(super) async fn list(server: &Server, org: Uuid) -> Result<Vec<GithubApp>> {
    Ok(server
        .cells()
        .ok_or(Error::CellUnavailable)?
        .query::<Providers>(target(org)?, None, ())
        .await
        .map_err(read_error)?
        .output)
}

async fn credential(server: &Server, org: Uuid, id: Uuid) -> Result<(GithubApp, String)> {
    let (app, sealed) = server
        .cells()
        .ok_or(Error::CellUnavailable)?
        .query::<Credential>(target(org)?, None, id)
        .await
        .map_err(read_error)?
        .output
        .ok_or(Error::Conflict)?;
    let pem = decrypt(&vault_key(server)?, &context(org, &app)?, &sealed)?;
    Ok((app, pem))
}

pub(super) async fn resolve(
    server: &Server,
    org: Uuid,
    reference: Reference,
) -> Result<(GithubApp, String)> {
    let (app, pem) = credential(server, org, reference.id).await?;
    if app.version != reference.version {
        return Err(Error::Conflict);
    }
    Ok((app, pem))
}

fn identity(job: &Job) -> Result<(u64, u64, Purpose)> {
    match job {
        Job::GithubActions(j) => Ok((j.app_id, j.installation, Purpose::GithubActions)),
        Job::GithubChecks(j) => j
            .reader
            .as_ref()
            .map(|reader| (reader.app_id, reader.installation, Purpose::GithubChecks))
            .ok_or(Error::Invalid("Choose a GitHub App integration")),
        _ => Err(Error::Invalid("Choose a GitHub App integration")),
    }
}

fn check(app: &GithubApp, job: &Job) -> Result<()> {
    let (id, installation, purpose) = identity(job)?;
    if app.app_id != id || app.installation != installation {
        return Err(Error::Conflict);
    }
    purpose.require(app)
}

pub(super) async fn configuration(
    server: &Server,
    org: Uuid,
    id: Uuid,
    revision: &[u8; 32],
    authorization: Option<Uuid>,
) -> Result<Configuration> {
    let sealed = server
        .cells()
        .ok_or(Error::CellUnavailable)?
        .query::<Encrypted>(target(org)?, None, id)
        .await
        .map_err(read_error)?
        .output
        .ok_or(Error::Conflict)?;
    let key = key(server)?;
    let aad = aad(org, id, revision);
    let Some(provider) = authorization else {
        return decrypt(&key, &aad, &sealed);
    };
    let linked: Linked<Job> = decrypt(&key, &aad, &sealed)?;
    if linked.authorization != provider {
        return Err(Error::Conflict);
    }
    let (app, secret) = credential(server, org, provider).await?;
    check(&app, &linked.job)?;
    Ok(Configuration {
        job: linked.job,
        policies: linked.policies,
        secret,
    })
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Request {
    Connect {
        state: String,
    },
    Use {
        id: Uuid,
        expected: u64,
        provider: Purpose,
    },
    Adopt {
        binding: Uuid,
        expected: u64,
    },
    Rotate {
        id: Uuid,
        expected: u64,
        pem: String,
    },
    Revoke {
        id: Uuid,
        expected: u64,
        jobs: Vec<Uuid>,
    },
}

pub(super) async fn manage(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(org): Path<Uuid>,
    Json(input): Json<Request>,
) -> Result<Json<Value>> {
    let actor = owner(&server, &principal, org).await?;
    let (action, response) = prepare(&server, org, actor, input).await?;
    if let Some(action) = action {
        write(server, principal, org, Change { actor, action }).await?;
    } else {
        owner(&server, &principal, org).await?;
    }
    Ok(Json(response))
}

pub(super) async fn prepare(
    server: &Server,
    org: Uuid,
    actor: Uuid,
    input: Request,
) -> Result<(Option<Action>, Value)> {
    let state = |purpose: Purpose, app: &GithubApp| -> Result<Value> {
        purpose.require(app)?;
        let state = issue(
            server,
            org,
            actor,
            b"github-selection",
            (purpose, Reference::from(app)),
        )?;
        Ok(json!({"state":state,"slug":app.slug}))
    };
    let result = match input {
        Request::Connect {
            state: registration,
        } => {
            let (purpose, id, app): (Purpose, Uuid, Registration) =
                read(server, org, actor, b"github-app", &registration)?;
            let info = app.verify(id, 0).await?;
            let response = state(purpose, &info)?;
            let sealed = seal_key(server, org, &info, &app.pem)?;
            (
                Some(Action::Connect {
                    app: info,
                    sealed,
                    adopt: None,
                }),
                response,
            )
        }
        Request::Use {
            id,
            expected,
            provider,
        } => {
            let app = list(server, org)
                .await?
                .into_iter()
                .find(|app| app.id == id && app.version == expected)
                .ok_or(Error::Conflict)?;
            (None, state(provider, &app)?)
        }
        Request::Adopt { binding, expected } => {
            let entry = super::manage::current(server, org, binding, expected).await?;
            if entry.authorization.is_some() {
                return Err(Error::Conflict);
            }
            let mut config = configuration(server, org, binding, &entry.revision, None).await?;
            let (app_id, _, _) = identity(&config.job)?;
            let registration = Registration {
                id: app_id,
                pem: std::mem::take(&mut config.secret),
                slug: String::new(),
            };
            let app = registration.verify(Uuid::now_v7(), 0).await?;
            check(&app, &config.job)?;
            let sealed = seal_key(server, org, &app, &registration.pem)?;
            let job = encrypt(
                &key(server)?,
                &aad(org, binding, &entry.revision),
                &encode(app.id, &config)?,
            )?;
            (
                Some(Action::Connect {
                    app,
                    sealed,
                    adopt: Some((binding, expected, job)),
                }),
                json!({"connected":true}),
            )
        }
        Request::Rotate { id, expected, pem } => {
            let (old, _) = resolve(
                server,
                org,
                Reference {
                    id,
                    version: expected,
                },
            )
            .await?;
            let registration = Registration {
                id: old.app_id,
                slug: old.slug,
                pem,
            };
            let app = registration.verify(id, old.version + 1).await?;
            if old.installation != app.installation
                || (old.actions && !app.actions)
                || (old.checks && !app.checks)
            {
                return Err(Error::Invalid(
                    "Use a key for the same installation with its approved permissions",
                ));
            }
            let sealed = seal_key(server, org, &app, &registration.pem)?;
            (Some(Action::Rotate(app, sealed)), json!({"rotated":true}))
        }
        Request::Revoke { id, expected, jobs } => (
            Some(Action::Revoke { id, expected, jobs }),
            json!({"disconnected":true}),
        ),
    };
    Ok(result)
}
