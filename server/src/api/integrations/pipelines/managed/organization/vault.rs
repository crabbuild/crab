//! Owner-authorized provider credentials, independent of job revisions.
use super::github_setup::{Purpose, Registration};
use super::*;
use crate::cells::organization::integrations::{
    Account, Authorization, Credential, GithubApp, Identity, Providers,
};

#[derive(Serialize, Deserialize, Clone, Copy)]
#[serde(deny_unknown_fields)]
pub(super) struct Reference {
    pub id: Uuid,
    pub version: u64,
}

impl From<&Account> for Reference {
    fn from(app: &Account) -> Self {
        Self {
            id: app.id,
            version: app.version,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum Access {
    Saved(Reference),
    New(String),
}

impl Account {
    pub(super) fn github(&self) -> Result<&GithubApp> {
        match &self.identity {
            Identity::Github(app) => Ok(app),
            _ => Err(Error::Conflict),
        }
    }

    fn require_token(&self, target: Provider, url: Option<&str>) -> Result<()> {
        let Identity::Token {
            provider, endpoint, ..
        } = &self.identity
        else {
            return Err(Error::Conflict);
        };
        // A read-only status connection must never authorize a pipeline dispatch.
        let permitted = *provider == target
            || (*provider == Provider::Gitlab && target == Provider::GitlabStatus);
        if !permitted || endpoint.as_deref() != url {
            return Err(Error::Conflict);
        }
        Ok(())
    }
}

impl Job {
    fn provider(&self) -> Provider {
        match self {
            Self::Vercel(_) => Provider::Vercel,
            Self::Netlify(_) => Provider::Netlify,
            Self::CloudflarePages(_) => Provider::CloudflarePages,
            Self::Render(_) => Provider::Render,
            Self::Sonarqube(_) => Provider::Sonarqube,
            Self::Codecov(_) => Provider::Codecov,
            Self::Circleci(_) => Provider::Circleci,
            Self::Bitrise(_) => Provider::Bitrise,
            Self::GithubChecks(_) => Provider::GithubChecks,
            Self::GitlabStatus(_) => Provider::GitlabStatus,
            Self::GithubActions(_) => Provider::GithubActions,
            Self::Buildkite(_) => Provider::Buildkite,
            Self::External(_) => Provider::External,
            Self::Gitlab(_) => Provider::Gitlab,
            Self::AzurePipelines(_) => Provider::AzurePipelines,
        }
    }

    fn endpoint(&self) -> Option<&str> {
        match self {
            Self::Sonarqube(j) => Some(j.endpoint.as_str()),
            Self::External(j) => Some(j.endpoint.as_str()),
            _ => None,
        }
    }

    fn installation(&self) -> Option<(u64, u64, Purpose)> {
        match self {
            Self::GithubActions(j) => Some((j.app_id, j.installation, Purpose::GithubActions)),
            Self::GithubChecks(j) => j
                .reader
                .as_ref()
                .map(|r| (r.app_id, r.installation, Purpose::GithubChecks)),
            _ => None,
        }
    }

    fn require(&self, account: &Account) -> Result<()> {
        if let Some((id, installation, purpose)) = self.installation() {
            let app = account.github()?;
            if app.app_id != id || app.installation != installation {
                return Err(Error::Conflict);
            }
            return purpose.require(app);
        }
        account.require_token(self.provider(), self.endpoint())
    }
}

fn context(org: Uuid, account: &Account) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&(org, account))?)
}

fn seal_key(server: &Server, org: Uuid, account: &Account, secret: &str) -> Result<String> {
    encrypt(
        &credential_key(&key(server)?),
        &context(org, account)?,
        &serde_json::to_vec(secret)?,
    )
}

pub(super) async fn list(server: &Server, org: Uuid) -> Result<Vec<Account>> {
    Ok(server
        .cells()
        .ok_or(Error::CellUnavailable)?
        .query::<Providers>(target(org)?, None, ())
        .await
        .map_err(read_error)?
        .output)
}

