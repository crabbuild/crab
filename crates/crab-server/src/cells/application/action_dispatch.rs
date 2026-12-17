//! Drive a single already-granted job from the owning ActionRun alarm.
use super::*;
use crate::actions::plan::Observation;
use crate::cells::{
    enrollment::Enrollment,
    executor,
    repository::actions::{
        permits::{Assignment, Authority, Evidence, ExecutorPermit, Receipt},
        reports::Report,
    },
    unix_now_ms,
};
use cellar::sdk::containers::{SandboxAllocationState, SandboxFailure, SandboxFailureKind};
use ed25519_dalek::Signer;
use sha2::{Digest, Sha256};

async fn authority(context: &Context, assignment: &Assignment) -> Result<Option<(Evidence, i64)>> {
    let request = Request {
        target: Address::Repository(assignment.run.key.repository),
        operation: Authority::ID,
        mutation: None,
        minimum: None,
        input: serde_json::to_value(assignment)?,
    };
    Ok(serde_json::from_value(
        fetch_cell(context, request).await?.output,
    )?)
}

pub(super) async fn drive(
    context: &Context,
    host: &Enrollment,
    run: &actions::Run,
    job: usize,
) -> Result<()> {
    let now = unix_now_ms()?;
    if !host.authorizes(run, now) {
        return Err(Error::AccessDenied);
    }
    let arch = match std::env::consts::ARCH {
        "aarch64" => "ARM64",
        "x86_64" => "X64",
        _ => return Err(Error::Invalid("Unsupported Actions architecture")),
    };
    let runner = serde_json::json!({"os":"Linux", "arch":arch, "environment":"self-hosted"});
    let storage = context.storage().map_err(Error::sdk)?;
    let prepare = |step, observation| {
        let request = actions::PrepareStep {
            run: run.clone(),
            job,
            step,
            observation,
        };
        let now = unix_now_ms()?;
        storage
            .transaction_sync(|s| Ok(request.instruction(&mut Transaction::alarm(s, now))?))
            .map_err(Error::sdk)
    };
    let first = prepare(
        0,
        Observation {
            runner: serde_json::from_value(runner.clone())?,
            files: Some(Default::default()),
            ..Default::default()
        },
    )?;
    let count = first.count;
    let mut step = serde_json::to_value(first)?;
    // The lease is assigned after reservation. Bind all static command
    // bytes first, then obtain the deadline only from Repository authority.
    let template = executor::command(step.clone(), runner.clone(), 0);
    let manifest = format!("{:x}", Sha256::digest(serde_json::to_vec(&template)?));
    let assignment = Assignment {
        run: run.clone(),
        job,
        executor: host.executor().to_owned(),
        manifest,
    };
    let target = Address::Repository(run.key.repository);
    let record = async |evidence| {
        command_from_alarm::<ExecutorPermit>(
            context,
            target,
            ExecutorPermit {
                assignment: assignment.clone(),
                evidence,
            },
        )
        .await
    };
    let (evidence, until) = match authority(context, &assignment).await? {
        None => {
            // Do not cross the create gate on a replayed or uncertain claim.
            if let Receipt::Reserve(_) = record(Evidence::Open).await? {
                storage.set_alarm(unix_now_ms()?).map_err(Error::sdk)?;
            }
            return Ok(());
        }
        Some(claim) => claim,
    };
    let child = match evidence {
        Evidence::Open => {
            let name = assignment.name()?;
            storage
                .transaction_sync(|s| {
                    Ok(actions::begin_open(
                        &Transaction::alarm(s, now),
                        job,
                        &name,
                    )?)
                })
                .map_err(Error::sdk)?;
            storage.sync().await.map_err(Error::sdk)?;
            if until <= unix_now_ms()? {
                return Ok(());
            }
            let child = match executor::open(context, &name).await {
                Ok(child) => child,
                Err(error) => {
                    if let Some(failure) = error.downcast_ref::<SandboxFailure>()
                        && matches!(
                            failure.kind,
                            SandboxFailureKind::Capacity | SandboxFailureKind::Refused
                        )
                    {
                        record(Evidence::OpenRefused(failure.kind)).await?;
                        return Ok(());
                    }
                    return Err(Error::sdk(error));
                }
            };
            record(Evidence::Catalog(child)).await?;
            // Re-read the acknowledged generation and lease before submission.
            storage.set_alarm(unix_now_ms()?).map_err(Error::sdk)?;
            return Ok(());
        }
        Evidence::Catalog(child) if child.state == SandboxAllocationState::Ready => child,
        _ => return Ok(()),
    };
    if until <= unix_now_ms()? {
        return Ok(());
    }
    if step["step"]["uses"]
        .as_str()
        .is_some_and(|s| s.starts_with("actions/checkout@"))
        && !executor::submitted(context, &child).map_err(Error::sdk)?
    {
        let server = host
            .server
            .get()
            .and_then(std::sync::Weak::upgrade)
            .ok_or(Error::Unavailable)?;
        let pack = Box::pin(checkout::pack(&server, run)).await?;
        step["source"] = serde_json::json!({"commit":run.commit,"pack":pack});
        // A transfer may outlive the grant or ownership epoch. The signed
        // attempt binds the Git commit, not a particular pack encoding.
        if authority(context, &assignment).await? != Some((Evidence::Catalog(child.clone()), until))
            || until <= unix_now_ms()?
        {
            return Ok(());
        }
    }
    let cmd = executor::command(step, runner.clone(), until);
    let Some(progress) = executor::advance(context, child.clone(), &assignment.manifest, cmd)
        .await
        .map_err(Error::sdk)?
    else {
        return Ok(());
    };
    if progress.observation["runner"] != runner || progress.index >= count {
        return Err(Error::Invalid("Invalid Actions step observation"));
    }
    let result: Observation = serde_json::from_value(progress.observation)?;
    let next = progress.index + 1;
    if next < count {
        let instruction = prepare(next, result)?;
        if progress.terminated
            || authority(context, &assignment).await?
                != Some((Evidence::Catalog(child.clone()), until))
            || until <= unix_now_ms()?
        {
            return Ok(());
        }
        let value = serde_json::to_value(instruction)?;
        executor::resume(context, child, progress.index, value)
            .await
            .map_err(Error::sdk)?;
        return Ok(());
    }
    if !progress.terminated {
        return Ok(());
    }
    let mut report = Report {
        assignment: assignment.clone(),
        sequence: 1,
        valid_until_ms: until,
        result: Some(result),
        signature: Vec::new(),
    };
    let permit = ExecutorPermit {
        assignment,
        evidence: Evidence::Catalog(child),
    };
    report.signature = host.key.sign(&report.message(&permit)?).to_bytes().to_vec();
    command_from_alarm::<Report>(context, target, report).await?;
    Ok(())
}
