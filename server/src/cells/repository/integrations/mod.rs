use super::*;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(crate) mod pipelines;
pub(crate) mod policies;

// v3 stores one operator pipeline per connection. Earlier rows came from
// unreleased builds and are not read.
const ACTIVE: &str = "ci/v3/connections";
const MAX_CONNECTIONS: usize = 16;
const RUN_HISTORY_LIMIT: usize = 50;

/// External services that publish check runs through a repository connection.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String", into = "&'static str")]
pub(crate) enum Provider {
    GithubActions,
    Buildkite,
    Gitlab,
    AzurePipelines,
    Vercel,
    Netlify,
    CloudflarePages,
    Render,
    Sonarqube,
    Codecov,
    Circleci,
    Bitrise,
    GithubChecks,
    GitlabStatus,
    Clippy,
    Reviewdog,
    CodeRabbit,
    External,
}

impl Provider {
    const ALL: [Self; 18] = [
        Self::GithubActions,
        Self::Buildkite,
        Self::Gitlab,
        Self::AzurePipelines,
        Self::Vercel,
        Self::Netlify,
        Self::CloudflarePages,
        Self::Render,
        Self::Sonarqube,
        Self::Codecov,
        Self::Circleci,
        Self::Bitrise,
        Self::GithubChecks,
        Self::GitlabStatus,
        Self::Clippy,
        Self::Reviewdog,
        Self::CodeRabbit,
        Self::External,
    ];

    /// Stable identifier used by stored connections and API responses.
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::GithubActions => "github_actions",
            Self::Buildkite => "buildkite",
            Self::Gitlab => "gitlab",
            Self::AzurePipelines => "azure_pipelines",
            Self::Vercel => "vercel",
            Self::Netlify => "netlify",
            Self::CloudflarePages => "cloudflare_pages",
            Self::Render => "render",
            Self::Sonarqube => "sonarqube",
            Self::Codecov => "codecov",
            Self::Circleci => "circleci",
            Self::Bitrise => "bitrise",
            Self::GithubChecks => "github_checks",
            Self::GitlabStatus => "gitlab_status",
            Self::Clippy => "clippy",
            Self::Reviewdog => "reviewdog",
            Self::CodeRabbit => "coderabbit",
            Self::External => "external",
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::GithubActions => "GitHub Actions",
            Self::Buildkite => "Buildkite",
            Self::Gitlab => "GitLab CI/CD",
            Self::AzurePipelines => "Azure Pipelines",
            Self::Vercel => "Vercel",
            Self::Netlify => "Netlify",
            Self::CloudflarePages => "Cloudflare Pages",
            Self::Render => "Render",
            Self::Sonarqube => "SonarQube",
            Self::Codecov => "Codecov",
            Self::Circleci => "CircleCI",
            Self::Bitrise => "Bitrise",
            Self::GithubChecks => "GitHub Checks",
            Self::GitlabStatus => "GitLab commit status",
            Self::Clippy => "Clippy",
            Self::Reviewdog => "reviewdog",
            Self::CodeRabbit => "CodeRabbit",
            Self::External => "External CI",
        }
    }

    pub(crate) fn reads_results(self) -> bool {
        matches!(
            self,
            Self::Vercel
                | Self::Netlify
                | Self::CloudflarePages
                | Self::Render
                | Self::Sonarqube
                | Self::Codecov
                | Self::Circleci
                | Self::Bitrise
                | Self::GithubChecks
                | Self::GitlabStatus
        )
    }

    fn issuer(self) -> &'static str {
        match self {
            Self::GithubActions => "urn:crab:integration:github-actions",
            Self::Buildkite => "urn:crab:integration:buildkite",
            Self::Gitlab => "urn:crab:integration:gitlab",
            Self::AzurePipelines => "urn:crab:integration:azure-pipelines",
            Self::Vercel => "urn:crab:integration:vercel",
            Self::Netlify => "urn:crab:integration:netlify",
            Self::CloudflarePages => "urn:crab:integration:cloudflare-pages",
            Self::Render => "urn:crab:integration:render",
            Self::Sonarqube => "urn:crab:integration:sonarqube",
            Self::Codecov => "urn:crab:integration:codecov",
            Self::Circleci => "urn:crab:integration:circleci",
            Self::Bitrise => "urn:crab:integration:bitrise",
            Self::GithubChecks => "urn:crab:integration:github-checks",
            Self::GitlabStatus => "urn:crab:integration:gitlab-status",
            Self::Clippy => "urn:crab:integration:clippy",
            Self::Reviewdog => "urn:crab:integration:reviewdog",
            Self::CodeRabbit => "urn:crab:integration:coderabbit",
            Self::External => "urn:crab:integration:external",
        }
    }

    fn author(self, connection: Uuid) -> RepositoryAuthor {
        RepositoryAuthor {
            issuer: self.issuer().into(),
            subject: connection.to_string(),
            name: self.name().into(),
        }
    }
}

