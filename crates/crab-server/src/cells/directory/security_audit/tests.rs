use super::*;
use crate::cells::{Address, application::MutationIdentity, runtime};
use cellar::sdk::ShutdownMode;

fn event(subject: &str) -> Event {
    Event {
        format: 1,
        source: Source::Account,
        target: IdentityKey {
            issuer: "https://issuer.example".into(),
            subject: subject.into(),
        },
        delta: Delta {
            id: Uuid::new_v4(),
            occurred_at_ms: 1000,
            previous_revision: 0,
            revision: 1,
            initiator: Initiator::Operator {
                certificate_sha256: [7; 32],
            },
            change: Change::OperatorHold {
                before: false,
                after: true,
            },
        },
    }
}
fn request() -> MutationIdentity {
    crate::app::mutation_identity().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn permanent_account_event_receipt_survives_reply_loss_and_rejects_id_reuse() {
    let temp = tempfile::tempdir().unwrap();
    let node = runtime::test_node(temp.path(), "127.0.0.1:8788".parse().unwrap()).await;
    node.client.initialize(Address::Directory).await.unwrap();
    let input = event("alice");
    let missing = node
        .client
        .command::<Append>(
            Address::Directory,
            request(),
            AppendInput {
                digest: input.digest().unwrap(),
                event: input.clone(),
            },
        )
        .await;
    node.client
        .command::<Prepare>(Address::Directory, request(), ())
        .await
        .unwrap();
    let original = node
        .client
        .command::<Append>(
            Address::Directory,
            request(),
            AppendInput {
                digest: input.digest().unwrap(),
                event: input.clone(),
            },
        )
        .await
        .unwrap()
        .output;
    // A new transport identity models a lost acknowledgement after the native
    // command receipt expires; only the permanent event identity recovers it.
    let replay = node
        .client
        .command::<Append>(
            Address::Directory,
            request(),
            AppendInput {
                digest: input.digest().unwrap(),
                event: input.clone(),
            },
        )
        .await
        .unwrap()
        .output;
    let mut changed = input;
    changed.target.subject = "bob".into();
    let conflict = node
        .client
        .command::<Append>(
            Address::Directory,
            request(),
            AppendInput {
                digest: changed.digest().unwrap(),
                event: changed,
            },
        )
        .await;
    let status = node
        .client
        .query::<GetStatus>(Address::Directory, None, ())
        .await
        .unwrap()
        .output;
    runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
    assert!(matches!(missing, Err(Error::SchemaUnavailable)));
    assert_eq!(original, replay);
    assert!(conflict.is_err());
    assert_eq!(
        status,
        Status::Ready {
            format: 1,
            through: 1
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn export_continuation_keeps_filter_and_upper_sequence_when_late_events_arrive() {
    let temp = tempfile::tempdir().unwrap();
    let node = runtime::test_node(temp.path(), "127.0.0.1:8788".parse().unwrap()).await;
    node.client.initialize(Address::Directory).await.unwrap();
    node.client
        .command::<Prepare>(Address::Directory, request(), ())
        .await
        .unwrap();
    for i in 0..20 {
        let value = event(if i % 2 == 0 { "alice" } else { "bob" });
        node.client
            .command::<Append>(
                Address::Directory,
                request(),
                AppendInput {
                    digest: value.digest().unwrap(),
                    event: value,
                },
            )
            .await
            .unwrap();
    }
    let filter = Filter {
        target: Some(event("alice").target),
    };
    let first = node
        .client
        .query::<Export>(
            Address::Directory,
            None,
            PageInput {
                filter: filter.clone(),
                continuation: None,
            },
        )
        .await
        .unwrap()
        .output;
    let late = event("alice");
    node.client
        .command::<Append>(
            Address::Directory,
            request(),
            AppendInput {
                digest: late.digest().unwrap(),
                event: late,
            },
        )
        .await
        .unwrap();
    let mismatched = node
        .client
        .query::<Export>(
            Address::Directory,
            None,
            PageInput {
                filter: Filter::default(),
                continuation: first.next.clone(),
            },
        )
        .await;
    let second = node
        .client
        .query::<Export>(
            Address::Directory,
            None,
            PageInput {
                filter,
                continuation: first.next.clone(),
            },
        )
        .await
        .unwrap()
        .output;
    runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
    assert_eq!((first.through, second.through), (20, 20));
    assert_eq!(first.entries.len() + second.entries.len(), 10);
    assert!(
        first
            .entries
            .iter()
            .chain(&second.entries)
            .all(|e| e.event.target.subject == "alice" && e.sequence <= 20)
    );
    assert!(mismatched.is_err());
    assert!(second.next.is_none());
}
