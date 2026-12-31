//! Read Git-backed deployment outcomes. Each request stays on a fixed provider API.
use super::*;
use crate::config::valid_repository_component as component;

const PAGES: &str = "https://api.cloudflare.com/client/v4/accounts";
// Pages rejects the 50-item page size used by the other providers.
const PAGES_LIMIT: &str = "10";
const SITES: &str = "https://api.netlify.com/api/v1/sites";
const SERVICES: &str = "https://api.render.com/v1/services";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Vercel {
    pub(super) team_id: String,
    pub(super) project_id: String,
    pub(super) environment: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Netlify {
    site_id: String,
    context: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CloudflarePages {
    pub(super) account_id: String,
    pub(super) project: String,
    pub(super) environment: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Render {
    pub(super) service_id: String,
}

pub(super) enum Target {
    Vercel(Vercel),
    Netlify(Netlify),
    CloudflarePages(CloudflarePages),
    Render(Render),
}

#[derive(Serialize)]
pub(super) struct Resource {
    pub id: String,
    pub name: String,
}

pub(super) enum Account {
    VercelTeams,
    CloudflareAccounts,
    Vercel(String),
    Netlify,
    CloudflarePages(String),
    Render,
}

fn pages_account(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn team(id: &str) -> bool {
    id.starts_with("team_") && component(id)
}

async fn fetch(
    request: reqwest::RequestBuilder,
    token: &str,
) -> std::result::Result<Value, ProviderError> {
    #[cfg(test)]
    let request = tests::route(request);
    http::send(request.bearer_auth(token)).await
}

impl Account {
    pub(super) async fn resources(&self, token: &str) -> Result<Value> {
        Ok(json!(self.list(token).await?))
    }

    pub(super) async fn list(&self, token: &str) -> Result<Vec<Resource>> {
        if !http::valid_token(token) {
            return Err(Error::Invalid("Enter a provider API token"));
        }
        let client =
            http::client().map_err(|_| Error::CellContract("Deployment client unavailable"))?;
        let request = match self {
            Self::VercelTeams => client
                .get("https://api.vercel.com/v2/teams")
                .query(&[("limit", "50")]),
            Self::CloudflareAccounts => client.get(PAGES).query(&[("per_page", "50")]),
            Self::Vercel(id) if team(id) => client
                .get("https://api.vercel.com/v10/projects")
                .query(&[("teamId", id.as_str()), ("limit", "50")]),
            Self::Netlify => client.get(SITES).query(&[("per_page", "50")]),
            Self::CloudflarePages(id) if pages_account(id) => client
                .get(format!("{PAGES}/{id}/pages/projects"))
                .query(&[("per_page", PAGES_LIMIT)]),
            Self::Render => client.get(SERVICES).query(&[("limit", "50")]),
            _ => {
                return Err(Error::Invalid(
                    "Enter a Vercel team ID or Cloudflare account ID",
                ));
            }
        };
        let page = fetch(request, token).await.map_err(|_| {
            Error::Invalid(match self {
                Self::CloudflareAccounts => "Could not list Cloudflare accounts. Check Account Settings Read access or set up manually.",
                Self::VercelTeams => "Could not list Vercel teams. Check team access or set up manually.",
                _ => "Could not list deployment resources. Check the account and token access.",
            })
        })?;
        self.options(&page)
    }

    fn options(&self, page: &Value) -> Result<Vec<Resource>> {
        let rows = match self {
            Self::VercelTeams => &page["teams"],
            Self::Vercel(_) if page.is_array() => page,
            Self::Vercel(_) => &page["projects"],
            Self::CloudflareAccounts | Self::CloudflarePages(_) if page["success"] == true => {
                &page["result"]
            }
            Self::CloudflareAccounts | Self::CloudflarePages(_) => {
                return Err(Error::Invalid("Cloudflare could not list resources"));
            }
            Self::Netlify | Self::Render => page,
        }
        .as_array()
        .ok_or(Error::Invalid("Invalid provider resource list"))?;
        // Provider responses can include environment variables and private settings.
        // Only send the resource selector and its display name to the browser.
        let resources = rows
            .iter()
            .take(50)
            .filter_map(|row| {
                let resource = if matches!(self, Self::Render) {
                    &row["service"]
                } else {
                    row
                };
                if let Self::Vercel(team_id) = self
                    && resource["accountId"] != team_id.as_str()
                {
                    return None;
                }
                let name = resource["name"].as_str()?;
                let id = if matches!(self, Self::CloudflarePages(_)) {
                    name
                } else {
                    resource["id"].as_str()?
                };
                let valid = match self {
                    Self::VercelTeams => team(id),
                    Self::CloudflareAccounts => pages_account(id),
                    _ => component(id),
                };
                (valid
                    && !name.is_empty()
                    && name.len() <= 256
                    && !name.chars().any(char::is_control))
                .then(|| Resource {
                    id: id.to_owned(),
                    name: name.to_owned(),
                })
            })
            .collect();
        Ok(resources)
    }
}

impl Target {
    pub(super) fn resource(&self) -> (Account, &str) {
        match self {
            Self::Vercel(job) => (Account::Vercel(job.team_id.clone()), &job.project_id),
            Self::Netlify(job) => (Account::Netlify, &job.site_id),
            Self::CloudflarePages(job) => (
                Account::CloudflarePages(job.account_id.clone()),
                &job.project,
            ),
            Self::Render(job) => (Account::Render, &job.service_id),
        }
    }

    pub(super) fn provider(&self) -> Provider {
        match self {
            Self::Vercel(_) => Provider::Vercel,
            Self::Netlify(_) => Provider::Netlify,
            Self::CloudflarePages(_) => Provider::CloudflarePages,
            Self::Render(_) => Provider::Render,
        }
    }

    pub(super) fn valid(&self) -> bool {
        let environment = |name: &str| matches!(name, "production" | "preview");
        match self {
            Self::Vercel(job) => {
                team(&job.team_id) && component(&job.project_id) && environment(&job.environment)
            }
            Self::Netlify(job) => {
                component(&job.site_id)
                    && matches!(
                        job.context.as_str(),
                        "production" | "deploy-preview" | "branch-deploy"
                    )
            }
            Self::CloudflarePages(job) => {
                pages_account(&job.account_id)
                    && component(&job.project)
                    && environment(&job.environment)
            }
            Self::Render(job) => component(&job.service_id),
        }
    }

    pub(super) fn label(&self) -> String {
        match self {
            Self::Vercel(job) => {
                format!("{} · {} · {}", job.team_id, job.project_id, job.environment)
            }
            Self::Netlify(job) => format!("{} · {}", job.site_id, job.context),
            Self::CloudflarePages(job) => {
                format!("{} · {} · {}", job.account_id, job.project, job.environment)
            }
            Self::Render(job) => job.service_id.clone(),
        }
    }

    fn request(&self, client: &reqwest::Client, sha: &str) -> reqwest::RequestBuilder {
        match self {
            Self::Vercel(job) => client.get("https://api.vercel.com/v7/deployments").query(&[
                ("teamId", job.team_id.as_str()),
                ("projectId", job.project_id.as_str()),
                ("sha", sha),
                ("limit", "50"),
            ]),
            Self::Netlify(job) => client
                .get(format!("{SITES}/{}/deploys", job.site_id))
                .query(&[("per_page", "50")]),
            Self::CloudflarePages(job) => client
                .get(format!(
                    "{PAGES}/{}/pages/projects/{}/deployments",
                    job.account_id, job.project
                ))
                .query(&[("env", job.environment.as_str()), ("per_page", PAGES_LIMIT)]),
            Self::Render(job) => client
                .get(format!("{SERVICES}/{}/deploys", job.service_id))
                .query(&[("limit", "50")]),
        }
    }

    pub(super) async fn lookup(
        &self,
        client: &reqwest::Client,
        token: &str,
        sha: &str,
    ) -> std::result::Result<Option<Outcome>, ProviderError> {
        let page = fetch(self.request(client, sha), token).await?;
        self.verify(&page, sha)
    }

    fn verify(
        &self,
        page: &Value,
        sha: &str,
    ) -> std::result::Result<Option<Outcome>, ProviderError> {
        let rows = match self {
            Self::Vercel(_) => &page["deployments"],
            Self::CloudflarePages(_) if page["success"] == true => &page["result"],
            Self::CloudflarePages(_) => return Err(ProviderError::Rejected),
            Self::Netlify(_) | Self::Render(_) => page,
        }
        .as_array()
        .ok_or(ProviderError::Rejected)?;
        let mut matching = rows.iter().filter(|row| self.matches(row, sha));
        let Some(row) = matching.next() else {
            return Ok(None);
        };
        if matching.next().is_some() {
            return Err(ProviderError::Rejected);
        }
        let (id, decision) = match self {
            Self::Vercel(job) => (&row["uid"], vercel(row, &job.environment)),
            Self::Netlify(_) => (&row["id"], netlify(row)),
            Self::CloudflarePages(_) => (&row["id"], pages(row)),
            Self::Render(_) => (&row["deploy"]["id"], render(&row["deploy"])),
        };
        let build = BuildId::Opaque(id.as_str().ok_or(ProviderError::Rejected)?.to_owned());
        if !build.valid() {
            return Err(ProviderError::Rejected);
        }
        let provider = self.provider().name();
        let (status, message) = match decision {
            None => (CheckStatus::InProgress, "is still deploying this commit"),
            Some(CheckConclusion::Success) => (CheckStatus::Completed, "confirmed the deployment"),
            Some(CheckConclusion::ActionRequired) => (
                CheckStatus::Completed,
                "could not confirm a completed deployment",
            ),
            Some(_) => (
                CheckStatus::Completed,
                "did not complete the deployment successfully",
            ),
        };
        Ok(Some(Outcome {
            build: Some(build),
            url: None,
            status,
            conclusion: decision,
            summary: format!("{provider} {message} for {}.", self.label()),
        }))
    }

    fn matches(&self, row: &Value, sha: &str) -> bool {
        match self {
            Self::Vercel(job) => {
                // The SHA query also searches user metadata. Require the Git source
                // itself, and distinguish an explicit null preview target from an absent field.
                row["ownerId"] == job.team_id
                    && row["projectId"] == job.project_id
                    && row["gitSource"]["sha"] == sha
                    && row["customEnvironment"].is_null()
                    && match job.environment.as_str() {
                        "preview" => row.get("target") == Some(&Value::Null),
                        "production" => row["target"] == "production",
                        _ => false,
                    }
            }
            Self::Netlify(job) => {
                row["site_id"] == job.site_id
                    && row["context"] == job.context
                    && row["commit_ref"] == sha
            }
            Self::CloudflarePages(job) => {
                row["project_name"] == job.project
                    && row["environment"] == job.environment
                    && row["deployment_trigger"]["metadata"]["commit_hash"] == sha
            }
            // Render scopes the list to the service in the URL. Image digests
            // don't identify a Git checkout.
            Self::Render(_) => row["deploy"]["commit"]["id"] == sha,
        }
    }
}

fn vercel(row: &Value, environment: &str) -> Option<CheckConclusion> {
    use CheckConclusion::*;
    match row["readyState"].as_str().unwrap_or_default() {
        "READY" if environment == "preview" || row["readySubstate"] == "PROMOTED" => Some(Success),
        "READY" if row["readySubstate"] == "ROLLING" || row["readySubstate"] == "STAGED" => None,
        "QUEUED" | "INITIALIZING" | "BUILDING" => None,
        "ERROR" => Some(Failure),
        "CANCELED" => Some(Cancelled),
        _ => Some(ActionRequired),
    }
}

fn netlify(row: &Value) -> Option<CheckConclusion> {
    use CheckConclusion::*;
    if row["skipped"] == true {
        return Some(Skipped);
    }
    match row["state"].as_str() {
        Some("ready") => Some(Success),
        Some("error") => Some(Failure),
        Some("canceled") => Some(Cancelled),
        Some(
            "new" | "enqueued" | "building" | "preparing" | "prepared" | "uploading" | "uploaded"
            | "processing",
        ) => None,
        _ => Some(ActionRequired),
    }
}

fn pages(row: &Value) -> Option<CheckConclusion> {
    use CheckConclusion::*;
    if row["is_skipped"] == true {
        return Some(Skipped);
    }
    if row["deployment_trigger"]["metadata"]["commit_dirty"] == true {
        return Some(ActionRequired);
    }
    let stage = &row["latest_stage"];
    match stage["status"].as_str() {
        Some("success") if stage["name"] == "deploy" => Some(Success),
        Some("success" | "idle" | "active") => None,
        Some("failure") => Some(Failure),
        Some("canceled") => Some(Cancelled),
        _ => Some(ActionRequired),
    }
}

fn render(deploy: &Value) -> Option<CheckConclusion> {
    use CheckConclusion::*;
    match deploy["status"].as_str() {
        Some("live") => Some(Success),
        Some(
            "created"
            | "queued"
            | "build_in_progress"
            | "update_in_progress"
            | "pre_deploy_in_progress",
        ) => None,
        Some("build_failed" | "update_failed" | "pre_deploy_failed") => Some(Failure),
        Some("canceled") => Some(Cancelled),
        _ => Some(ActionRequired),
    }
}

#[cfg(test)]
#[path = "deployments_tests.rs"]
mod tests;

#[cfg(test)]
pub(super) use tests::{FIXTURE, route};