impl From<Provider> for &'static str {
    fn from(provider: Provider) -> Self {
        provider.id()
    }
}

impl TryFrom<String> for Provider {
    type Error = &'static str;

    fn try_from(id: String) -> std::result::Result<Self, Self::Error> {
        Self::ALL
            .into_iter()
            .find(|provider| provider.id() == id)
            .ok_or("unknown integration provider")
    }
}

/// Providers that publish advisory reviews from a pipeline's review step.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "Provider", into = "Provider")]
pub(crate) enum Reviewer {
    Clippy,
    Reviewdog,
    CodeRabbit,
}

impl Reviewer {
    pub(crate) const ALL: [Self; 3] = [Self::CodeRabbit, Self::Clippy, Self::Reviewdog];
}

impl From<Reviewer> for Provider {
    fn from(reviewer: Reviewer) -> Self {
        match reviewer {
            Reviewer::Clippy => Self::Clippy,
            Reviewer::Reviewdog => Self::Reviewdog,
            Reviewer::CodeRabbit => Self::CodeRabbit,
        }
    }
}

impl TryFrom<Provider> for Reviewer {
    type Error = &'static str;

    fn try_from(provider: Provider) -> std::result::Result<Self, Self::Error> {
        Self::ALL
            .into_iter()
            .find(|reviewer| Provider::from(*reviewer) == provider)
            .ok_or("integration provider does not publish reviews")
    }
}

