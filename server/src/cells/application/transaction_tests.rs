use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn savepoints_inherit_the_callers_scope() {
    action_output_tests::with_storage(Arc::new(|storage| {
        Box::pin(async move {
            let alarm = Transaction::alarm(&storage, 123);
            assert!(matches!(alarm.owner_epoch(), Err(Error::Unavailable)));
            assert!(alarm.executor.is_none());
            assert_eq!(alarm.result_bytes, MAX_RESULT_BYTES);
            let request = Transaction {
                owner_epoch: Some(7),
                result_bytes: super::super::quorum::RESULT_BYTES,
                ..alarm
            };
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
