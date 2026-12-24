use super::*;
use crate::cells::repository::{CreatePull, CreatePullInput, CreatePullOutcome, RepositoryAuthor};
use crate::tests::server as fixtures;

pub(in crate::cells::repository) struct Exercise;

impl Mutation for Exercise {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 65_523;
    type Input = Uuid;
    type Output = (usize, Vec<u64>);

    fn execute(
        ctx: &mut Transaction<'_>,
        repository: Uuid,
    ) -> Result<MutationResult<Self::Output>> {
        let reference = "refs/heads/main".to_owned();
        for number in 1..=17 {
            let input = CreatePullInput {
                metadata: Default::default(),
                code_owner_requests: Default::default(),
                draft: false,
                submission_id: *Uuid::now_v7().as_bytes(),
                author: RepositoryAuthor {
                    issuer: "https://identity.test".into(),
                    subject: "alice".into(),
                    name: "Alice".into(),
                },
                title: format!("Test {number}"),
                body: String::new(),
                base_ref: reference.clone(),
                base_oid: "a".repeat(40),
                head_ref: format!("refs/heads/proposal-{number}"),
                head_repository: (number == 2).then(Uuid::now_v7),
                head_oid: "b".repeat(40),
            };
            if !matches!(
                CreatePull::execute(ctx, input)?,
                MutationResult::Success(CreatePullOutcome::Created(_))
            ) {
                return Err(Error::RequestConflict);
            }
        }
        let mut ledger = state(ctx)?.ok_or(Error::RequestConflict)?;
        ledger.queued = 3;
        ctx.put_document(STATE, &ledger)?;
        ctx.install_schema("DROP INDEX actions_pull_head; DROP INDEX actions_pull_base;")?;
        ctx.delete_document(INDEXES)?;
        if GetState::execute(ctx, ())? != LifecycleStatus::Outdated {
            return Err(Error::RequestConflict);
        }
        Prepare::execute(ctx, PrepareLifecycleInput { version: 0 })?;
        if GetState::execute(ctx, ())? != LifecycleStatus::Ready {
            return Err(Error::RequestConflict);
        }
        let queued = state(ctx)?.ok_or(Error::RequestConflict)?.queued;
        let mut sweep = Sweep {
            id: Uuid::now_v7(),
            repository,
            epoch: 1,
            enrollment: "test".into(),
            reference,
            base: "c".repeat(40),
            transaction: Some("d".repeat(64)),
            cursor: 0,
            through: 17,
            at: ctx.now_ms(),
        };
        // A head change supersedes the sweep even if its worker is delayed.
        ctx.put_document(&pull::latest(1), &(Uuid::now_v7(), Some(sweep.id)))?;
        ctx.put_document(SWEEP, &sweep)?;
        let Some(push::Work::Refresh(first)) = due(ctx)? else {
            return Err(Error::RequestConflict);
        };
        if due(ctx)?.is_some() {
            return Err(Error::RequestConflict);
        }
        let mut seen: Vec<_> = first.heads.iter().map(|item| item.0).collect();
        sweep.cursor = first.last;
        ctx.put_document(SWEEP, &sweep)?;
        // A lost response from the previous page cannot cancel this one.
        Advance::execute(ctx, first.resolve(None))?;
        let Some(push::Work::Refresh(second)) = due(ctx)? else {
            return Err(Error::RequestConflict);
        };
        seen.extend(second.heads.iter().map(|item| item.0));
        Advance::execute(ctx, second.resolve(None))?;
        if active(ctx)?.is_some() {
            return Err(Error::RequestConflict);
        }
        Ok(MutationResult::Success((queued, seen)))
    }
}

/// As if every refresh had used an earlier approval.
pub(crate) struct ForgetApproval;

impl Mutation for ForgetApproval {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 65_510;
    type Input = ();
    type Output = bool;

    fn execute(ctx: &mut Transaction<'_>, (): ()) -> Result<MutationResult<bool>> {
        Ok(MutationResult::Success(ctx.delete_document(APPROVAL)?))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn index_preparation_preserves_queue_and_refresh_pages_skip_forks_and_newer_events() {
    let server = fixtures::fixture().await;
    let repo = server.repositories.values()[0].id;
    let result = server
        .cells()
        .unwrap()
        .command::<Exercise>(repo, crate::app::mutation_identity().unwrap(), repo)
        .await;
    fixtures::close(&server).await;
    assert_eq!(result.unwrap().output, (3, (3..=17).collect()));
}