async fn credential(server: &Server, org: Uuid, id: Uuid) -> Result<(Account, String)> {
    let (app, sealed) = server
        .cells()
        .ok_or(Error::CellUnavailable)?
        .query::<Credential>(target(org)?, None, id)
        .await
        .map_err(read_error)?
        .output
        .ok_or(Error::Conflict)?;
    let secret = decrypt(
        &credential_key(&key(server)?),
        &context(org, &app)?,
        &sealed,
    )?;
    Ok((app, secret))
}

pub(super) async fn resolve(
    server: &Server,
    org: Uuid,
    reference: Reference,
) -> Result<(Account, String)> {
    let (app, secret) = credential(server, org, reference.id).await?;
    if app.version != reference.version {
        return Err(Error::Conflict);
    }
    Ok((app, secret))
}

impl Access {
    pub(super) async fn token(
        &self,
        server: &Server,
        org: Uuid,
        actor: Uuid,
        provider: Provider,
    ) -> Result<String> {
        match self {
            Self::Saved(reference) => {
                let (account, secret) = resolve(server, org, *reference).await?;
                account.require_token(provider, None)?;
                Ok(secret)
            }
            Self::New(secret) if provider == Provider::Netlify => {
                netlify::resolve(server, org, actor, secret.clone())
            }
            Self::New(secret) => Ok(secret.clone()),
        }
    }
}

