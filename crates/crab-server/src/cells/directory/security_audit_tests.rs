use super::*;
use crate::cells::{Address, application::MutationIdentity, runtime};
use cellule::sdk::ShutdownMode;

fn event(subject: &str) -> Event {
    Event {
        format: 1,
        source: Source::Account,
        target: Some(IdentityKey {
            issuer: "https://issuer.example".into(),
            subject: subject.into(),
        }),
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

fn anonymous() -> Event {
    Event {
        format: 1,
        source: Source::Flow,
        target: None,
        delta: Delta {
            id: Uuid::new_v4(),
            occurred_at_ms: 1000,
            previous_revision: 1,
            revision: 2,
            initiator: Initiator::SignIn,
            change: Change::SignInRejected {
                issuer: "https://issuer.example".into(),
                attempt_id: Uuid::new_v4(),
                stage: SignInStage::Verification,
                outcome: SignInOutcome::Rejected,
            },
        },
    }
}

#[test]
fn optional_target_preserves_identity_event_bytes_and_refuses_cross_source_targets() {
    #[derive(Serialize)]
    struct Previous<'a> {
        format: u32,
        source: Source,
        target: &'a IdentityKey,
        delta: &'a Delta,
    }
    let value = event("alice");
    let previous = serde_json::to_vec(&Previous {
        format: value.format,
        source: value.source,
        target: value.target.as_ref().unwrap(),
        delta: &value.delta,
    })
    .unwrap();
    assert_eq!(value.bytes().unwrap(), previous);
    assert_eq!(value.digest().unwrap(), *blake3::hash(&previous).as_bytes());
    let mut invalid = value.clone();
    invalid.target = None;
    assert!(invalid.bytes().is_err());
    let mut invalid = anonymous();
    invalid.target = value.target;
    assert!(invalid.bytes().is_err());
    let bytes = anonymous().bytes().unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("subject"));
}

#[test]
fn deploy_events_target_repository_authority_and_require_a_real_browser_initiator() {
    let mut value = anonymous();
    value.source = Source::DeployToken;
    value.delta.initiator = Initiator::Browser {
        sign_in_id: Uuid::new_v4(),
    };
    value.delta.change = Change::DeployTokenIssued {
        repository_id: Uuid::new_v4(),
        credential_id: Uuid::new_v4(),
        expires_at: 5000,
    };
    let bytes = value.bytes().unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("subject"));
    assert_eq!(value.digest().unwrap(), *blake3::hash(&bytes).as_bytes());
    let mut invalid = value.clone();
    invalid.target = event("alice").target;
    assert!(invalid.bytes().is_err());
    let mut invalid = value.clone();
    invalid.delta.initiator = Initiator::CredentialMaintenance;
    assert!(invalid.bytes().is_err());
    value.delta.change = Change::DeployTokenRevoked {
        repository_id: Uuid::new_v4(),
        credential_id: Uuid::new_v4(),
    };
    assert!(value.bytes().is_ok());
    value.delta.initiator = Initiator::Browser {
        sign_in_id: Uuid::nil(),
    };
    assert!(value.bytes().is_err());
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
    changed.target.as_mut().unwrap().subject = "bob".into();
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
    let unqualified = anonymous();
    node.client
        .command::<Append>(
            Address::Directory,
            request(),
            AppendInput {
                digest: unqualified.digest().unwrap(),
                event: unqualified,
            },
        )
        .await
        .unwrap();
    let filter = Filter {
        target: event("alice").target,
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
    let all = node
        .client
        .query::<Export>(
            Address::Directory,
            None,
            PageInput {
                filter: Filter::default(),
                continuation: None,
            },
        )
        .await
        .unwrap()
        .output;
    let tail = node
        .client
        .query::<Export>(
            Address::Directory,
            None,
            PageInput {
                filter: Filter::default(),
                continuation: all.next,
            },
        )
        .await
        .unwrap()
        .output;
    assert!(
        tail.entries
            .iter()
            .any(|entry| entry.sequence == 21 && entry.event.target.is_none())
    );
    runtime::finish_shutdown(node.node.shutdown(ShutdownMode::Preserve).await.unwrap()).unwrap();
    assert_eq!((first.through, second.through), (21, 21));
    assert_eq!(first.entries.len() + second.entries.len(), 10);
    assert!(
        first.entries.iter().chain(&second.entries).all(|e| e
            .event
            .target
            .as_ref()
            .unwrap()
            .subject
            == "alice"
            && e.sequence <= 21)
    );
    assert!(mismatched.is_err());
    assert!(second.next.is_none());
}

#[test]
fn scim_deletion_requires_qualified_provisioning_and_exact_resource_version() {
    let mut value = event("alice");
    value.source = Source::ScimUser;
    value.delta.previous_revision = 1;
    value.delta.revision = 2;
    value.delta.initiator = Initiator::Provisioning;
    value.delta.change = Change::ScimUserDeleted {
        resource_id: Uuid::new_v4(),
        version: 2,
    };
    assert!(value.bytes().is_ok());
    for invalid in [
        {
            let mut v = value.clone();
            v.target = None;
            v
        },
        {
            let mut v = value.clone();
            v.source = Source::Account;
            v
        },
        {
            let mut v = value.clone();
            v.delta.initiator = Initiator::SignIn;
            v
        },
        {
            let mut v = value.clone();
            v.delta.revision = 3;
            v
        },
    ] {
        assert!(invalid.bytes().is_err());
    }
}
