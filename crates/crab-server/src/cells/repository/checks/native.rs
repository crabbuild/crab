//! Canonical commit checks owned by admitted push runs.
use super::*;
use crate::cells::{Error, Result, actions::Run};

pub(crate) const ISSUER: &str = "urn:crab:actions";

fn output(run: &Run, title: &str) -> CheckOutputRecord {
    CheckOutputRecord {
        title: title.into(),
        summary: format!("Crab Actions run {} at commit {}.", run.key.run, run.commit),
        text: None,
        steps: Vec::new(),
        annotations: Vec::new(),
    }
}

pub(in crate::cells::repository) fn reserve(
    ctx: &mut Transaction<'_>,
    run: &Run,
) -> Result<Option<u64>> {
    // Repeated publications of the same tested target share one check slot.
    // A retired workflow path or different approval must not inherit a result.
    let identity = serde_json::to_vec(&(
        run.key.repository,
        run.owner_epoch,
        run.workflow,
        &run.reference,
        &run.commit,
        &run.plan_digest,
        &run.enrollment,
    ))?;
    let slot = format!("actions/v1/push-checks/{}", blake3::hash(&identity));
    if let Some(number) = ctx.document::<u64>(&slot)? {
        publish(ctx, run, number, Phase::Queued)?;
        return Ok(Some(number));
    }
    let filename = run
        .path
        .strip_prefix(".github/workflows/")
        .ok_or(Error::RequestConflict)?;
    let name: String = format!("Actions / {filename}").chars().take(100).collect();
    let input = CreateCheckRunInput {
        submission_id: *run.key.run.as_bytes(),
        author: RepositoryAuthor {
            issuer: ISSUER.into(),
            subject: run.key.run.to_string(),
            name: "Crab Actions".into(),
        },
        oid: run.commit.clone(),
        name: name.trim_end().into(),
        report: CheckReportInput {
            status: 0,
            conclusion: None,
            details_url: None,
            output: output(run, "Workflow queued"),
        },
        scan: None,
    };
    match CreateCheckRun::create(ctx, input)? {
        MutationResult::Success(CreateCheckRunOutcome::Created(detail)) => {
            ctx.put_document(&slot, &detail.run.number)?;
            Ok(Some(detail.run.number))
        }
        MutationResult::Rejected(CreateCheckRunOutcome::RunLimit) => Ok(None),
        _ => Err(Error::RequestConflict),
    }
}

pub(in crate::cells::repository) enum Phase<'a> {
    Queued,
    Running,
    Finished(&'a str),
}

// The owning Repository mutation commits the Actions transition, check
// version, rollup and webhook together, and advances the application revision.
pub(in crate::cells::repository) fn publish(
    ctx: &mut Transaction<'_>,
    run: &Run,
    number: u64,
    phase: Phase<'_>,
) -> Result<()> {
    let mut check = load_current_check(ctx, &run.commit, number)?
        .filter(|d| d.run.author.issuer == ISSUER)
        .ok_or(Error::RequestConflict)?
        .run;
    let subject = run.key.run.to_string();
    if !matches!(phase, Phase::Queued) && check.author.subject != subject {
        // A newer admission took the slot. This attempt remains in history.
        return Ok(());
    }
    let now = timestamp(ctx.now_ms())?;
    let (title, action) = match phase {
        Phase::Queued => {
            check.author.subject = subject;
            check.status = 0;
            check.conclusion = None;
            check.started_at_ms = None;
            check.completed_at_ms = None;
            ("Workflow queued", webhooks::CheckAction::Updated)
        }
        Phase::Running => {
            if check.status != 0 {
                return Ok(());
            }
            check.status = 1;
            check.started_at_ms = Some(now);
            ("Workflow running", webhooks::CheckAction::InProgress)
        }
        Phase::Finished(status) => {
            let (conclusion, title) = match status {
                "success" if check.status == 1 => (5, "Workflow succeeded"),
                "cancelled" => (1, "Workflow cancelled"),
                "timed_out" => (6, "Workflow timed out"),
                "invalid_workflow" => (2, "Invalid workflow"),
                "ineligible" => (2, "Workflow approval or identity changed"),
                _ => (2, "Workflow failed"),
            };
            check.status = 2;
            check.conclusion = Some(conclusion);
            check.started_at_ms.get_or_insert(now);
            check.completed_at_ms = Some(now);
            (title, webhooks::CheckAction::Completed)
        }
    };
    check.version = check
        .version
        .checked_add(1)
        .filter(|v| *v <= MAX_NUMBER)
        .ok_or(Error::RequestConflict)?;
    check.updated_at_ms = now;
    check.output_title = title.into();
    insert_check_version(ctx, &check, &output(run, title))?;
    summary::refresh(ctx, &run.commit)?;
    webhooks::check(ctx, &check, action)
}