pub(super) async fn bind(
    server: &Server,
    org: Uuid,
    actor: Uuid,
    input: &Setup<Access>,
) -> Result<(String, Authorization)> {
    let job = &input.configuration.job;
    let access = &input.configuration.secret;
    if let Access::Saved(reference) = access {
        let (account, secret) = resolve(server, org, *reference).await?;
        job.require(&account)?;
        return Ok((
            secret,
            Authorization::Existing {
                id: reference.id,
                version: reference.version,
            },
        ));
    }
    let secret = access.token(server, org, actor, job.provider()).await?;
    if secret.is_empty() {
        // Only adapters supporting public results accept an empty credential.
        return Ok((secret, Authorization::Public));
    }
    let identity = if let Some((id, _, _)) = job.installation() {
        let registration = Registration {
            id,
            pem: secret.clone(),
            slug: String::new(),
        };
        Identity::Github(registration.verify().await?)
    } else {
        if !http::valid_token(&secret) {
            return Err(Error::Invalid("Enter a provider API token"));
        }
        Identity::Token {
            provider: job.provider(),
            name: input.name.clone(),
            endpoint: job.endpoint().map(str::to_owned),
        }
    };
    let id = credential_id(&key(server)?, org, input.id, &secret);
    let account = Account {
        id,
        version: 0,
        identity,
    };
    job.require(&account)?;
    let sealed = seal_key(server, org, &account, &secret)?;
    Ok((secret, Authorization::Create(Box::new((account, sealed)))))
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
    let linked: Target<Job> = decrypt(&key, &aad, &sealed)?;
    if linked.authorization != authorization {
        return Err(Error::Conflict);
    }
    let secret = if let Some(provider) = authorization {
        let (account, secret) = credential(server, org, provider).await?;
        linked.job.require(&account)?;
        secret
    } else {
        String::new()
    };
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
    Rotate {
        id: Uuid,
        expected: u64,
        secret: String,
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
    let state = |purpose: Purpose, account: &Account| -> Result<Value> {
        let app = account.github()?;
        purpose.require(app)?;
        let state = issue(
            server,
            org,
            actor,
            b"github-selection",
            (purpose, Reference::from(account)),
        )?;
        Ok(json!({"state":state,"slug":app.slug}))
    };
    let result = match input {
        Request::Connect {
            state: registration,
        } => {
            let (purpose, id, app): (Purpose, Uuid, Registration) =
                read(server, org, actor, b"github-app", &registration)?;
            let info = Account {
                id,
                version: 0,
                identity: Identity::Github(app.verify().await?),
            };
            let response = state(purpose, &info)?;
            let sealed = seal_key(server, org, &info, &app.pem)?;
            (Some(Action::Connect(info, sealed)), response)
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
        Request::Rotate {
            id,
            expected,
            secret,
        } => {
            let (mut account, _) = resolve(
                server,
                org,
                Reference {
                    id,
                    version: expected,
                },
            )
            .await?;
            let secret = match &mut account.identity {
                Identity::Github(old) => {
                    let registration = Registration {
                        id: old.app_id,
                        slug: old.slug.clone(),
                        pem: secret,
                    };
                    let app = registration.verify().await?;
                    if old.installation != app.installation
                        || (old.actions && !app.actions)
                        || (old.checks && !app.checks)
                    {
                        return Err(Error::Invalid(
                            "Use a key for the same installation with its approved permissions",
                        ));
                    }
                    *old = app;
                    registration.pem
                }
                Identity::Token { provider, .. } => {
                    let token = Access::New(secret)
                        .token(server, org, actor, *provider)
                        .await?;
                    if !http::valid_token(&token) {
                        return Err(Error::Invalid("Enter a provider API token"));
                    }
                    token
                }
            };
            account.version += 1;
            let sealed = seal_key(server, org, &account, &secret)?;
            (
                Some(Action::Rotate(account, sealed)),
                json!({"rotated":true}),
            )
        }
        Request::Revoke { id, expected, jobs } => (
            Some(Action::Revoke { id, expected, jobs }),
            json!({"disconnected":true}),
        ),
    };
    Ok(result)
}

#[cfg(test)]
#[tokio::test]
async fn manual_result_accounts_are_reusable_but_public_results_need_no_account() {
    let h = crate::tests::http::Harness::with_pipelines(|_| async { Pipelines::default() }).await;
    let (org, _, _) = crate::tests::http::organizations::bootstrap(&h).await;
    let session = h.login().await;
    let path = format!("/api/organizations/{org}/integrations");
    let save = async |name: String, job: Value, secret: Value| {
        let body =
            json!({"id":Uuid::now_v7(),"name":name,"configuration":{"job":job,"secret":secret}});
        h.write(reqwest::Method::POST, &path, &session, body).await
    };
    for job in [
        json!({"provider":"sonarqube","endpoint":"https://sonarcloud.io","project":"team","branch":"main"}),
        json!({"provider":"github_checks","repository":"team/project","app_id":42,"check_name":"verify"}),
        json!({"provider":"codecov","repository":"team/project","minimum":80}),
    ] {
        let provider = job["provider"].as_str().unwrap();
        let count = list(&h.server, org).await.unwrap().len();
        save(format!("{provider} public"), job.clone(), json!(""))
            .await
            .error_for_status()
            .unwrap();
        assert_eq!(list(&h.server, org).await.unwrap().len(), count);
        save(
            format!("{provider} private"),
            job.clone(),
            json!("fixture-token"),
        )
        .await
        .error_for_status()
        .unwrap();
        let account = list(&h.server, org).await.unwrap().pop().unwrap();
        let reference = json!(Reference::from(&account));
        save(format!("{provider} reuse"), job.clone(), reference.clone())
            .await
            .error_for_status()
            .unwrap();
        assert_eq!(list(&h.server, org).await.unwrap().len(), count + 1);
        if provider == "sonarqube" {
            let mut changed = job.clone();
            changed["endpoint"] = json!("https://sonarcloud.io/another");
            assert_eq!(
                save("other".into(), changed, reference).await.status(),
                StatusCode::CONFLICT
            );
        }
    }
    let entries = entries(&h.server, org).await.unwrap();
    let (groups, remainder) = entries.as_chunks::<3>();
    assert!(remainder.is_empty());
    for [public, private, reused] in groups {
        assert!(public.authorization.is_none());
        assert!(private.authorization.is_some());
        assert_eq!(private.authorization, reused.authorization);
    }
    h.close().await;
}

#[cfg(test)]
#[test]
fn gitlab_status_accounts_cannot_dispatch_pipelines() {
    for (provider, dispatch) in [(Provider::Gitlab, true), (Provider::GitlabStatus, false)] {
        let account = Account {
            id: Uuid::now_v7(),
            version: 0,
            identity: Identity::Token {
                provider,
                name: "CI".into(),
                endpoint: None,
            },
        };
        assert!(account.require_token(Provider::GitlabStatus, None).is_ok());
        assert_eq!(
            account.require_token(Provider::Gitlab, None).is_ok(),
            dispatch
        );
    }
}
