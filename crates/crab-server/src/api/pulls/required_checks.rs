use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    BranchProtection,
    api::{
        checks::{self, CheckConclusion, CheckStatus},
        statuses::{self, StatusState},
    },
    app::{self, Result},
    cells::repository::{
        actions::{
            gate::{Comparison, Evidence, Parents},
            queue::{Publication, Request},
        },
        required_checks::{Get, Input, Reports, Run, Status},
    },
    repository::Repository,
    server::Server,
};

pub(super) struct RequiredCheck {
    context: String,
    report: Report,
    additional_report: Option<Report>,
    pub(super) integration: Option<Uuid>,
}

impl RequiredCheck {
    pub(super) fn waiting_for_workflow(&self) -> bool {
        self.report.workflow_id.is_some()
            && matches!(self.state(), None | Some(StatusState::Pending))
    }

    pub(super) fn queue_request(&self) -> Option<&Request> {
        self.report.request.as_deref()
    }

    pub(super) fn state(&self) -> Option<StatusState> {
        self.report.state
    }

    pub(super) fn view(&self, oid: &str) -> Value {
        #[derive(Serialize)]
        struct View<'a> {
            context: &'a str,
            head_sha: &'a str,
            integration_id: Option<Uuid>,
            #[serde(flatten)]
            report: &'a Report,
            #[serde(skip_serializing_if = "Option::is_none")]
            additional_report: Option<&'a Report>,
        }
        json!(View {
            context: &self.context,
            head_sha: oid,
            integration_id: self.integration,
            report: &self.report,
            additional_report: self.additional_report.as_ref(),
        })
    }
}

#[derive(Serialize)]
struct Report {
    #[serde(skip)]
    request: Option<Box<Request>>,
    state: Option<StatusState>,
    description: Option<String>,
    target_url: Option<String>,
    author: Option<String>,
    updated_at: Option<u64>,
    run_id: Option<u64>,
    run_status: Option<CheckStatus>,
    conclusion: Option<CheckConclusion>,
    provider: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    workflow_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    actions_run_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tested_sha: Option<String>,
}

impl Report {
    fn waiting(provider: &'static str, description: Option<&str>) -> Self {
        Self {
            request: None,
            state: None,
            description: description.map(str::to_owned),
            target_url: None,
            author: None,
            updated_at: None,
            run_id: None,
            run_status: None,
            conclusion: None,
            provider,
            workflow_id: None,
            actions_run_id: None,
            tested_sha: None,
        }
    }

    fn status(status: &Status) -> Result<Self> {
        let evidence = status.evidence.as_ref();
        Ok(Self {
            state: Some(statuses::status_state(status.state)?),
            description: evidence.and_then(|evidence| evidence.description.clone()),
            target_url: evidence.and_then(|evidence| evidence.target_url.clone()),
            author: evidence.map(|evidence| evidence.author.clone()),
            updated_at: Some(status.updated_at),
            ..Self::waiting("crab_status", None)
        })
    }

    fn run(run: &Run, provider: &'static str, strict: bool) -> Result<Self> {
        let status = checks::check_status(run.status)?;
        let conclusion = run.conclusion.map(checks::check_conclusion).transpose()?;
        let evidence = run.evidence.as_ref();
        Ok(Self {
            state: Some(checks::requirement_state(strict, status, conclusion)),
            description: evidence.and_then(|evidence| evidence.description.clone()),
            target_url: evidence.and_then(|evidence| evidence.target_url.clone()),
            author: evidence.map(|evidence| evidence.author.clone()),
            updated_at: Some(run.updated_at),
            run_id: Some(run.number),
            run_status: Some(status),
            conclusion,
            ..Self::waiting(provider, None)
        })
    }

    fn priority(&self) -> (u8, Option<u64>) {
        let blocking = match self.state {
            Some(StatusState::Error | StatusState::Failure) => 2,
            Some(StatusState::Pending) | None => 1,
            Some(StatusState::Success) => 0,
        };
        (blocking, self.updated_at)
    }
}

