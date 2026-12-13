//! Read workflow results from Git mirrors without starting builds.
use super::*;
use crate::config::valid_repository_component as component;
use serde::Serialize;

const CIRCLE: &str = "https://circleci.com/api/v2";
const BITRISE: &str = "https://api.bitrise.io/v0.1/apps";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Circle {
    pub project_slug: String,
    pub workflow: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Bitrise {
    pub app_slug: String,
    pub workflow: String,
}

type Reply<T> = std::result::Result<T, ProviderError>;

async fn fetch<T: serde::de::DeserializeOwned>(request: reqwest::RequestBuilder) -> Reply<T> {
    #[cfg(test)]
    let request = deployments::tests::route(request);
    http::send(request).await
}

fn client() -> Result<reqwest::Client> {
    http::client().map_err(|_| Error::CellContract("Workflow client unavailable"))
}

fn unique<T>(mut matches: impl Iterator<Item = T>) -> Reply<Option<T>> {
    let first = matches.next();
    if matches.next().is_some() {
        return Err(ProviderError::Rejected);
    }
    Ok(first)
}

fn outcome(id: String, url: String, conclusion: Option<CheckConclusion>) -> Outcome {
    Outcome {
        build: Some(BuildId::Opaque(id)),
        url: Some(url),
        status: if conclusion.is_some() {
            CheckStatus::Completed
        } else {
            CheckStatus::InProgress
        },
        conclusion,
        summary: match conclusion {
            None => "Workflow in progress for this commit.",
            Some(CheckConclusion::Success) => "Workflow passed for this commit.",
            Some(CheckConclusion::ActionRequired) => {
                "Could not verify the workflow state for this commit."
            }
            Some(_) => "Workflow did not pass for this commit.",
        }
        .into(),
    }
}

fn project(slug: &str) -> bool {
    slug.split_once('/').is_some_and(|(vcs, repo)| {
        matches!(vcs, "gh" | "bb" | "circleci") && results::valid_repository(repo)
    })
}

#[derive(Deserialize)]
struct Page<T> {
    items: Vec<T>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
struct Pipeline {
    project_slug: String,
    id: Uuid,
    number: u64,
    vcs: Option<Revision>,
}

#[derive(Deserialize)]
struct Revision {
    revision: Option<String>,
}

#[derive(Deserialize)]
struct Workflow {
    project_slug: String,
    pipeline_id: Uuid,
    id: Uuid,
    name: String,
    status: String,
}

async fn workflows(
    client: &reqwest::Client,
    token: &str,
    slug: &str,
    pipeline: Uuid,
) -> Reply<Vec<Workflow>> {
    let page: Page<Workflow> = fetch(
        client
            .get(format!("{CIRCLE}/pipeline/{pipeline}/workflow"))
            .header("Circle-Token", token),
    )
    .await?;
    // A second workflow with the same name could be a rerun. Never pick a
    // winner from an incomplete list, or trust a result from another pipeline.
    if page.next_page_token.is_some()
        || page
            .items
            .iter()
            .any(|w| w.pipeline_id != pipeline || w.project_slug != slug || w.id.is_nil())
    {
        return Err(ProviderError::Rejected);
    }
    Ok(page.items)
}

pub(super) async fn pipelines(token: &str) -> Result<Vec<(String, String, Uuid)>> {
    let page: Page<Pipeline> = fetch(
        client()?
            .get(format!("{CIRCLE}/pipeline"))
            .header("Circle-Token", token),
    )
    .await
    .map_err(|_| {
        Error::Invalid("Could not list CircleCI pipelines. Check your personal API token.")
    })?;
    Ok(page
        .items
        .into_iter()
        .take(50)
        .filter(|p| project(&p.project_slug) && !p.id.is_nil())
        .map(|p| {
            (
                format!("{} #{}", p.project_slug, p.number),
                p.project_slug,
                p.id,
            )
        })
        .collect())
}

pub(super) async fn circle_names(token: &str, slug: &str, pipeline: Uuid) -> Result<Vec<String>> {
    let rows = workflows(&client()?, token, slug, pipeline)
        .await
        .map_err(|_| {
            Error::Invalid(
                "Could not verify CircleCI workflows. Choose another pipeline or check access.",
            )
        })?;
    Ok(names(rows.into_iter().map(|w| w.name)))
}

fn names(rows: impl Iterator<Item = String>) -> Vec<String> {
    let mut items: Vec<_> = rows.filter(|name| results::valid_name(name)).collect();
    items.sort_unstable();
    items.dedup();
    items.truncate(50);
    items
}

impl Circle {
    pub(super) fn valid(&self) -> bool {
        project(&self.project_slug) && results::valid_name(&self.workflow)
    }

    pub(super) async fn lookup(
        &self,
        client: &reqwest::Client,
        token: &str,
        sha: &str,
    ) -> Reply<Option<Outcome>> {
        use CheckConclusion::*;
        let slug = &self.project_slug;
        let page: Page<Pipeline> = fetch(
            client
                .get(format!("{CIRCLE}/project/{slug}/pipeline"))
                .header("Circle-Token", token),
        )
        .await?;
        let Some(pipeline) = unique(page.items.into_iter().filter(|p| {
            p.project_slug == *slug
                && p.vcs.as_ref().and_then(|v| v.revision.as_deref()) == Some(sha)
        }))?
        else {
            return Ok(None);
        };
        if pipeline.id.is_nil() {
            return Err(ProviderError::Rejected);
        }
        let rows = workflows(client, token, slug, pipeline.id).await?;
        let Some(workflow) = unique(rows.into_iter().filter(|w| w.name == self.workflow))? else {
            return Ok(None);
        };
        let conclusion = match workflow.status.as_str() {
            "success" => Some(Success),
            "running" | "on_hold" | "failing" => None,
            "failed" | "error" => Some(Failure),
            "canceled" => Some(Cancelled),
            "not_run" => Some(Skipped),
            _ => Some(ActionRequired),
        };
        let id = workflow.id.to_string();
        let url = format!(
            "https://app.circleci.com/pipelines/{slug}/{}/workflows/{id}",
            pipeline.number
        );
        Ok(Some(outcome(id, url, conclusion)))
    }
}

#[derive(Deserialize)]
struct Data<T> {
    data: Vec<T>,
}

#[derive(Deserialize)]
pub(super) struct App {
    pub slug: String,
    pub title: String,
}

pub(super) async fn apps(token: &str) -> Result<Vec<App>> {
    let page: Data<App> = fetch(
        client()?
            .get(BITRISE)
            .header("Authorization", token)
            .query(&[("limit", "50")]),
    )
    .await
    .map_err(|_| Error::Invalid("Could not list Bitrise apps. Check your API token."))?;
    Ok(page
        .data
        .into_iter()
        .take(50)
        .filter(|app| component(&app.slug) && results::valid_name(&app.title))
        .collect())
}

pub(super) async fn bitrise_names(token: &str, app: &str) -> Result<Vec<String>> {
    let page: Data<String> = fetch(
        client()?
            .get(format!("{BITRISE}/{app}/build-workflows"))
            .header("Authorization", token),
    )
    .await
    .map_err(|_| Error::Invalid("Could not list Bitrise workflows. Check app access."))?;
    Ok(names(page.data.into_iter()))
}

#[derive(Deserialize)]
struct Build {
    slug: String,
    commit_hash: Option<String>,
    triggered_workflow: Option<String>,
    status: u64,
}

impl Bitrise {
    pub(super) fn valid(&self) -> bool {
        component(&self.app_slug) && results::valid_name(&self.workflow)
    }

    pub(super) async fn lookup(
        &self,
        client: &reqwest::Client,
        token: &str,
        sha: &str,
    ) -> Reply<Option<Outcome>> {
        use CheckConclusion::*;
        let page: Data<Build> = fetch(
            client
                .get(format!("{BITRISE}/{}/builds", self.app_slug))
                .header("Authorization", token)
                .query(&[("workflow", self.workflow.as_str()), ("limit", "50")]),
        )
        .await?;
        let Some(build) = unique(page.data.into_iter().filter(|b| {
            b.commit_hash.as_deref() == Some(sha)
                && b.triggered_workflow.as_deref() == Some(&self.workflow)
        }))?
        else {
            return Ok(None);
        };
        if !component(&build.slug) {
            return Err(ProviderError::Rejected);
        }
        let conclusion = match build.status {
            0 => None,
            1 => Some(Success),
            2 => Some(Failure),
            // Bitrise calls 4 "aborted with success". It didn't finish the workflow.
            3 | 4 => Some(Cancelled),
            _ => Some(ActionRequired),
        };
        let url = format!("https://app.bitrise.io/build/{}", build.slug);
        Ok(Some(outcome(build.slug, url, conclusion)))
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{SETTINGS, open_pull, require, required_check};
    use super::*;
    use crate::tests::http::Harness;
    use reqwest::Method;

    #[tokio::test(flavor = "multi_thread")]
    async fn required_workflow_uses_the_pull_revision_and_aborted_builds_never_pass() {
        let h = Harness::with_pipelines(|_| async { Pipelines::default() }).await;
        let alice = h.login().await;
        let (_source, _write, head, base) = open_pull(&h, &alice).await;
        let pipeline = Uuid::now_v7();
        let workflow = Uuid::now_v7();
        let sha = head.clone();
        let handler = move |headers: HeaderMap, uri: axum::http::Uri| async move {
            Json(match uri.path() {
                "/circleci.com/api/v2/project/gh/team/source/pipeline" => {
                    assert_eq!(headers["circle-token"], "fixture-token");
                    json!({"items":[
                        {"project_slug":"gh/team/source","id":Uuid::now_v7(),"number":1,"vcs":{"revision":base}},
                        {"project_slug":"gh/team/source","id":pipeline,"number":2,"vcs":{"revision":sha}}
                    ]})
                }
                path if path == format!("/circleci.com/api/v2/pipeline/{pipeline}/workflow") => {
                    assert_eq!(headers["circle-token"], "fixture-token");
                    json!({"items":[{"project_slug":"gh/team/source","pipeline_id":pipeline,"id":workflow,"name":"tests","status":"success"}]})
                }
                "/api.bitrise.io/v0.1/apps/mobile/builds" => {
                    assert_eq!(headers["authorization"], "fixture-token");
                    assert_eq!(uri.query(), Some("workflow=ios&limit=50"));
                    json!({"data":[
                        {"slug":"old","commit_hash":base,"triggered_workflow":"ios","status":1},
                        {"slug":"other","commit_hash":sha,"triggered_workflow":"android","status":1},
                        {"slug":"current","commit_hash":sha,"triggered_workflow":"ios","status":4}
                    ]})
                }
                _ => panic!("unexpected request {uri}"),
            })
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, Router::new().fallback(get(handler)))
                .await
                .unwrap()
        });
        let circle = Uuid::now_v7();
        let bitrise = Uuid::now_v7();
        for (id, job) in [
            (
                circle,
                json!({"provider":"circleci","project_slug":"gh/team/source","workflow":"tests"}),
            ),
            (
                bitrise,
                json!({"provider":"bitrise","app_slug":"mobile","workflow":"ios"}),
            ),
        ] {
            let setup = json!({"id":id,"name":job["provider"],"configuration":{"job":job,"secret":"fixture-token"}});
            let saved = h
                .write(
                    Method::POST,
                    &format!("{SETTINGS}/configure"),
                    &alice,
                    setup,
                )
                .await
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            assert_eq!(saved, json!({"attached":true}));
        }
        require(&h, &alice, circle, false).await;
        let repo = &h.server.repositories.values()[0];
        deployments::tests::FIXTURE
            .scope(origin, sweep(&h.server, repo, None))
            .await
            .unwrap();
        assert_eq!(required_check(&h, &alice).await["state"], "success");
        for (id, build, conclusion) in [
            (circle, workflow.to_string(), "success"),
            (bitrise, "current".to_owned(), "cancelled"),
        ] {
            let runs = h.json(&format!("{SETTINGS}/{id}/runs"), &alice).await;
            assert_eq!(runs[0]["oid"], head);
            assert_eq!(runs[0]["build"], build);
            assert_eq!(runs[0]["conclusion"], conclusion);
        }
        task.abort();
        h.close().await;
    }
}
