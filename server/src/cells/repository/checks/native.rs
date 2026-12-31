//! Advisory commit checks owned by automatic runs.
use super::*;
use crate::cells::{Error, Result, actions::Run};
use uuid::Uuid;

pub(crate) const ISSUER: &str = "urn:crab:actions";

// The synthetic merge is private. Publish the advisory result on the
// proposed head so the PR can display it, naming the actual tested commit.
fn target(run: &Run) -> &str {
    run.pull
        .as_ref()
        .filter(|p| p.group().is_none())
        .map_or(&run.commit, |pull| &pull.head_oid)
}

pub(in crate::cells::repository) const SUCCESS: u8 = 5;

pub(in crate::cells::repository) fn owned(
    ctx: &Transaction<'_>,
    run: &Run,
    number: u64,
) -> Result<Option<CheckRunRecord>> {
    Ok(load_current_check(ctx, target(run), number)?
        .map(|c| c.run)
        .filter(|check| {
            check.author.issuer == ISSUER && check.author.subject == run.key.run.to_string()
        }))
}

fn output(run: &Run, title: &str) -> CheckOutputRecord {
    CheckOutputRecord {
        title: title.into(),
        summary: match &run.pull {
            Some(pull) if pull.group().is_some() => format!(
                "Crab Actions run {} tests queue candidate {} for PR #{}.",
                run.key.run, run.commit, pull.number
            ),
            Some(pull) => format!(
                "Crab Actions run {} tests PR #{} merge {} of base {} and head {}.",
                run.key.run, pull.number, run.commit, pull.base_oid, pull.head_oid
            ),
            None => format!("Crab Actions run {} at commit {}.", run.key.run, run.commit),
        },
        text: None,
        steps: Vec::new(),
        annotations: Vec::new(),
    }
}

// Whether the check reports a run whose event Crab received later.
fn newer(ctx: &mut Transaction<'_>, run: &Run, number: u64) -> Result<bool> {
    let owner = load_current_check(ctx, target(run), number)?
        .and_then(|check| Uuid::parse_str(&check.run.author.subject).ok());
    let Some(owner) = owner else {
        return Ok(false);
    };
    let entry = actions::Lookup::execute(ctx, owner)?;
    Ok(entry.is_some_and(|entry| entry.run.queued_ms > run.queued_ms))
}

pub(in crate::cells::repository) fn reserve(
    ctx: &mut Transaction<'_>,
    run: &Run,
) -> Result<Option<u64>> {
    // A refresh changes the private merge SHA while reporting on the same
    // head. Use one slot per PR and head so stale completions lose ownership.
    let identity = serde_json::to_vec(&(
        run.key.repository,
        run.owner_epoch,
        run.workflow,
        &run.reference,
        target(run),
        &run.plan_digest,
        &run.enrollment,
    ))?;
    let slot = format!("actions/v1/push-checks/{}", blake3::hash(&identity));
    if let Some(number) = ctx.document::<u64>(&slot)? {
        // An event planned late shares the slot with a newer run of the same
        // commit. That run keeps the check, even if it has already ended.
        if !newer(ctx, run, number)? {
            publish(ctx, run, number, Phase::Queued)?;
        }
        return Ok(Some(number));
    }
    let filename = run
        .path
        .strip_prefix(".github/workflows/")
        .ok_or(Error::RequestConflict)?;
    let name = match &run.pull {
        Some(pull) if pull.group().is_some() => {
            format!("Actions / Queue #{} / {filename}", pull.number)
        }
        Some(pull) => format!("Actions / PR #{} / {filename}", pull.number),
        None => format!("Actions / {filename}"),
    };
    let name: String = name.chars().take(100).collect();
    let input = CreateCheckRunInput {
        submission_id: *run.key.run.as_bytes(),
        author: RepositoryAuthor {
            issuer: ISSUER.into(),
            subject: run.key.run.to_string(),
            name: "Crab Actions".into(),
        },
        oid: target(run).to_owned(),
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
    let mut check = load_current_check(ctx, target(run), number)?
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
                "success" if check.status == 1 => (SUCCESS, "Workflow succeeded"),
                "cancelled" => (1, "Workflow cancelled"),
                "skipped" => (4, "Workflow skipped"),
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
    summary::refresh(ctx, target(run))?;
    webhooks::check(ctx, &check, action)
}