pub(super) async fn load(
    server: &Server,
    repo: &Repository,
    rule: &BranchProtection,
    pull: &super::PullRequest,
    base: Option<&str>,
    head: &str,
    target: super::MergeCheckTarget<'_>,
) -> Result<(Vec<RequiredCheck>, Option<Vec<RequiredCheck>>)> {
    let candidate = match target {
        super::MergeCheckTarget::Queue(oid) => oid,
        super::MergeCheckTarget::Tested(oid) => Some(oid),
        super::MergeCheckTarget::Head(_) => None,
    };
    if rule.required_checks.is_empty()
        && rule.required_integrations.is_empty()
        && rule.required_workflows.is_empty()
    {
        return Ok((vec![], candidate.map(|_| vec![])));
    }
    // One selected-ref read covers every required workflow. The final
    // publication pass observes both tips under the comparison leases.
    let comparison = if !rule.required_workflows.is_empty()
        && pull.head_repository.is_none()
        && let Some(base) = base
    {
        let mut names =
            std::collections::BTreeSet::from([pull.base_ref.clone(), pull.head_ref.clone()]);
        let queued = matches!(target, super::MergeCheckTarget::Queue(_));
        let name = crate::git::receive::merge_candidate_ref(pull.number);
        if queued && candidate.is_some() {
            names.insert(name.clone());
        }
        let live = repo.ref_view_for_refs(&names).await?;
        // In a speculative window the prefix may be the preceding candidate.
        // PR evidence always covers the real branch, queue evidence the prefix.
        if live.head() == pull.base_ref
            && let Some(branch) = live.refs().get(&pull.base_ref)
            && (queued || branch == base)
            && live
                .refs()
                .get(&pull.head_ref)
                .is_some_and(|oid| oid == head)
        {
            Parents::capture(&live, &pull.base_ref, &pull.head_ref).map(|parents| Comparison {
                parents,
                queue: candidate
                    .filter(|oid| queued && live.refs().get(&name).is_some_and(|v| v == *oid))
                    .and_then(|oid| {
                        Some(Publication {
                            commit: oid.to_owned(),
                            transaction: live.visible_ref_transactions().get(&name)?.clone(),
                            prefix: base.to_owned(),
                        })
                    }),
                base: branch.clone(),
                epoch: repo.ownership_epoch,
                version: pull.version,
            })
        } else {
            None
        }
    } else {
        None
    };
    let cell = app::repository_cell(server, repo)?;
    let reports = app::query_output(
        cell.client
            .query::<Get>(
                cell.target,
                None,
                Input {
                    head: head.to_owned(),
                    pull: pull.number,
                    comparison,
                    workflows: rule.required_workflows.clone(),
                    candidate: candidate.map(str::to_owned),
                    contexts: rule.required_checks.clone(),
                    connections: if crate::api::integrations::shared_key(server).is_some() {
                        rule.required_integrations.clone()
                    } else {
                        Vec::new()
                    },
                    pipelines: if rule.required_integrations.is_empty() {
                        vec![]
                    } else {
                        crate::api::integrations::pipelines::installed(server, repo).await?
                    },
                },
            )
            .await,
    )?;
    Ok((
        evaluate(rule, reports.head)?,
        reports
            .candidate
            .map(|reports| evaluate(rule, reports))
            .transpose()?,
    ))
}

fn evaluate(rule: &BranchProtection, reports: Reports) -> Result<Vec<RequiredCheck>> {
    let mut required =
        Vec::with_capacity(rule.required_checks.len() + rule.required_integrations.len());
    for context in &rule.required_checks {
        let status = reports
            .statuses
            .iter()
            .find(|status| statuses::same_context(&status.context, context))
            .map(Report::status)
            .transpose()?;
        let run = reports
            .runs
            .iter()
            .find(|run| statuses::same_context(&run.name, context))
            .map(|run| Report::run(run, "crab_check_run", false))
            .transpose()?;
        // All reported sources must pass. Keep the strongest blocker in the
        // published summary fields and expose the other source as evidence.
        let (report, additional_report) = match (status, run) {
            (Some(status), Some(run)) if run.priority() >= status.priority() => (run, Some(status)),
            (Some(status), run) => (status, run),
            (None, Some(run)) => (run, None),
            (None, None) => (Report::waiting("crab_status_or_check_run", None), None),
        };
        required.push(RequiredCheck {
            context: context.clone(),
            report,
            additional_report,
            integration: None,
        });
    }
    for id in &rule.required_integrations {
        let connection = reports
            .connections
            .iter()
            .find(|connection| connection.id == *id);
        let (context, report) = if let Some(connection) = connection {
            let provider = connection.provider;
            match &connection.run {
                Some(run) => (run.name.clone(), Report::run(run, provider.id(), true)?),
                None => (
                    connection.name.clone(),
                    Report::waiting(
                        provider.id(),
                        Some(format!("Waiting for {} on this commit.", provider.name()).as_str()),
                    ),
                ),
            }
        } else {
            (
                "Required CI connection".into(),
                Report::waiting(
                    "integration",
                    Some("The CI connection is unavailable. Review the branch protection rule."),
                ),
            )
        };
        required.push(RequiredCheck {
            context,
            report,
            additional_report: None,
            integration: Some(*id),
        });
    }
    for id in &rule.required_workflows {
        let mut context = format!("Crab Actions / {id}");
        let mut report = match &reports.workflow {
            Some(Evidence::Current {
                workflow,
                run,
                merge,
                check,
            }) if id == workflow => {
                context = check.name.clone();
                let mut report = Report::run(check, "crab_actions", true)?;
                report.actions_run_id = Some(*run);
                report.tested_sha = Some(merge.clone());
                report
            }
            Some(Evidence::Needed(request)) if *id == request.workflow => Report {
                request: Some(request.clone()),
                ..Report::waiting(
                    "crab_actions",
                    Some("Waiting for the queue worker to request checks."),
                )
            },
            Some(Evidence::Blocked(reason)) => Report::waiting("crab_actions", Some(reason)),
            Some(Evidence::Needed(_) | Evidence::Current { .. }) => {
                Report::waiting("crab_actions", Some("No matching approved workflow."))
            }
            None => Report::waiting(
                "crab_actions",
                Some("An exact candidate workflow result is required."),
            ),
        };
        report.workflow_id = Some(*id);
        required.push(RequiredCheck {
            context,
            report,
            additional_report: None,
            integration: None,
        });
    }
    Ok(required)
}
