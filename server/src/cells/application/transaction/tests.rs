use super::super::action_output_tests;
use super::*;
use std::sync::Arc;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn savepoints_inherit_the_callers_scope() {
    action_output_tests::with_storage(Arc::new(|storage| {
        Box::pin(async move {
            let alarm = Transaction::alarm(&storage, 123);
            assert!(matches!(alarm.owner_epoch(), Err(Error::Unavailable)));
            assert!(alarm.executor.is_none());
            assert_eq!(alarm.result_bytes, MAX_RESULT_BYTES);
            let request =
                Transaction::request(&storage, 123, 7, crate::cells::quorum::RESULT_BYTES, None);
            assert_eq!(request.owner_epoch()?, 7);
            for parent in [alarm, request] {
                parent.apply(|nested| {
                    assert_eq!(nested.now_ms(), 123);
                    assert_eq!(nested.owner_epoch, parent.owner_epoch);
                    assert_eq!(nested.result_bytes, parent.result_bytes);
                    assert!(nested.executor.is_none());
                    nested.wait(1);
                    Ok(MutationResult::Success(()))
                })?;
                assert_eq!(parent.now_ms(), 123);
            }
            Ok(())
        })
    }))
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sql_and_documents_commit_and_roll_back_together() {
    action_output_tests::with_storage(Arc::new(|storage| {
        Box::pin(async move {
            let tx = Transaction::alarm(&storage, 123);
            tx.install_schema("CREATE TABLE changeset (id INTEGER PRIMARY KEY);")?;
            for id in [1, 2, 3] {
                let result = tx.apply(|nested| {
                    nested.query("INSERT INTO changeset VALUES (?)", &[SqlValue::Integer(id)])?;
                    nested.put_document("change/last", &id)?;
                    match id {
                        1 => Ok(MutationResult::Success(())),
                        2 => Ok(MutationResult::Rejected(())),
                        _ => Err(Error::Unavailable),
                    }
                });
                assert!(matches!(
                    (id, result),
                    (1, Ok(MutationResult::Success(())))
                        | (2, Ok(MutationResult::Rejected(())))
                        | (3, Err(Error::Unavailable))
                ));
            }
            let rows = tx.query("SELECT id FROM changeset", &[])?.rows;
            assert_eq!(rows, vec![vec![SqlValue::Integer(1)]]);
            assert_eq!(tx.document::<i64>("change/last")?, Some(1));
            Ok(())
        })
    }))
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn document_pages_bound_the_read_and_exclude_the_cursor() {
    action_output_tests::with_storage(Arc::new(|storage| {
        Box::pin(async move {
            let tx = Transaction::alarm(&storage, 123);
            for id in 1..=3 {
                tx.put_document(&format!("item/{id}"), &id)?;
            }
            assert_eq!(
                tx.documents_after::<i32>("item/", Some("item/1"), 1)?,
                [("item/2".to_owned(), 2)]
            );
            for limit in [0, 52] {
                assert!(matches!(
                    tx.documents::<i32>("item/", None, limit),
                    Err(Error::Invalid(_))
                ));
            }
            Ok(())
        })
    }))
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replay_precedes_expiration_and_does_not_repeat_rejected_writes() {
    use super::super::{Address, MutationIdentity, Request, receipts};
    use uuid::Uuid;
    action_output_tests::with_storage(Arc::new(|storage| Box::pin(async move {
        storage.transaction_sync(|storage| {
            let mut tx = Transaction::alarm(storage, 10);
            tx.install_schema("CREATE TABLE repository_identity(singleton INTEGER PRIMARY KEY, app_revision INTEGER);
            INSERT INTO repository_identity VALUES (1, 7);
            CREATE TABLE repository_command_receipts(request_id BLOB PRIMARY KEY, digest BLOB, expires_at_ms INTEGER, reply BLOB);")?;
            let id = MutationIdentity { request_id: Uuid::from_u128(1), issued_at_ms: 1, expires_at_ms: 20 };
            let request = |input: u32| Request {
                target: Address::Repository(Uuid::from_u128(2)), operation: 1,
                mutation: Some(id), input: input.into(), minimum: None,
            };
            let rejected = receipts::execute(&mut tx, request(1), id, true, |nested, _| {
                nested.put_document("rejected", &true)?;
                Ok(MutationResult::Rejected(42.into()))
            })?;
            assert_eq!(tx.document::<bool>("rejected")?, None);
            assert_eq!(serde_json::to_string(&rejected)?, r#"{"revision":7,"rejected":true,"output":42}"#);
            tx.wait(20);
            tx.query("UPDATE repository_identity SET app_revision = 8", &[])?;
            let replay = receipts::execute(&mut tx, request(1), id, true, |_, _| unreachable!())?;
            assert_eq!(serde_json::to_vec(&replay)?, serde_json::to_vec(&rejected)?);
            assert!(matches!(receipts::execute(&mut tx, request(2), id, false, |_, _| unreachable!()), Err(Error::RequestConflict)));
            // The probe delegates to real repository initialization next. Its
            // partial identity table would make that path skip schema creation.
            storage.rollback()?;
            Ok(())
        })
    }))).await;
}
