//! Register a private GitHub App, then bind a selected result or workflow.
use super::*;
use crate::cells::organization::integrations::GithubApp;
use crate::config::{pinned, valid_repository_component};
use github::api_request;
use jsonwebtoken::EncodingKey;
use reqwest::Method;

#[derive(Deserialize, Serialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(super) enum Purpose {
    GithubActions,
    GithubChecks,
}

#[derive(Deserialize)]
#[serde(tag = "step", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Step {
    Register {
        code: String,
        provider: Purpose,
    },
    Repositories {
        state: String,
    },
    Choices {
        state: String,
        repository_id: u64,
        github_app: Option<String>,
        sample_branch: Option<String>,
    },
}

#[derive(Deserialize, Serialize)]
pub(super) struct Registration {
    pub id: u64,
    pub slug: String,
    pub pem: String,
}

#[derive(Deserialize)]
struct Account {
    login: String,
}

#[derive(Deserialize)]
struct Installation {
    id: u64,
    app_id: u64,
    app_slug: String,
    account: Account,
    permissions: Value,
    suspended_at: Option<String>,
}

#[derive(Deserialize)]
struct Repositories {
    repositories: Vec<Repo>,
}

#[derive(Deserialize, Serialize)]
struct Repo {
    id: u64,
    full_name: String,
    default_branch: String,
    private: bool,
}

pub(super) async fn setup(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(org): Path<Uuid>,
    Json(input): Json<Step>,
) -> Result<Json<Value>> {
    let actor = owner(&server, &principal, org).await?;
    let response = exchange(&server, org, actor, input).await?;
    owner(&server, &principal, org).await?;
    Ok(Json(response))
}

async fn api<T: serde::de::DeserializeOwned>(request: reqwest::RequestBuilder) -> Result<T> {
    http::send(request).await.map_err(|_| Error::Invalid(
        "GitHub could not complete setup. Check App installation, permissions and repository access.",
    ))
}

impl Purpose {
    pub(super) fn require(self, app: &GithubApp) -> Result<()> {
        match self {
            Self::GithubActions if app.actions => Ok(()),
            Self::GithubChecks if app.checks => Ok(()),
            _ => Err(Error::Invalid(
                "This GitHub installation lacks the required permissions",
            )),
        }
    }
}

impl Registration {
    pub(super) async fn verify(&self) -> Result<GithubApp> {
        if self.pem.len() > 16384 {
            return Err(Error::Invalid("GitHub App key too large"));
        }
        let client =
            http::client().map_err(|_| Error::CellContract("GitHub client unavailable"))?;
        let installations: Vec<Installation> =
            api(api_request(&client, Method::GET, "app/installations").bearer_auth(self.jwt()?))
                .await?;
        let [installation] = installations.as_slice() else {
            return Err(Error::Invalid(
                "Install the private App on one account, then refresh repositories.",
            ));
        };
        if installation.app_id != self.id
            || app::number(installation.id).is_err()
            || installation.suspended_at.is_some()
            || !valid_repository_component(&installation.app_slug)
            || !valid_repository_component(&installation.account.login)
        {
            return Err(Error::Invalid(
                "Expected an active installation of this GitHub App",
            ));
        }
        let permissions = &installation.permissions;
        let readable = |value: &Value| matches!(value.as_str(), Some("read" | "write"));
        if !readable(&permissions["contents"]) {
            return Err(Error::Invalid(
                "The GitHub installation needs Contents read access",
            ));
        }
        Ok(GithubApp {
            app_id: self.id,
            installation: installation.id,
            slug: installation.app_slug.clone(),
            account: installation.account.login.clone(),
            actions: permissions["actions"] == "write",
            checks: readable(&permissions["checks"]),
        })
    }

    fn jwt(&self) -> Result<String> {
        let invalid = |_| Error::Invalid("GitHub App key unavailable");
        let key = EncodingKey::from_rsa_pem(self.pem.as_bytes()).map_err(invalid)?;
        github::jwt(self.id, &key)
            .map_err(|_| Error::Invalid("Could not authenticate the GitHub App"))
    }
}

