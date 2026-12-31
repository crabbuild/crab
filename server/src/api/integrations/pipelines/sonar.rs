use super::*;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Job {
    pub endpoint: url::Url,
    project: String,
    branch: String,
}

#[derive(Deserialize)]
struct Analyses {
    analyses: Vec<Analysis>,
}

#[derive(Deserialize)]
struct Analysis {
    key: String,
    revision: Option<String>,
}

#[derive(Deserialize)]
struct Gate {
    #[serde(rename = "projectStatus")]
    project_status: ProjectStatus,
}

#[derive(Deserialize)]
struct ProjectStatus {
    status: String,
}

impl Job {
    pub(super) fn client(&self, server: &Server) -> Result<reqwest::Client> {
        let policy = server
            .webhook_sender
            .as_ref()
            .ok_or(Error::CellContract("Outbound policy unavailable"))?;
        if self.endpoint.query().is_some()
            || policy.validate_managed_url(self.endpoint.as_str()).is_err()
            || self.project.is_empty()
            || self.project.len() > 400
            || !self
                .project
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
            || self.branch.len() > 255
            || !crate::config::valid_repository_branch(&self.branch)
        {
            return Err(Error::Invalid(
                "Enter a public SonarQube HTTPS base URL, project key and branch",
            ));
        }
        http::managed_client(policy.allow_private_http())
            .map_err(|_| Error::CellContract("SonarQube client unavailable"))
    }

    pub(super) fn label(&self) -> String {
        format!("{} · {} · {}", self.endpoint, self.project, self.branch)
    }

    pub(super) async fn lookup(
        &self,
        client: &reqwest::Client,
        token: &str,
        sha: &str,
    ) -> std::result::Result<Option<Outcome>, ProviderError> {
        let api = |path: &str| {
            let request = client.get(format!(
                "{}/api/{path}",
                self.endpoint.as_str().trim_end_matches('/')
            ));
            if token.is_empty() {
                request
            } else {
                request.bearer_auth(token)
            }
        };
        let page: Analyses = http::send(api("project_analyses/search").query(&[
            ("project", self.project.as_str()),
            ("branch", self.branch.as_str()),
            ("ps", "100"),
        ]))
        .await?;
        // A project-level gate can change between requests. Only use the analysis
        // whose revision matches this run, never the latest project status.
        let mut matches = page
            .analyses
            .into_iter()
            .filter(|a| a.revision.as_deref() == Some(sha));
        let Some(analysis) = matches.next() else {
            return Ok(None);
        };
        let build = BuildId::Opaque(analysis.key.clone());
        if !build.valid() || matches.next().is_some() {
            return Err(ProviderError::Rejected);
        }
        let gate: Gate =
            http::send(api("qualitygates/project_status").query(&[("analysisId", analysis.key)]))
                .await?;
        let (conclusion, summary) = match gate.project_status.status.as_str() {
            "OK" => (CheckConclusion::Success, "SonarQube quality gate passed."),
            "ERROR" => (CheckConclusion::Failure, "SonarQube quality gate failed."),
            _ => (
                CheckConclusion::ActionRequired,
                "SonarQube did not report a passing or failing quality gate.",
            ),
        };
        Ok(Some(Outcome {
            build: Some(build),
            url: None,
            status: CheckStatus::Completed,
            conclusion: Some(conclusion),
            summary: summary.into(),
        }))
    }
}
