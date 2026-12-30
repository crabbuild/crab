use super::*;
use std::sync::Arc;

#[test]
fn checkout_space_is_a_skip_only_with_the_guest_refusal_status() {
    let observation = json!({"omitted":"checkout_space","exit":0,"log":"ignored"});
    assert_eq!(
        result(&observation, 125),
        json!({"omitted":"checkout_space"})
    );
    assert_eq!(result(&observation, 1)["exit"], 1);
    assert_eq!(
        result(&json!({"omitted":"not_a_receipt"}), 125)["exit"],
        125
    );
}

#[test]
fn only_provider_exit_and_screened_output_reach_the_receipt() {
    let page = result(
        &json!({"exit":0,"accepted":true,"url":"https://example.invalid","log":"failed","truncated":true}),
        7,
    );
    assert_eq!(
        page,
        json!({"exit":7,"output":"failed","truncated":true,"timeout":false,"omitted":null})
    );
    for line in ["password=example-only", "\u{1b}[31mred", &"a".repeat(4097)] {
        let page = result(&json!({"log":line}), 1);
        assert_eq!(page["omitted"], "output_withheld");
        assert!(page["output"].is_null());
    }
}

fn start(ctx: &mut Transaction<'_>, session_minutes: Option<u16>) -> Result<(Key, IdentityKey)> {
    let key = Key {
        repository: Uuid::now_v7(),
        session: Uuid::now_v7(),
    };
    let actor = IdentityKey {
        issuer: "urn:crab:test".into(),
        subject: "alice".into(),
    };
    let ask = Ask {
        actor: actor.clone(),
        repository: key.repository,
        owner_epoch: 1,
        request_id: Uuid::now_v7(),
        session_minutes,
        login: [1; 32],
        issue: None,
        selection: None,
        branch: "refs/heads/main".into(),
        expected_head: "a".repeat(40),
        profile_digest: "b".repeat(64),
        execute: true,
        develop: true,
        prompt: "Run tests".into(),
    };
    initialize(ctx, key, true)?;
    Start::execute(
        ctx,
        FirstTurn {
            key,
            ask,
            created_ms: ctx.now_ms(),
        },
    )?;
    Ok((key, actor))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_alarm_or_claim_requires_resume_without_extending_the_session() {
    crate::cells::application::action_output_tests::with_storage(Arc::new(|storage| {
        Box::pin(async move {
            storage.transaction_sync(|s| {
                let now = unix_now_ms()?;
                let mut ctx = Transaction::alarm(s, now);
                let (key, actor) = start(&mut ctx, Some(90))?;
                let attempt = Uuid::now_v7();
                let update = |ctx: &mut Transaction<'_>, revision, change| {
                    Update::execute(
                        ctx,
                        Update {
                            key,
                            actor: actor.clone(),
                            epoch: 1,
                            revision,
                            attempt,
                            change,
                        },
                    )
                };
                ctx.wait(QUEUE_MS);
                assert!(crate::cells::agents::alarm(&ctx)?.is_none());
                let log = Journal::load(&ctx, key, &actor, 1)?;
                assert!(matches!(
                    log.records.last(),
                    Some(Record::Interrupted(Failure::QueueTimeout))
                ));
                assert!(log.resumable());
                assert_eq!(ctx.alarm_deadline()?, Some(now + 90 * 60_000));

                let resume = || Change::Resume {
                    request_id: Uuid::now_v7(),
                    choice: None,
                };
                update(&mut ctx, 2, resume())?;
                ctx.wait(QUEUE_MS);
                assert!(matches!(
                    update(&mut ctx, 3, Change::Claim)?,
                    MutationResult::Success(Some(4))
                ));
                assert!(Journal::load(&ctx, key, &actor, 1)?.resumable());
                update(&mut ctx, 4, resume())?;
                update(&mut ctx, 5, Change::Claim)?;
                let log = Journal::load(&ctx, key, &actor, 1)?;
                assert_eq!(log.status(), "running");
                assert_eq!(log.deadline, now + 90 * 60_000);
                update(
                    &mut ctx,
                    5,
                    Change::Append(Record::Reserved {
                        digest: "f".repeat(64),
                        maximum: Usage {
                            input: 1,
                            output: 1,
                            microusd: 1,
                        },
                    }),
                )?;
                ctx.wait(QUEUE_MS);
                // Queue time excludes the last live lease. Once the wait
                // expires, an uncertain provider charge still bars resume.
                assert!(crate::cells::agents::alarm(&ctx)?.is_some());
                ctx.wait(60_000);
                assert!(crate::cells::agents::alarm(&ctx)?.is_none());
                let interrupted = Journal::load(&ctx, key, &actor, 1)?;
                assert!(matches!(
                    interrupted.records.last(),
                    Some(Record::Interrupted(Failure::UnconfirmedCharge))
                ));
                assert!(!interrupted.resumable());
                ctx.wait(59 * 60_000);
                assert!(matches!(
                    Journal::load(&ctx, key, &actor, 1),
                    Err(Error::Expired)
                ));
                ctx.set_alarm(None)?;
                Ok(())
            })
        })
    }))
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unconfirmed_command_pauses_atomically_after_exact_retirement() {
    crate::cells::application::action_output_tests::with_storage(Arc::new(|storage| {
        Box::pin(async move {
            storage.transaction_sync(|s| {
                let now = unix_now_ms()?;
                let mut ctx = Transaction::alarm(s, now);
                let (key, actor) = start(&mut ctx, None)?;
                let attempt = Uuid::now_v7();
                let apply = |ctx: &mut Transaction<'_>, revision, change| {
                    Update::execute(
                        ctx,
                        Update {
                            key,
                            actor: actor.clone(),
                            epoch: 1,
                            revision,
                            attempt,
                            change,
                        },
                    )
                };
                let usage = Usage {
                    input: 10,
                    output: 10,
                    microusd: 1,
                };
                apply(&mut ctx, 1, Change::Claim)?;
                apply(
                    &mut ctx,
                    1,
                    Change::Append(Record::Reserved {
                        maximum: usage,
                        digest: "f".repeat(64),
                    }),
                )?;
                let part = Part::ToolCall {
                    id: "test".into(),
                    name: "run_command".into(),
                    arguments: json!({"revision":0,"command":"npm test"}),
                };
                apply(
                    &mut ctx,
                    2,
                    Change::Append(Record::Decision {
                        part,
                        usage,
                        continuation: None,
                    }),
                )?;
                assert!(matches!(
                    apply(&mut ctx, 3, Change::Dispatch { seconds: 481 }),
                    Err(Error::AccessDenied)
                ));
                apply(&mut ctx, 3, Change::Dispatch { seconds: 90 })?;
                let mut intent = ctx.document::<Intent>(COMMAND)?.unwrap();
                assert_eq!(intent.deadline, now + 150_000);
                apply(&mut ctx, 3, Change::Dispatch { seconds: 480 })?;
                assert_eq!(
                    ctx.document::<Intent>(COMMAND)?.unwrap().deadline,
                    intent.deadline
                );
                assert_eq!(ctx.document::<Intent>(COMMAND)?.unwrap().name, intent.name);
                let receipt = json!({"omitted":"command_unknown","command_revision":0});
                intent.result = Some(receipt.clone());
                ctx.put_document(COMMAND, &intent)?;
                let observe = |files| {
                    Change::Append(Record::Observation {
                        id: "test".into(),
                        result: receipt.to_string(),
                        files,
                        listing_after: None,
                        workspace_snapshot: None,
                    })
                };
                assert!(matches!(
                    apply(&mut ctx, 3, observe(None)),
                    Err(Error::RequestConflict)
                ));
                intent.retired = true;
                ctx.put_document(COMMAND, &intent)?;
                assert!(matches!(
                    apply(&mut ctx, 3, observe(Some(json!({"extra":"unsolicited"})))),
                    Err(Error::RequestConflict)
                ));
                assert!(matches!(
                    apply(&mut ctx, 3, observe(None))?,
                    MutationResult::Success(Some(5))
                ));
                assert!(ctx.document::<Intent>(COMMAND)?.is_none());
                let log = Journal::load(&ctx, key, &actor, 1)?;
                assert!(
                    log.resumable()
                        && matches!(
                            log.records.last(),
                            Some(Record::Interrupted(Failure::CommandUnknown))
                        )
                );
                assert!(matches!(
                    apply(&mut ctx, 5, Change::Claim)?,
                    MutationResult::Rejected(None)
                ));
                ctx.set_alarm(None)?;
                Ok(())
            })
        })
    }))
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn preview_steps_are_idempotent_and_follow_up_immediately_revokes_access() {
    crate::cells::application::action_output_tests::with_storage(Arc::new(|storage| {
        Box::pin(async move {
            storage.transaction_sync(|s| {
                let now = unix_now_ms()?;
                let mut ctx = Transaction::alarm(s, now);
                let (key, actor) = start(&mut ctx, None)?;
                let view = Uuid::now_v7();
                let apply = |ctx: &mut Transaction<'_>, revision, change| {
                    Update::execute(
                        ctx,
                        Update {
                            key,
                            actor: actor.clone(),
                            epoch: 1,
                            revision,
                            attempt: view,
                            change,
                        },
                    )
                };
                let usage = Usage {
                    input: 10,
                    output: 10,
                    microusd: 1,
                };
                apply(&mut ctx, 1, Change::Claim)?;
                apply(
                    &mut ctx,
                    1,
                    Change::Append(Record::Reserved {
                        maximum: usage,
                        digest: "f".repeat(64),
                    }),
                )?;
                apply(
                    &mut ctx,
                    2,
                    Change::Append(Record::Decision {
                        continuation: None,
                        part: Part::Text {
                            text: "ready".into(),
                        },
                        usage,
                    }),
                )?;
                apply(&mut ctx, 3, Change::Append(Record::Done))?;
                let open = || {
                    Change::Preview(PreviewAction::Open {
                        path: "index.html".into(),
                        workspace_revision: 1,
                    })
                };
                for _ in 0..2 {
                    assert!(matches!(
                        apply(&mut ctx, 4, open())?,
                        MutationResult::Success(Some(4))
                    ));
                }
                let click = |step, x| Change::Preview(PreviewAction::Click { step, x, y: 100 });
                assert!(matches!(
                    apply(&mut ctx, 4, click(1, 100))?,
                    MutationResult::Rejected(None)
                ));
                let mut intent = ctx.document::<Intent>(COMMAND)?.unwrap();
                let preview = intent.preview.as_mut().unwrap();
                preview.jpeg = Some("snapshot".into());
                preview.alive_until = now + 12000;
                ctx.put_document(COMMAND, &intent)?;
                for _ in 0..2 {
                    assert!(matches!(
                        apply(&mut ctx, 4, click(1, 100))?,
                        MutationResult::Success(Some(4))
                    ));
                }
                for invalid in [click(1, 101), click(1, 768), click(2, 100), click(13, 100)] {
                    assert!(matches!(
                        apply(&mut ctx, 4, invalid)?,
                        MutationResult::Rejected(None)
                    ));
                }
                let read = || (key, actor.clone(), 1, view, None);
                assert!(ReadPreview::execute(&mut ctx, read())?.is_some());
                apply(
                    &mut ctx,
                    4,
                    Change::Continue {
                        request_id: Uuid::now_v7(),
                        prompt: "next".into(),
                    },
                )?;
                assert!(ReadPreview::execute(&mut ctx, read())?.is_none());
                let retiring = ctx.document::<Intent>(COMMAND)?.unwrap();
                assert!(retiring.result.is_some() && !retiring.retired);
                ctx.set_alarm(None)?;
                Ok(())
            })
        })
    }))
    .await;
}