async fn exchange(server: &Server, org: Uuid, actor: Uuid, input: Step) -> Result<Value> {
    key(server)?;
    let client = http::client().map_err(|_| Error::CellContract("GitHub client unavailable"))?;
    let (state, selection) = match input {
        Step::Register { code, provider } => {
            if !valid_repository_component(&code) {
                return Err(Error::Invalid("Invalid GitHub App registration code"));
            }
            let app: Registration = api(api_request(
                &client,
                Method::POST,
                &format!("app-manifests/{code}/conversions"),
            ))
            .await?;
            if !valid_repository_component(&app.slug)
                || app::number(app.id).is_err()
                || app.pem.len() > 16384
            {
                return Err(Error::Invalid("Invalid GitHub App registration"));
            }
            app.jwt()?;
            let state = issue(
                server,
                org,
                actor,
                b"github-app",
                (provider, Uuid::now_v7(), &app),
            )?;
            return Ok(json!({"state":state,"slug":app.slug}));
        }
        Step::Repositories { state } => (state, None),
        Step::Choices {
            state,
            repository_id,
            github_app,
            sample_branch,
        } => (state, Some((repository_id, github_app, sample_branch))),
    };
    let (purpose, reference): (Purpose, vault::Reference) =
        read(server, org, actor, b"github-selection", &state)?;
    let (info, pem) = vault::resolve(server, org, reference).await?;
    let info = info.github()?;
    purpose.require(info)?;
    let app = Registration {
        id: info.app_id,
        slug: info.slug.clone(),
        pem,
    };
    let jwt = app.jwt()?;
    #[derive(Deserialize)]
    struct Token {
        token: String,
    }
    let mint = || {
        api_request(
            &client,
            Method::POST,
            &format!("app/installations/{}/access_tokens", info.installation),
        )
        .bearer_auth(&jwt)
    };
    let metadata: Token = api(mint().json(&json!({"permissions":{"metadata":"read"}}))).await?;
    let page: Repositories = api(
        api_request(&client, Method::GET, "installation/repositories")
            .query(&[("per_page", "50")])
            .bearer_auth(metadata.token),
    )
    .await?;
    // Re-read the installation on selection. Never trust repository names or branch pins from the browser.
    let mut repos = page.repositories.into_iter().take(50).filter(|repo| {
        (repo.private || matches!(purpose, Purpose::GithubChecks))
            && results::valid_repository(&repo.full_name)
            && app::number(repo.id).is_ok()
            && crate::config::valid_repository_branch(&repo.default_branch)
    });
    let Some((id, slug, sample_branch)) = selection else {
        return Ok(json!({"repositories":repos.collect::<Vec<_>>()}));
    };
    let repo = repos
        .find(|repo| repo.id == id)
        .ok_or(Error::Invalid("Select a repository accessible to the App"))?;
    if matches!(purpose, Purpose::GithubActions) && sample_branch.is_some() {
        return Err(Error::Invalid("Only GitHub Checks accepts a sample branch"));
    }
    let permissions = match purpose {
        Purpose::GithubActions => json!({"contents":"read","actions":"read"}),
        Purpose::GithubChecks => json!({"contents":"read","checks":"read"}),
    };
    let token: Token =
        api(mint().json(&json!({"repository_ids":[id],"permissions":permissions}))).await?;
    let get = |suffix: &str| {
        api_request(
            &client,
            Method::GET,
            &format!("repos/{}/{suffix}", repo.full_name),
        )
        .bearer_auth(&token.token)
    };
    #[derive(Deserialize)]
    struct Commit {
        sha: String,
    }
    #[derive(Deserialize)]
    struct Branch {
        name: String,
        commit: Commit,
    }
    // Branch tips only supply check names and publishers. Never use a
    // user-selected sample as the control revision for a dispatched job.
    let branch = sample_branch.as_deref().unwrap_or(&repo.default_branch);
    let mut branches = Vec::new();
    let mut sample = None;
    if matches!(purpose, Purpose::GithubChecks) {
        let page: Vec<Branch> = api(get("branches").query(&[("per_page", "50")])).await?;
        branches.push(repo.default_branch.clone());
        for row in page.into_iter().take(50) {
            if !pinned(&row.name, &row.commit.sha) {
                continue;
            }
            if row.name == branch {
                sample = Some(row.commit);
            }
            if row.name != repo.default_branch {
                branches.push(row.name);
            }
        }
    }
    let head = match sample {
        Some(commit) => commit,
        // The default can fall outside the first page on a busy mirror.
        None if branch == repo.default_branch => {
            let commits: Vec<Commit> =
                api(get("commits").query(&[("sha", branch), ("per_page", "1")])).await?;
            commits
                .into_iter()
                .next()
                .filter(|c| pinned(branch, &c.sha))
                .ok_or(Error::Invalid("No commit found on the default branch"))?
        }
        None => return Err(Error::Invalid("Choose an available sample branch")),
    };
    let items = match purpose {
        Purpose::GithubActions => {
            #[derive(Deserialize)]
            struct Workflows {
                workflows: Vec<Workflow>,
            }
            #[derive(Deserialize)]
            struct Workflow {
                id: u64,
                name: String,
                state: String,
            }
            let page: Workflows =
                api(get("actions/workflows").query(&[("per_page", "50")])).await?;
            page.workflows
                .into_iter()
                .take(50)
                .filter(|w| w.state == "active" && app::number(w.id).is_ok())
                .map(|w| Resource {
                    id: w.id,
                    name: w.name,
                })
                .collect()
        }
        Purpose::GithubChecks => {
            results::resources(
                results::Mirror::Github(repo.full_name.clone(), slug.clone()),
                &head.sha,
                &token.token,
            )
            .await?
        }
    };
    let mut choices = Vec::new();
    for item in items {
        let job = match purpose {
            Purpose::GithubActions => Job::GithubActions(GitHubActionsJob {
                app_id: app.id,
                installation: info.installation,
                repository: repo.full_name.clone(),
                repository_id: repo.id,
                workflow: item.id,
                branch: repo.default_branch.clone(),
                commit: head.sha.clone(),
            }),
            Purpose::GithubChecks => Job::GithubChecks(results::GithubChecks {
                repository: repo.full_name.clone(),
                app_id: item.id,
                github_app: slug.clone(),
                check_name: item.name.clone(),
                reader: Some(github::Installation {
                    app_id: app.id,
                    installation: info.installation,
                    repository_id: repo.id,
                }),
            }),
        };
        let grant = issue(
            server,
            org,
            actor,
            b"setup-choice-v2",
            Configuration {
                job,
                secret: vault::Access::Saved(reference),
                policies: vec![],
            },
        )?;
        choices.push(json!({"name":item.name,"id":item.id,"grant":grant}));
    }
    Ok(json!({"choices":choices,"branches":branches,"branch":branch,"sha":head.sha}))
}

#[cfg(test)]
#[path = "github_setup_tests.rs"]
mod tests;
