//! A policy names a decision attested by the trusted pipeline, never a new issuer.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pin {
    policy_sha256: String,
    runner_sha256: String,
    roster_sha256: String,
    min_score_ppm: u32,
    max_drop_ppm: u32,
}

impl Pin {
    pub(super) fn valid(&self) -> bool {
        (1..=1_000_000).contains(&self.min_score_ppm)
            && self.max_drop_ppm <= 1_000_000
            && [
                &self.policy_sha256,
                &self.runner_sha256,
                &self.roster_sha256,
            ]
            .iter()
            .all(|s| {
                s.len() == 64
                    && s.bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            })
    }

    fn accepts(&self, report: &Retrieval) -> bool {
        let roster = report
            .queries
            .iter()
            .map(|q| (&q.id, &q.slice))
            .collect::<Vec<_>>();
        let encoded = match report.nprobes {
            None => serde_json::to_vec(&(&report.config, &report.split, report.k, roster)),
            Some(n @ 1..=15) if report.release.is_none() => {
                serde_json::to_vec(&(&report.config, &report.split, report.k, roster, n))
            }
            Some(_) => return false,
        };
        let Ok(bytes) = encoded else {
            return false;
        };
        if self.policy_sha256 != report.policy_sha256
            || self.runner_sha256 != report.runner_sha256
            || self.roster_sha256 != format!("{:x}", Sha256::digest(bytes))
        {
            return false;
        }
        // At most 32 million per sum. Compare integer totals so the runner
        // and merge check agree even on a threshold boundary.
        let passes = |slice: Option<&str>| {
            let mut count = 0;
            let mut base = 0;
            let mut candidate = 0;
            for q in &report.queries {
                if slice.is_none_or(|name| q.slice == name) {
                    count += 1;
                    base += q.scores[0];
                    candidate += q.scores[1];
                }
            }
            candidate >= self.min_score_ppm * count && base <= candidate + self.max_drop_ppm * count
        };
        report.passed == (passes(None) && report.queries.iter().all(|q| passes(Some(&q.slice))))
    }
}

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
    policy("retrieval", "Retrieval quality", "Dataset quality"),
    policy("retrieval_release", "Retrieval release", "Dataset quality"),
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retrieval: Option<Retrieval>,
}

