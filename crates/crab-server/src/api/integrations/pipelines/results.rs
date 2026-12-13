//! Read existing commit results without starting a build or issuing checkout credentials.
use super::*;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GithubChecks {
    pub repository: String,
    pub app_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader: Option<github::Installation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_app: Option<String>,
    pub check_name: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GitlabStatus {
    pub(super) project_id: u64,
    pub(super) author_id: u64,
    pub(super) status_name: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Codecov {
    repository: String,
    minimum: u8,
}

pub(super) enum Source {
    Deployment(deployments::Target),
    Sonar(sonar::Job),
    Codecov(Codecov),
    Circle(workflows::Circle),
    Bitrise(workflows::Bitrise),
    Github(GithubChecks),
    Gitlab(GitlabStatus),
}

pub(super) struct Reader {
    source: Source,
    client: reqwest::Client,
    secret: String,
}

pub(super) fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && s.trim() == s && !s.chars().any(char::is_control)
}
pub(super) fn valid_repository(s: &str) -> bool {
    s.split_once('/').is_some_and(|(owner, repo)| {
        [owner, repo]
            .into_iter()
            .all(crate::config::valid_repository_component)
    })
}

fn authenticated(request: reqwest::RequestBuilder, token: &str) -> reqwest::RequestBuilder {
    if token.is_empty() {
        request
    } else {
        request.bearer_auth(token)
    }
}

fn github_checks(
    client: &reqwest::Client,
    repo: &str,
    sha: &str,
    token: &str,
) -> reqwest::RequestBuilder {
    let request = github::api_request(
        client,
        reqwest::Method::GET,
        &format!("repos/{repo}/commits/{sha}/check-runs"),
    )
    .query(&[("filter", "latest")]);
    authenticated(request, token)
}

fn gitlab_statuses(
    client: &reqwest::Client,
    project: u64,
    sha: &str,
    token: &str,
) -> reqwest::RequestBuilder {
    client
        .get(format!(
            "https://gitlab.com/api/v4/projects/{project}/repository/commits/{sha}/statuses"
        ))
        .header("PRIVATE-TOKEN", token)
        .query(&[("all", "false")])
}

async fn mirrored<T: serde::de::DeserializeOwned>(
    request: reqwest::RequestBuilder,
) -> std::result::Result<Option<T>, ProviderError> {
    let response = request
        .send()
        .await
        .map_err(|_| ProviderError::Unconfirmed)?;
    // A mirror can receive the commit after Crab observes the push.
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    http::json(response).await.map(Some)
}

pub(super) enum Mirror {
    Github(String, Option<String>),
    Gitlab(u64),
}

pub(super) async fn resources(
    mirror: Mirror,
    sha: &str,
    secret: &str,
) -> Result<Vec<managed::Resource>> {
    statuses::parse_oid(sha)?;
    let client = http::client().map_err(|_| Error::CellContract("Results client unavailable"))?;
    let failed = |_| {
        Error::Invalid("Could not read results. Check the project, commit SHA and token access.")
    };
    let mut found = Vec::new();
    let mut add = |oid: String, name: String, publisher: Option<Publisher>| {
        if let Some(Publisher { id, .. }) = publisher
            && oid == sha
            && valid_name(&name)
            && app::number(id).is_ok()
        {
            found.push(managed::Resource { id, name });
        }
    };
    match mirror {
        Mirror::Github(repo, slug)
            if valid_publisher(slug.as_deref())
                && valid_repository(&repo)
                && (secret.is_empty() || http::valid_token(secret)) =>
        {
            let request = github_checks(&client, &repo, sha, secret).query(&[("per_page", "50")]);
            let checks: Checks = http::send(request).await.map_err(failed)?;
            for check in checks.check_runs {
                if check.matches_app(slug.as_deref()) {
                    add(check.head_sha, check.name, check.app);
                }
            }
        }
        Mirror::Gitlab(project) if app::number(project).is_ok() && http::valid_token(secret) => {
            let request =
                gitlab_statuses(&client, project, sha, secret).query(&[("per_page", "50")]);
            #[cfg(test)]
            let request = deployments::tests::route(request);
            let statuses: Vec<Status> = http::send(request).await.map_err(failed)?;
            for status in statuses {
                add(status.sha, status.name, status.author);
            }
        }
        _ => return Err(Error::Invalid("Invalid result source or token")),
    }
    found.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    found.dedup_by(|a, b| a.id == b.id && a.name == b.name);
    found.truncate(50);
    Ok(found)
}

impl Reader {
    pub(super) fn new(server: &Server, source: Source, secret: String) -> Result<Self> {
        let optional_token = secret.is_empty() || http::valid_token(&secret);
        let valid = match &source {
            Source::Deployment(target) => target.valid() && http::valid_token(&secret),
            Source::Sonar(_) => optional_token,
            Source::Circle(job) => job.valid() && http::valid_token(&secret),
            Source::Bitrise(job) => job.valid() && http::valid_token(&secret),
            Source::Codecov(job) => {
                valid_repository(&job.repository)
                    && (1..=100).contains(&job.minimum)
                    && optional_token
            }
            Source::Github(job) => {
                valid_repository(&job.repository)
                    && valid_publisher(job.github_app.as_deref())
                    && app::number(job.app_id).is_ok()
                    && valid_name(&job.check_name)
                    && job
                        .reader
                        .as_ref()
                        .map_or(optional_token, |reader| reader.valid(&secret))
            }
            Source::Gitlab(job) => {
                app::number(job.project_id).is_ok()
                    && app::number(job.author_id).is_ok()
                    && valid_name(&job.status_name)
                    && http::valid_token(&secret)
            }
        };
        if !valid {
            return Err(Error::Invalid(
                "Invalid result source, publisher, check name or token",
            ));
        }
        let client = match &source {
            Source::Sonar(job) => job.client(server)?,
            _ => http::client().map_err(|_| Error::CellContract("Results client unavailable"))?,
        };
        Ok(Self {
            source,
            client,
            secret,
        })
    }

    pub(super) fn provider(&self) -> Provider {
        match self.source {
            Source::Deployment(ref target) => target.provider(),
            Source::Sonar(_) => Provider::Sonarqube,
            Source::Codecov(_) => Provider::Codecov,
            Source::Circle(_) => Provider::Circleci,
            Source::Bitrise(_) => Provider::Bitrise,
            Source::Github(_) => Provider::GithubChecks,
            Source::Gitlab(_) => Provider::GitlabStatus,
        }
    }

    pub(super) fn label(&self) -> String {
        match &self.source {
            Source::Deployment(target) => target.label(),
            Source::Sonar(job) => job.label(),
            Source::Circle(job) => format!("{} · {}", job.project_slug, job.workflow),
            Source::Bitrise(job) => format!("{} · {}", job.app_slug, job.workflow),
            Source::Codecov(job) => format!("{} · ≥ {}% coverage", job.repository, job.minimum),
            Source::Github(job) => format!(
                "{} · {} · {} {}",
                job.repository,
                job.check_name,
                job.github_app.as_deref().unwrap_or("App"),
                job.app_id
            ),
            Source::Gitlab(job) => format!(
                "Project {} · {} · author {}",
                job.project_id, job.status_name, job.author_id
            ),
        }
    }

    pub(super) async fn inspect(&self, sha: Option<&str>) -> Result<Value> {
        if let Source::Deployment(target) = &self.source {
            let (account, selected) = target.resource();
            let items = account.resources(&self.secret).await?;
            return Ok(json!({"items":items, "selected":selected}));
        }
        let sha = sha.ok_or(Error::Invalid("Enter a commit SHA with a published result"))?;
        statuses::parse_oid(sha)?;
        let outcome = self
            .lookup(sha)
            .await
            .map_err(|_| {
                Error::Invalid(
                    "Could not verify the provider result. Check the source and permissions.",
                )
            })?
            .ok_or(Error::Invalid("No matching result for this commit"))?;
        Ok(json!({"message":outcome.summary}))
    }

    async fn lookup(&self, sha: &str) -> std::result::Result<Option<Outcome>, ProviderError> {
        match &self.source {
            Source::Circle(job) => job.lookup(&self.client, &self.secret, sha).await,
            Source::Bitrise(job) => job.lookup(&self.client, &self.secret, sha).await,
            Source::Deployment(target) => target.lookup(&self.client, &self.secret, sha).await,
            Source::Sonar(job) => job.lookup(&self.client, &self.secret, sha).await,
            Source::Codecov(job) => {
                let (owner, repo) = job
                    .repository
                    .split_once('/')
                    .ok_or(ProviderError::Rejected)?;
                let url = format!(
                    "https://api.codecov.io/api/v2/github/{owner}/repos/{repo}/commits/{sha}/"
                );
                let request = authenticated(self.client.get(url), &self.secret);
                let Some(commit) = mirrored(request).await? else {
                    return Ok(None);
                };
                job.verify(sha, commit)
            }
            Source::Github(job) => {
                let token;
                let credential = if let Some(reader) = &job.reader {
                    token = reader.checks_token(&self.client, &self.secret).await?;
                    &token
                } else {
                    &self.secret
                };
                let request =
                    github_checks(&self.client, &job.repository, sha, credential).query(&[
                        ("app_id", job.app_id.to_string()),
                        ("check_name", job.check_name.clone()),
                        ("per_page", "2".into()),
                    ]);
                let Some(page) = mirrored(request).await? else {
                    return Ok(None);
                };
                job.verify(sha, page)
            }
            Source::Gitlab(job) => {
                let request = gitlab_statuses(&self.client, job.project_id, sha, &self.secret)
                    .query(&[("name", job.status_name.as_str()), ("per_page", "2")]);
                let Some(page) = mirrored(request).await? else {
                    return Ok(None);
                };
                job.verify(sha, page)
            }
        }
    }

    pub(super) async fn poll(&self, run: &cell::Run) -> Outcome {
        let result = self.lookup(&run.target.oid).await;
        self.outcome(run, result)
    }

    fn outcome(
        &self,
        run: &cell::Run,
        result: std::result::Result<Option<Outcome>, ProviderError>,
    ) -> Outcome {
        let provider = self.provider().name();
        let mut outcome = Outcome {
            build: run.build.clone(),
            url: run.details_url().map(str::to_owned),
            status: CheckStatus::Queued,
            conclusion: None,
            summary: format!(
                "Waiting for {provider} on this exact commit. Check the mirror and token access."
            ),
        };
        match result {
            Ok(None) | Err(ProviderError::Unconfirmed) => (),
            // Never switch a pending result to a different run under the same name.
            Ok(Some(found)) if run.build.is_none() || run.build == found.build => {
                return found;
            }
            _ => {
                outcome.status = CheckStatus::Completed;
                outcome.conclusion = Some(CheckConclusion::ActionRequired);
                outcome.summary = format!(
                    "Could not verify a unique {provider} result. Check the source, settings and permissions."
                );
            }
        }
        outcome
    }
}

#[derive(Deserialize)]
struct Publisher {
    id: u64,
    slug: Option<String>,
}

#[derive(Deserialize)]
struct Checks {
    total_count: u64,
    check_runs: Vec<Check>,
}

#[derive(Deserialize)]
struct Check {
    id: u64,
    app: Option<Publisher>,
    head_sha: String,
    name: String,
    html_url: Option<String>,
    status: String,
    conclusion: Option<String>,
}

fn valid_publisher(slug: Option<&str>) -> bool {
    slug.is_none_or(|slug| policies::CATALOG.iter().any(|p| p.github_app == Some(slug)))
}

impl Check {
    fn matches_app(&self, slug: Option<&str>) -> bool {
        slug.is_none_or(|slug| self.app.as_ref().and_then(|app| app.slug.as_deref()) == Some(slug))
    }
}

impl GithubChecks {
    fn verify(
        &self,
        sha: &str,
        mut page: Checks,
    ) -> std::result::Result<Option<Outcome>, ProviderError> {
        if page.total_count == 0 && page.check_runs.is_empty() {
            return Ok(None);
        }
        let check = page.check_runs.pop().ok_or(ProviderError::Rejected)?;
        if page.total_count != 1
            || !page.check_runs.is_empty()
            || check.head_sha != sha
            || check.name != self.check_name
            || !check.matches_app(self.github_app.as_deref())
            || check.app.map(|a| a.id) != Some(self.app_id)
            || app::number(check.id).is_err()
        {
            return Err(ProviderError::Rejected);
        }
        let (status, conclusion) = github::state(Some(&check.status), check.conclusion.as_deref());
        Ok(Some(Outcome {
            build: Some(BuildId::Number(check.id)),
            summary: "GitHub Checks reported this result for the exact commit.".into(),
            url: check.html_url.filter(|url| {
                url.starts_with("https://github.com/")
                    && statuses::validate_target(Some(url)).is_ok()
            }),
            status,
            conclusion,
        }))
    }
}

#[derive(Deserialize)]
struct Status {
    id: u64,
    author: Option<Publisher>,
    name: String,
    sha: String,
    status: String,
    target_url: Option<String>,
}

impl GitlabStatus {
    fn verify(
        &self,
        sha: &str,
        mut statuses: Vec<Status>,
    ) -> std::result::Result<Option<Outcome>, ProviderError> {
        let Some(item) = statuses.pop() else {
            return Ok(None);
        };
        if !statuses.is_empty()
            || item.sha != sha
            || item.name != self.status_name
            || item.author.map(|a| a.id) != Some(self.author_id)
            || app::number(item.id).is_err()
        {
            return Err(ProviderError::Rejected);
        }
        let (status, conclusion) = gitlab::state(&item.status);
        Ok(Some(Outcome {
            build: Some(BuildId::Number(item.id)),
            summary: "GitLab reported this status for the exact commit.".into(),
            url: item.target_url.filter(|url| {
                url.starts_with("https://gitlab.com/")
                    && statuses::validate_target(Some(url)).is_ok()
            }),
            status,
            conclusion,
        }))
    }
}

#[derive(Deserialize)]
struct Commit {
    commitid: String,
    state: String,
    totals: Option<Totals>,
}

#[derive(Deserialize)]
struct Totals {
    coverage: Option<f64>,
}

impl Codecov {
    fn verify(
        &self,
        sha: &str,
        commit: Commit,
    ) -> std::result::Result<Option<Outcome>, ProviderError> {
        if commit.commitid != sha {
            return Err(ProviderError::Rejected);
        }
        let (conclusion, summary) = match commit.state.as_str() {
            "pending" => return Ok(None),
            "complete" => {
                let coverage = commit
                    .totals
                    .and_then(|t| t.coverage)
                    .filter(|v| (0.0..=100.0).contains(v))
                    .ok_or(ProviderError::Rejected)?;
                let conclusion = if coverage >= f64::from(self.minimum) {
                    CheckConclusion::Success
                } else {
                    CheckConclusion::Failure
                };
                (
                    conclusion,
                    format!(
                        "Codecov measured {coverage}% total coverage. Required minimum is {}%.",
                        self.minimum
                    ),
                )
            }
            _ => (
                CheckConclusion::ActionRequired,
                "Codecov did not complete the coverage report.".into(),
            ),
        };
        Ok(Some(Outcome {
            build: Some(BuildId::Opaque(sha.to_owned())),
            url: Some(format!(
                "https://app.codecov.io/gh/{}/commit/{sha}",
                self.repository
            )),
            status: CheckStatus::Completed,
            conclusion: Some(conclusion),
            summary,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coverage_requires_completed_totals_on_the_same_commit() {
        let job = Codecov {
            repository: "team/repo".into(),
            minimum: 80,
        };
        let read = |sha: &str, state: &str, coverage| {
            job.verify(
                "head",
                Commit {
                    commitid: sha.into(),
                    state: state.into(),
                    totals: Some(Totals { coverage }),
                },
            )
        };
        assert!(read("stale", "complete", Some(100.0)).is_err());
        assert!(read("head", "complete", None).is_err());
        assert!(matches!(read("head", "pending", Some(99.0)), Ok(None)));
        for (value, expected) in [
            (80.0, CheckConclusion::Success),
            (79.999, CheckConclusion::Failure),
        ] {
            let found = read("head", "complete", Some(value))
                .ok()
                .flatten()
                .unwrap();
            assert_eq!(found.conclusion, Some(expected));
        }
    }

    #[test]
    fn github_requires_a_unique_check_from_the_configured_app_on_the_commit() {
        let job = GithubChecks {
            repository: "team/ci".into(),
            app_id: 7,
            reader: None,
            github_app: None,
            check_name: "Policy".into(),
        };
        let check = json!({"id":23,"app":{"id":7},"head_sha":"head","name":"Policy","status":"completed","conclusion":"success"});
        let read = |items: Vec<Value>| {
            job.verify(
                "head",
                serde_json::from_value(json!({"total_count":items.len(),"check_runs":items}))
                    .unwrap(),
            )
        };
        assert!(matches!(read(vec![]), Ok(None)));
        assert!(matches!(
            read(vec![check.clone()]),
            Ok(Some(Outcome {
                conclusion: Some(CheckConclusion::Success),
                ..
            }))
        ));
        assert!(read(vec![check.clone(), check.clone()]).is_err());
        for (field, other) in [
            ("name", json!("Other")),
            ("head_sha", json!("stale")),
            ("app", json!({"id":8})),
            ("app", Value::Null),
        ] {
            let mut item = check.clone();
            item[field] = other;
            assert!(read(vec![item]).is_err(), "{field}");
        }
    }

    #[test]
    fn a_catalog_publisher_requires_both_its_app_slug_and_the_pinned_id() {
        let job = GithubChecks {
            repository: "team/repo".into(),
            app_id: 7,
            reader: None,
            github_app: Some("socket-security".into()),
            check_name: "Policy".into(),
        };
        for (id, slug, accepted) in [
            (7, "socket-security", true),
            (8, "socket-security", false),
            (7, "other", false),
        ] {
            let page=serde_json::from_value(json!({"total_count":1,"check_runs":[
            {"id":23,"app":{"id":id,"slug":slug},"head_sha":"head","name":"Policy","status":"completed","conclusion":"success"}
            ]})).unwrap();
            assert_eq!(job.verify("head", page).is_ok(), accepted);
        }
    }

    #[test]
    fn gitlab_checks_the_author_and_preserves_nonpassing_states() {
        let job = GitlabStatus {
            project_id: 12,
            author_id: 7,
            status_name: "Coverage".into(),
        };
        let read = |id, state| {
            job.verify(
                "head",
                serde_json::from_value(json!([{
            "id":55,"name":"Coverage","author":{"id":id},"sha":"head","status":state,
            "target_url":"https://other.example/build"}]))
                .unwrap(),
            )
        };
        assert!(read(8, "success").is_err());
        for (state, expected) in [
            ("success", Some(CheckConclusion::Success)),
            ("failed", Some(CheckConclusion::Failure)),
            ("skipped", Some(CheckConclusion::Skipped)),
            ("new_state", Some(CheckConclusion::ActionRequired)),
            ("running", None),
        ] {
            let found = read(7, state).ok().flatten().unwrap();
            assert_eq!((found.conclusion, found.url), (expected, None));
        }
    }
}
