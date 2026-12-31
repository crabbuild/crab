use super::*;
use crate::cells::{
    directory::IdentityKey,
    repository::{iceberg_wakes, issues::transfer::recovery::schedule_test_transfer},
};

pub(in crate::cells::repository) fn exercise(
    ctx: &mut Transaction<'_>,
    repository: Uuid,
    action: &str,
) -> Result<()> {
    let ask = Ask {
        repository,
        actor: IdentityKey {
            issuer: "urn:crab:test".into(),
            subject: "alice".into(),
        },
        owner_epoch: 1,
        request_id: Uuid::now_v7(),
        session_minutes: None,
        login: [7; 32],
        issue: None,
        selection: None,
        branch: "refs/heads/main".into(),
        expected_head: "a".repeat(40),
        develop: false,
        execute: false,
        profile_digest: "b".repeat(64),
        prompt: "Show the default branch".into(),
    };
    ctx.delete_document(LEDGER)?;
    assert_eq!(GetState::execute(ctx, ())?, LifecycleStatus::Outdated);
    assert!(matches!(
        Admit::execute(ctx, ask.clone()),
        Err(Error::SchemaUnavailable)
    ));
    Prepare::execute(ctx, PrepareLifecycleInput { version: 0 })?;
    assert_eq!(GetState::execute(ctx, ())?, LifecycleStatus::Ready);
    let now = ctx.now_ms();
    let sql = Uuid::now_v7();
    iceberg_wakes::update(ctx, sql, Some(now + 20_000))?;
    schedule_test_transfer(ctx, Some(10_000))?;
    let MutationResult::Success(Admission::Accepted(key)) = Admit::execute(ctx, ask.clone())?
    else {
        panic!("expected admission");
    };
    assert_eq!(ctx.alarm_deadline()?, Some(now));
    let (turn, first) = due(ctx)?.unwrap();
    assert_eq!(ctx.alarm_deadline()?, Some(now + 10_000));
    schedule_test_transfer(ctx, None)?;
    assert_eq!(ctx.alarm_deadline()?, Some(now + 15_000));
    ctx.delete_document(action)?;
    schedule(ctx)?;
    assert_eq!(ctx.alarm_deadline()?, Some(now + 20_000));
    ctx.wait(20_000);
    let work = iceberg_wakes::take_due(ctx)?;
    assert_eq!(work.requests, [sql]);
    assert!(work.cleanup.is_empty() && work.queued.is_empty());
    iceberg_wakes::update(ctx, sql, None)?;
    assert_eq!(ctx.alarm_deadline()?, Some(now + RETRY_MS));

    ctx.wait(RETRY_MS - 20_000);
    let (_, second) = due(ctx)?.unwrap();
    acknowledge(ctx, key, first)?;
    let input = outbox(key.session);
    assert!(ctx.document::<FirstTurn>(&input)?.is_some());
    acknowledge(ctx, key, second)?;
    assert!(ctx.document::<FirstTurn>(&input)?.is_none());
    let access = Access {
        session: key.session,
        actor: ask.actor.clone(),
        epoch: ask.owner_epoch,
    };
    let reserve = |decision, maximum| Control::Reserve {
        decision,
        maximum,
        actor_limit: 50,
        repository_limit: 100,
    };
    let mut charge = |change| Control::execute(ctx, (access.clone(), change));
    assert!(matches!(
        charge(reserve(2, 50))?,
        MutationResult::Success(true)
    ));
    assert!(matches!(
        charge(reserve(2, 50))?,
        MutationResult::Rejected(false)
    ));
    for _ in 0..2 {
        assert!(matches!(
            charge(Control::Settle {
                decision: 2,
                actual: 10
            })?,
            MutationResult::Success(true)
        ));
    }
    assert!(matches!(
        charge(reserve(5, 41))?,
        MutationResult::Rejected(false)
    ));
    assert!(matches!(
        charge(reserve(5, 40))?,
        MutationResult::Success(true)
    ));
    let spend = |ctx: &mut Transaction<'_>| -> Result<_> {
        let status = InspectAdmission::execute(ctx, ())?.unwrap();
        Ok((
            status.spend_epoch,
            status.debited_microusd,
            status.open_reservations_microusd,
        ))
    };
    assert_eq!(spend(ctx)?, (1, 50, 40));
    assert_eq!(ctx.alarm_deadline()?, Some(turn.deadline()));
    ctx.wait(turn.deadline() - ctx.now_ms());
    assert!(due(ctx)?.is_none());
    assert_eq!(spend(ctx)?, (1, 50, 0));
    assert_eq!(ctx.alarm_deadline()?, None);
    assert!(
        matches!(Admit::execute(ctx, ask.clone())?, MutationResult::Success(Admission::Accepted(saved)) if saved == key)
    );
    assert_eq!(deadline(ctx)?, None);

    use crate::cells::repository::actions::publication::{Deleted, Owned};
    let mut next = ask;
    next.request_id = Uuid::now_v7();
    next.develop = true;
    next.execute = true;
    next.session_minutes = Some(90);
    Admit::execute(ctx, next.clone())?;
    let (pending, late) = due(ctx)?.unwrap();
    ctx.wait(crate::cells::agents::QUEUE_MS);
    acknowledge(ctx, pending.key, late)?;
    assert!(due(ctx)?.is_none());
    let abandoned = retire(ctx)?.unwrap();
    assert_eq!(abandoned.key, pending.key);
    Retired::execute(ctx, abandoned)?;
    assert_eq!(deadline(ctx)?, None);

    next.request_id = Uuid::now_v7();
    Admit::execute(ctx, next.clone())?;
    assert!(retire(ctx)?.is_none());
    let (live, receipt) = due(ctx)?.unwrap();
    acknowledge(ctx, live.key, receipt)?;
    assert_eq!(deadline(ctx)?, Some(ctx.now_ms() + 90 * 60_000));
    ctx.wait(90 * 60_000);
    let expired = retire(ctx)?.unwrap();
    assert_eq!(expired.key, live.key);
    due(ctx)?;
    Retired::execute(ctx, expired)?;
    assert_eq!(deadline(ctx)?, None);

    next.request_id = Uuid::now_v7();
    Admit::execute(ctx, next.clone())?;
    let (old, retry) = due(ctx)?.unwrap();
    Owned::execute(ctx, 2)?;
    Owned::execute(ctx, 1)?;
    assert_eq!(spend(ctx)?, (2, 0, 0));
    acknowledge(ctx, old.key, retry)?;
    let pin = retire(ctx)?.unwrap();
    assert_eq!(pin.key, old.key);
    assert_eq!(deadline(ctx)?, Some(ctx.now_ms() + RETRY_MS));
    Retired::execute(ctx, pin)?;
    assert_eq!(deadline(ctx)?, None);
    assert!(
        ctx.document::<FirstTurn>(&outbox(old.key.session))?
            .is_none()
    );
    assert!(matches!(
        Admit::execute(ctx, next.clone()),
        Err(Error::AccessDenied)
    ));
    Deleted::execute(ctx, 3)?;
    next.owner_epoch = 3;
    next.request_id = Uuid::now_v7();
    assert!(matches!(
        Admit::execute(ctx, next.clone()),
        Err(Error::AccessDenied)
    ));
    Owned::execute(ctx, 3)?;
    Admit::execute(ctx, next)?;
    Deleted::execute(ctx, 3)?;
    let (turn, delivery) = due(ctx)?.unwrap();
    acknowledge(ctx, turn.key, delivery)?;
    let access = Access {
        session: turn.key.session,
        actor: turn.ask.actor.clone(),
        epoch: 3,
    };
    let mut second = turn.ask.clone();
    second.request_id = Uuid::now_v7();
    second.profile_digest = "c".repeat(64);
    let MutationResult::Success(Admission::Accepted(kept)) = Admit::execute(ctx, second.clone())?
    else {
        panic!("second profile")
    };
    let change = || SelectProfiles {
        repository,
        owner_epoch: 3,
        actor: second.actor.clone(),
        previous: None,
        policy: ProfilePolicy {
            revision: Uuid::now_v7(),
            allowed: vec![second.profile_digest.clone()],
        },
    };
    let publication = Uuid::now_v7();
    Control::execute(ctx, (access.clone(), Control::Publish(publication)))?;
    assert!(matches!(
        SelectProfiles::execute(ctx, change())?,
        MutationResult::Rejected(None)
    ));
    assert!(Check::execute(ctx, access.clone())?.is_some());
    Control::execute(ctx, (access.clone(), Control::Published(publication)))?;
    assert!(
        matches!(SelectProfiles::execute(ctx,change())?,MutationResult::Success(Some(ids)) if ids == [turn.key.session])
    );
    assert!(Check::execute(ctx, access)?.is_none());
    assert_eq!(retire(ctx)?.unwrap().key, turn.key);
    assert_eq!(due(ctx)?.unwrap().0.key, kept);
    // Ownership turns over before the next profile is configured. The
    // same local profile name now has a different execution digest.
    Owned::execute(ctx, 4)?;
    second.owner_epoch = 4;
    second.request_id = Uuid::now_v7();
    second.profile_digest = "d".repeat(64);
    assert!(matches!(
        Admit::execute(ctx, second)?,
        MutationResult::Rejected(Admission::ProfileDisabled)
    ));
    Ok(())
}