// Keep the full report in trusted CI. Only opaque labels and row locations
// belong in check output, which is visible to repository readers.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Retrieval {
    pub repository: uuid::Uuid,
    pub base: String,
    candidate: String,
    pub(crate) base_spec: String,
    pub(crate) candidate_spec: String,
    pub(crate) policy_sha256: String,
    pub(crate) runner_sha256: String,
    pub(crate) report_sha256: String,
    pub(crate) config: String,
    pub(crate) split: String,
    pub(crate) k: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) nprobes: Option<u8>,
    passed: bool,
    queries: Vec<Judgment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    release: Option<Release>,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Release {
    action: String,
    source: String,
    tree: String,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Judgment {
    id: String,
    slice: String,
    // Millionths of nDCG, followed by the first relevant hit's rank and row.
    scores: [u32; 2],
    hits: [Option<(u16, u16)>; 2],
}

pub(crate) fn requires_comparison(provider: &str) -> bool {
    matches!(provider, "retrieval" | "retrieval_release")
}

impl Retrieval {
    pub(in crate::cells::repository) fn fits(&self, base: u64, candidate: u64) -> bool {
        self.queries.iter().all(|query| {
            query
                .hits
                .iter()
                .zip([base, candidate])
                .all(|(hit, rows)| hit.is_none_or(|(_, row)| u64::from(row) < rows))
        })
    }
}

impl Decision {
    pub(super) fn applies_to(&self, head: &str, base: Option<&str>, pin: Option<&Pin>) -> bool {
        let Some(report) = &self.retrieval else {
            return !requires_comparison(&self.provider);
        };
        let hex = |s: &str, n| {
            s.len() == n
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        let label = |s: &str| {
            !s.is_empty() && s.trim() == s && s.len() <= 128 && !s.chars().any(char::is_control)
        };
        let matches_policy = match &report.release {
            None => self.provider == "retrieval",
            Some(release) => {
                self.provider == "retrieval_release"
                    && matches!(release.action.as_str(), "promote" | "rollback")
                    && hex(&release.source, 40)
                    && hex(&release.tree, 40)
                    && release.source != report.base
                    && report.base != head
            }
        };
        matches_policy
            && !report.repository.is_nil()
            && matches!(
                (self.state, report.passed),
                (State::Success, true) | (State::Failure, false)
            )
            && report.candidate == head
            && report.base != head
            && report.base_spec != report.candidate_spec
            && hex(&report.base, 40)
            && base.is_none_or(|oid| oid == report.base)
            && [
                &report.base_spec,
                &report.candidate_spec,
                &report.policy_sha256,
                &report.runner_sha256,
                &report.report_sha256,
            ]
            .into_iter()
            .all(|s| hex(s, 64))
            && label(&report.config)
            && label(&report.split)
            && (1..=100).contains(&report.k)
            && (1..=32).contains(&report.queries.len())
            && report.queries.iter().enumerate().all(|(i, query)| {
                label(&query.id)
                    && label(&query.slice)
                    && !report.queries[..i].iter().any(|old| old.id == query.id)
                    && query.scores.iter().zip(query.hits).all(|(&score, hit)| {
                        score <= 1_000_000
                            && (score > 0) == hit.is_some()
                            && (report.k != 1 || matches!(score, 0 | 1_000_000))
                    })
                    && query
                        .hits
                        .iter()
                        .flatten()
                        .all(|(rank, row)| (1..=report.k).contains(rank) && *row < 16_384)
            })
            && pin.is_some_and(|pin| pin.accepts(report))
    }
}

pub(crate) fn complete(required: &[String], results: &[Decision]) -> bool {
    required.len() == results.len()
        && required.iter().all(|id| {
            find(id).is_some() && results.iter().filter(|item| &item.provider == id).count() == 1
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn passing_average_cannot_hide_a_failing_slice_or_an_omitted_judgment() {
        let hash = "a".repeat(64);
        let pin = Pin {
            policy_sha256: hash.clone(),
            runner_sha256: hash.clone(),
            roster_sha256: format!(
                "{:x}",
                Sha256::digest(br#"["default","train",1,[["q1","en"],["q2","zh"]]]"#)
            ),
            min_score_ppm: 500000,
            max_drop_ppm: 500000,
        };
        let mut report: Retrieval = serde_json::from_value(json!({
            "repository":uuid::Uuid::now_v7(),"base":"a".repeat(40),"candidate":"b".repeat(40),
            "base_spec":"d".repeat(64),"candidate_spec":hash,"policy_sha256":hash,
            "runner_sha256":hash,"report_sha256":hash,"config":"default",
            "split":"train","k":1,"passed":true,
            "queries":[
                {"id":"q1","slice":"en","scores":[1000000,1000000],"hits":[[1,2],[1,2]]},
                {"id":"q2","slice":"zh","scores":[1000000,0],"hits":[[1,4],null]}
            ]
        }))
        .unwrap();
        assert!(!pin.accepts(&report));
        report.passed = false;
        assert!(pin.accepts(&report));
        report.nprobes = Some(1);
        assert!(!pin.accepts(&report));
        let routed = Pin {
            roster_sha256: format!(
                "{:x}",
                Sha256::digest(br#"["default","train",1,[["q1","en"],["q2","zh"]],1]"#)
            ),
            ..pin.clone()
        };
        assert!(routed.accepts(&report));
        report.nprobes = Some(2);
        assert!(!routed.accepts(&report));
        report.nprobes = None;
        report.queries.pop();
        report.passed = true;
        assert!(!pin.accepts(&report));
    }

    #[test]
    fn retrieval_attestation_is_bound_to_the_comparison_and_outcome() {
        let base = "a".repeat(40);
        let head = "b".repeat(40);
        let hash = "c".repeat(64);
        let mut decision: Decision = serde_json::from_value(json!({
            "provider":"retrieval", "state":"success", "retrieval":{
                "repository":uuid::Uuid::now_v7(),"base":base,"candidate":head,
                "base_spec":"d".repeat(64),"candidate_spec":hash,"policy_sha256":hash,
                "runner_sha256":hash,"report_sha256":hash,"config":"default",
                "split":"train","k":1,"passed":true,
                "queries":[{"id":"sample","slice":"all","scores":[0,1000000],"hits":[null,[1,2]]}]
            }
        }))
        .unwrap();
        let pin = Pin {
            policy_sha256: hash.clone(),
            runner_sha256: hash,
            roster_sha256: format!(
                "{:x}",
                Sha256::digest(br#"["default","train",1,[["sample","all"]]]"#)
            ),
            min_score_ppm: 900000,
            max_drop_ppm: 20000,
        };
        assert!(!decision.applies_to(&head, Some(&base), None));
        assert!(decision.applies_to(&head, Some(&base), Some(&pin)));
        assert!(!decision.applies_to(&base, Some(&base), Some(&pin)));
        assert!(!decision.applies_to(&head, Some(&head), Some(&pin)));
        let report = decision.retrieval.as_mut().unwrap();
        assert!(report.fits(1, 3));
        assert!(!report.fits(1, 2));
        report.base_spec.clone_from(&report.candidate_spec);
        assert!(!decision.applies_to(&head, Some(&base), Some(&pin)));
        decision.retrieval.as_mut().unwrap().base_spec = "d".repeat(64);
        decision.provider = "retrieval_release".into();
        assert!(!decision.applies_to(&head, Some(&base), Some(&pin)));
        decision.retrieval.as_mut().unwrap().release = Some(Release {
            action: "promote".into(),
            source: "d".repeat(40),
            tree: "e".repeat(40),
        });
        assert!(decision.applies_to(&head, Some(&base), Some(&pin)));
        assert!(!decision.applies_to(&head, Some(&head), Some(&pin)));
        decision.state = State::Failure;
        assert!(!decision.applies_to(&head, Some(&base), Some(&pin)));
        decision.state = State::Success;
        decision.retrieval.as_mut().unwrap().queries[0].hits[1] = Some((2, 2));
        assert!(!decision.applies_to(&head, Some(&base), Some(&pin)));
        decision.retrieval = None;
        assert!(!decision.applies_to(&head, Some(&base), Some(&pin)));
    }
}
