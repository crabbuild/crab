//! A policy names a decision attested by the trusted pipeline, never a new issuer.
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
pub(crate) struct Policy {
    pub id: &'static str,
    pub name: &'static str,
    category: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub github_app: Option<&'static str>,
}

const fn policy(id: &'static str, name: &'static str, category: &'static str) -> Policy {
    Policy {
        id,
        name,
        category,
        github_app: None,
    }
}

impl Policy {
    const fn published_by(mut self, slug: &'static str) -> Self {
        self.github_app = Some(slug);
        self
    }
}

pub(crate) const CATALOG: &[Policy] = &[
    policy(
        "github_code_security",
        "GitHub Code Security",
        "Code security",
    )
    .published_by("github-advanced-security"),
    policy("semgrep", "Semgrep", "Code security"),
    policy("snyk", "Snyk", "Code and dependency security").published_by("snyk-io"),
    policy("gitguardian", "GitGuardian", "Secret protection").published_by("gitguardian"),
    policy(
        "github_secret_protection",
        "GitHub Secret Protection",
        "Secret protection",
    ),
    policy("socket", "Socket", "Dependency policy").published_by("socket-security"),
    policy("dependabot", "Dependabot", "Dependency updates").published_by("dependabot"),
    policy("renovate", "Renovate", "Dependency updates").published_by("renovate"),
    policy("sonarqube", "SonarQube", "Code quality").published_by("sonarqubecloud"),
    policy("deepsource", "DeepSource", "Code quality").published_by("deepsource-io"),
    policy("codefactor", "CodeFactor", "Code quality").published_by("codefactor-io"),
    policy("codecov_checks", "Codecov Checks", "Patch coverage").published_by("codecov"),
    policy("chromatic", "Chromatic", "Visual testing").published_by("chromatic-com"),
    policy("travis_ci", "Travis CI", "Continuous integration").published_by("travis-ci"),
    policy("pkg_pr_new", "pkg.pr.new", "Package previews").published_by("pkg-pr-new"),
    policy("mergify", "Mergify", "Merge protection").published_by("mergify"),
    policy("codacy", "Codacy", "Code quality").published_by("codacy-production"),
    policy("coderabbit", "CodeRabbit", "Code review").published_by("coderabbitai"),
    policy("qodo", "Qodo", "Code review"),
    policy("trivy", "Trivy", "Container policy"),
    policy("docker_scout", "Docker Scout", "Container policy").published_by("docker-scout"),
    policy("grype", "Grype", "Container policy"),
    policy("checkov", "Checkov", "Infrastructure policy"),
    policy("kics", "KICS", "Infrastructure policy"),
    policy("rustsec", "RustSec", "Rust dependency policy"),
    policy("cargo_deny", "cargo-deny", "Rust dependency policy"),
    policy("sigstore", "Sigstore", "Supply chain integrity"),
    policy("cosign", "Cosign", "Artifact signatures"),
    policy("slsa", "SLSA", "Build provenance"),
    policy("veracode", "Veracode", "Application security"),
    policy("checkmarx", "Checkmarx", "Application security"),
    policy("fortify", "Fortify", "Application security"),
    policy("black_duck", "Black Duck", "Dependency policy"),
    policy("defectdojo", "DefectDojo", "Release policy"),
    policy(
        "dependency_track",
        "Dependency-Track",
        "Software bill of materials",
    ),
];

pub(crate) fn find(id: &str) -> Option<&'static Policy> {
    CATALOG.iter().find(|policy| policy.id == id)
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Success,
    Failure,
    Skipped,
    Error,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Decision {
    pub provider: String,
    pub state: State,
}

pub(crate) fn complete(required: &[String], results: &[Decision]) -> bool {
    required.len() == results.len()
        && required.iter().all(|id| {
            find(id).is_some() && results.iter().filter(|item| &item.provider == id).count() == 1
        })
}