/// Provider and connection that published a check run, if a connection did.
pub(crate) fn check_connection(issuer: &str, subject: &str) -> Option<(Provider, Uuid)> {
    let provider = Provider::ALL
        .into_iter()
        .find(|provider| provider.issuer() == issuer)?;
    Some((provider, Uuid::parse_str(subject).ok()?))
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Connection {
    pub id: Uuid,
    pub name: String,
    pub credential: Uuid,
    pub pipeline: pipelines::Pipeline,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub policies: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retrieval: Option<policies::Pin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization: Option<Uuid>,
}

impl Connection {
    // The connection index also holds operator bindings and shared attachments.
    // A managed label alone cannot keep an obsolete local target eligible.
    fn configured(&self, context: &Transaction<'_>) -> crate::cells::Result<bool> {
        Ok(self.managed_label.is_none()
            || context
                .document::<serde::de::IgnoredAny>(&configuration_key(self.id))?
                .is_some())
    }
}

fn connections(context: &Transaction<'_>) -> crate::cells::Result<Vec<Connection>> {
    Ok(context.document(ACTIVE)?.unwrap_or_default())
}

pub(crate) struct List;

impl Read for List {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 405;
    type Input = ();
    type Output = Vec<Connection>;

    fn execute(context: &mut Transaction<'_>, _: ()) -> crate::cells::Result<Self::Output> {
        let mut rows = connections(context)?;
        for row in &mut rows {
            if !row.configured(context)? {
                row.managed_label = None;
            }
        }
        Ok(rows)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Change {
    Connect {
        id: Uuid,
        name: String,
        pipeline: pipelines::Pipeline,
    },
    Rotate {
        id: Uuid,
        expected: Uuid,
        credential: Uuid,
    },
    Disconnect {
        id: Uuid,
        expected: Uuid,
    },
}

#[expect(clippy::large_enum_variant, reason = "one value per command")]
#[derive(Deserialize, Serialize)]
pub(crate) enum Changed {
    Saved(Connection),
    Disconnected,
    Conflict,
    NotFound,
    AtCapacity,
    Archived,
}

pub(crate) struct Edit;

impl Mutation for Edit {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 405;
    type Input = Change;
    type Output = Changed;

    fn execute(
        context: &mut Transaction<'_>,
        input: Change,
    ) -> crate::cells::Result<MutationResult<Changed>> {
        use MutationResult::{Rejected, Success};
        let mut rows = connections(context)?;
        let saved = match input {
            Change::Connect { id, name, pipeline } => {
                return connect(
                    context,
                    rows,
                    Connection {
                        id,
                        name,
                        credential: id,
                        pipeline,
                        managed_label: None,
                        policies: vec![],
                        retrieval: None,
                        organization: None,
                    },
                    None,
                );
            }
            Change::Rotate {
                id,
                expected,
                credential,
            } => {
                let Some(current) = rows.iter_mut().find(|row| row.id == id) else {
                    return Ok(Rejected(Changed::NotFound));
                };
                if current.organization.is_some() || current.pipeline.provider.reads_results() {
                    return Ok(Rejected(Changed::Conflict));
                }
                if current.credential == credential {
                    return Ok(Success(Changed::Saved(current.clone())));
                }
                if current.credential != expected
                    || context
                        .document::<bool>(&retired(id, credential))?
                        .is_some()
                {
                    return Ok(Rejected(Changed::Conflict));
                }
                context.put_document(&retired(id, expected), &true)?;
                current.credential = credential;
                Changed::Saved(current.clone())
            }
            Change::Disconnect { id, expected } => {
                let Some(index) = rows.iter().position(|row| row.id == id) else {
                    return Ok(if context.document::<bool>(&revoked(id))?.is_some() {
                        Success(Changed::Disconnected)
                    } else {
                        Rejected(Changed::NotFound)
                    });
                };
                if rows[index].credential != expected {
                    return Ok(Rejected(Changed::Conflict));
                }
                context.put_document(&revoked(id), &true)?;
                context.delete_document(&history_key(id))?;
                if rows[index].managed_label.is_some() {
                    context.delete_document(&configuration_key(id))?;
                    context.delete_document(&credential_key(id))?;
                }
                rows.remove(index);
                Changed::Disconnected
            }
        };
        context.put_document(ACTIVE, &rows)?;
        Ok(Success(saved))
    }
}

/// Stores a new connection. A replay of the same request returns the stored row.
fn connect(
    context: &mut Transaction<'_>,
    mut rows: Vec<Connection>,
    row: Connection,
    sealed: Option<&Sealed>,
) -> crate::cells::Result<MutationResult<Changed>> {
    use MutationResult::{Rejected, Success};
    let id = row.id;
    checks::validate_name(&row.name)?;
    if row
        .policies
        .iter()
        .filter(|p| policies::requires_comparison(p))
        .count()
        != usize::from(row.retrieval.is_some())
        || row.retrieval.as_ref().is_some_and(|pin| !pin.valid())
    {
        return Ok(Rejected(Changed::Conflict));
    }
    if let Some(current) = rows.iter().find(|current| current.id == id) {
        return Ok(if *current == row {
            Success(Changed::Saved(row))
        } else {
            Rejected(Changed::Conflict)
        });
    }
    // One connection per operator binding keeps each dispatched run
    // attributable to a single required check.
    let bound = rows
        .iter()
        .any(|current| current.pipeline.binding == row.pipeline.binding);
    if id.is_nil() || bound || context.document::<bool>(&revoked(id))?.is_some() {
        return Ok(Rejected(Changed::Conflict));
    }
    if settings::archived(context)? {
        return Ok(Rejected(Changed::Archived));
    }
    if rows.len() >= MAX_CONNECTIONS {
        return Ok(Rejected(Changed::AtCapacity));
    }
    // Publish the configuration and its connection in the same Cell transaction.
    // Keep each encrypted job separate so listing 16 connections stays bounded.
    if let Some(sealed) = sealed {
        context.put_document(&configuration_key(id), &sealed.job)?;
        if let Some(secret) = &sealed.credential {
            context.put_document(&credential_key(id), secret)?;
        }
    }
    rows.push(row.clone());
    context.put_document(ACTIVE, &rows)?;
    Ok(Success(Changed::Saved(row)))
}

fn configuration_key(id: Uuid) -> String {
    format!("ci/v2/configurations/{id}")
}

fn credential_key(id: Uuid) -> String {
    format!("ci/v2/credentials/{id}")
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Sealed {
    pub job: String,
    pub credential: Option<String>,
}

pub(crate) struct Configure;

impl Mutation for Configure {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 760;
    type Input = (Connection, Option<Sealed>);
    type Output = Changed;

    fn execute(
        context: &mut Transaction<'_>,
        (row, sealed): Self::Input,
    ) -> crate::cells::Result<MutationResult<Changed>> {
        let rows = connections(context)?;
        connect(context, rows, row, sealed.as_ref())
    }
}

pub(crate) struct Configuration;

impl Read for Configuration {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 760;
    type Input = Uuid;
    type Output = Option<Sealed>;

    fn execute(context: &mut Transaction<'_>, id: Uuid) -> crate::cells::Result<Self::Output> {
        let Some(job) = context.document(&configuration_key(id))? else {
            return Ok(None);
        };
        Ok(Some(Sealed {
            job,
            credential: context.document(&credential_key(id))?,
        }))
    }
}

fn revoked(id: Uuid) -> String {
    format!("ci/v1/revoked/{id}")
}

fn retired(id: Uuid, credential: Uuid) -> String {
    format!("ci/v1/retired/{id}/{credential}")
}

/// One pipeline run in a connection's recent history.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RunSummary {
    pub id: Uuid,
    pub updated_at_ms: u64,
    pub oid: String,
    pub build: Option<pipelines::BuildId>,
    pub attempt: u64,
    pub status: u8,
    pub conclusion: Option<u8>,
    pub details_url: Option<String>,
    pub can_retry: bool,
}

fn history_key(connection: Uuid) -> String {
    format!("ci/v3/run-history/{connection}")
}

pub(crate) struct RunHistory;

impl Read for RunHistory {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 429;
    type Input = Uuid;
    type Output = Option<Vec<RunSummary>>;

    fn execute(context: &mut Transaction<'_>, id: Uuid) -> crate::cells::Result<Self::Output> {
        if !connections(context)?.iter().any(|row| row.id == id) {
            return Ok(None);
        }
        Ok(Some(
            context.document(&history_key(id))?.unwrap_or_default(),
        ))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RequiredConnection {
    pub id: Uuid,
    pub name: String,
    pub provider: Provider,
    pub run: Option<checks::required::Run>,
}

pub(super) fn required_connections(
    context: &mut Transaction<'_>,
    oid: &str,
    input: &checks::required::Input,
    candidate: bool,
    include_evidence: bool,
) -> crate::cells::Result<Vec<RequiredConnection>> {
    let required = &input.connections;
    if required.is_empty() {
        return Ok(Vec::new());
    }
    if required.len() > MAX_CONNECTIONS * (super::rulesets::MAX_RULESETS + 1) {
        return Err(crate::cells::Error::Invalid(
            "Too many required integrations",
        ));
    }
    let active = connections(context)?;
    // An active connection and its selected exact-commit run must come from
    // the same repository Cell snapshot at publication.
    active
        .into_iter()
        .filter(|row| required.contains(&row.id))
        .map(|row| {
            let pipeline = &row.pipeline;
            // A pipeline whose operator binding changed or was removed cannot
            // satisfy the rule with results it reported earlier.
            let eligible = if row.managed_label.is_some() {
                row.configured(context)?
            } else {
                input
                    .pipelines
                    .contains(&(pipeline.binding, pipeline.revision))
            };
            let run = if eligible {
                pipelines::required_result(context, &row, input, oid, candidate, include_evidence)?
            } else {
                None
            };
            Ok(RequiredConnection {
                provider: pipeline.provider,
                id: row.id,
                name: row.name,
                run,
            })
        })
        .collect()
}
