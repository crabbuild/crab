use super::*;
use crate::cells::application::Mutation;
use crate::{
    app::mutation_identity,
    cells::{Address, runtime},
};
use serde_json::json;

#[derive(Deserialize, Serialize)]
pub(crate) struct Raw {
    pub records: Vec<(String, Value)>,
    pub reset: bool,
}
pub(crate) struct SeedRetained;
impl Mutation for SeedRetained {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 66_622;
    type Input = Raw;
    type Output = ();
    fn execute(context: &mut Transaction<'_>, input: Raw) -> Result<MutationResult<()>> {
        if input.reset {
            context.delete_document(KEY)?;
        }
        for (key, value) in input.records {
            if value.is_null() {
                context.delete_document(&key)?;
            } else {
                context.put_document(&key, &value)?;
            }
        }
        Ok(MutationResult::Success(()))
    }
}
pub(crate) struct ReadOriginal;
impl Read for ReadOriginal {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 66_622;
    type Input = String;
    type Output = Option<Value>;
    fn execute(context: &mut Transaction<'_>, key: String) -> Result<Self::Output> {
        context.document(&key)
    }
}

async fn step(
    client: &crate::cells::CellClient,
    target: Address,
    operator: Uuid,
    state: &State,
    mappings: Vec<Mapping>,
) -> State {
    let query = state.query.clone().unwrap_or(Query {
        kind: Kind::Preferences,
        after: None,
    });
    let page = client
        .query::<Inspect>(target, None, query.clone())
        .await
        .unwrap()
        .output;
    let input = Input {
        source: "1".repeat(64),
        actor: operator,
        reason: "Preserve retained watch choices".into(),
        writers_drained: true,
        expected_revision: state.revision,
        expected: page.digest,
        query,
        mappings,
    };
    let output = client
        .command::<Prepare>(target, mutation_identity().unwrap(), input.clone())
        .await
        .unwrap()
        .output;
    let Outcome::Applied(next) = output else {
        panic!("Reviewed watch step must apply")
    };
    let repeated = client
        .command::<Prepare>(target, mutation_identity().unwrap(), input)
        .await
        .unwrap()
        .output;
    assert!(matches!(repeated, Outcome::Applied(value) if value == next));
    next
}

#[tokio::test(flavor = "multi_thread")]
async fn retained_muted_and_dismissed_choices_copy_without_enrollment_or_source_mutation() {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let target = Address::Repository(Uuid::now_v7());
    runtime.client.initialize(target).await.unwrap();
    let identity = IdentityKey {
        issuer: "https://first.example".into(),
        subject: "first-subject".into(),
    };
    let account = Uuid::now_v7();
    let hash = old_hash(&identity).unwrap();
    let preference_key = format!("{}{}", Kind::Preferences.prefix(), hash);
    let preference =
        json!({"preference":{"mode":"muted","version":7},"issues_after":null,"pulls_after":null});
    let discussion_key = format!(
        "{}issue/0000000000000001/preferences/{hash}",
        Kind::Discussions.prefix()
    );
    let discussion = json!({"preference":{"mode":"unsubscribed","version":9},"after":10,"choice_after":10,"dismissed":{"through":{"created_at_ms":100,"id":Uuid::now_v7()},"resumed":false}});
    runtime
        .client
        .command::<SeedRetained>(
            target,
            mutation_identity().unwrap(),
            Raw {
                reset: true,
                records: vec![
                    (preference_key.clone(), preference.clone()),
                    (discussion_key.clone(), discussion.clone()),
                ],
            },
        )
        .await
        .unwrap();
    assert!(
        !runtime
            .client
            .query::<GetState>(target, None, ())
            .await
            .unwrap()
            .output
            .complete
    );
    assert!(matches!(
        runtime
            .client
            .query::<super::super::Get>(target, None, account)
            .await,
        Err(Error::SchemaUnavailable)
    ));
    let mapping = Mapping {
        key: preference_key.clone(),
        accounts: vec![AccountMapping { identity, account }],
        actor: None,
    };
    let mut state = empty();
    state = step(&runtime.client, target, account, &state, vec![mapping]).await;
    while !state.complete {
        state = step(&runtime.client, target, account, &state, Vec::new()).await;
    }
    assert_eq!(
        state.phases.iter().map(|p| p.captured.records).sum::<u64>(),
        4
    );
    assert!(state.phases.iter().all(|p| p.captured == p.verified));
    assert_eq!(
        runtime
            .client
            .query::<ReadOriginal>(target, None, preference_key)
            .await
            .unwrap()
            .output,
        Some(preference)
    );
    assert_eq!(
        runtime
            .client
            .query::<ReadOriginal>(target, None, discussion_key.clone())
            .await
            .unwrap()
            .output,
        Some(discussion.clone())
    );
    let target_key = discussion_key
        .replacen(ORIGINAL, CURRENT, 1)
        .replace(&hash, &account.simple().to_string());
    assert_eq!(
        runtime
            .client
            .query::<ReadOriginal>(target, None, target_key)
            .await
            .unwrap()
            .output,
        Some(discussion)
    );
    assert_eq!(
        runtime
            .client
            .query::<super::super::Get>(target, None, account)
            .await
            .unwrap()
            .output
            .version,
        7
    );
    runtime.shutdown().await.unwrap();
}

#[test]
fn retained_watch_owner_hash_stays_distinct_from_account_lifecycle_hash() {
    let identity = IdentityKey {
        issuer: "https://first.example".into(),
        subject: "first-subject".into(),
    };
    let mut expected = blake3::Hasher::new_derive_key("crab repository notification account v1");
    expected.update(identity.issuer.as_bytes());
    expected.update(b"\0");
    expected.update(identity.subject.as_bytes());
    assert_eq!(
        old_hash(&identity).unwrap(),
        expected.finalize().to_hex().to_string()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn changed_or_deleted_source_behind_copy_cursor_cannot_complete_verification() {
    for changed in [
        None,
        Some(
            json!({"preference":{"mode":"muted","version":8},"issues_after":null,"pulls_after":null}),
        ),
    ] {
        let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
        let target = Address::Repository(Uuid::now_v7());
        runtime.client.initialize(target).await.unwrap();
        let identity = IdentityKey {
            issuer: "https://first.example".into(),
            subject: "first-subject".into(),
        };
        let operator = Uuid::now_v7();
        let key = format!(
            "{}{}",
            Kind::Preferences.prefix(),
            old_hash(&identity).unwrap()
        );
        runtime.client.command::<SeedRetained>(target, mutation_identity().unwrap(), Raw { reset: true, records: vec![(key.clone(), json!({"preference":{"mode":"muted","version":7},"issues_after":null,"pulls_after":null}))] }).await.unwrap();
        let mapping = Mapping {
            key: key.clone(),
            accounts: vec![AccountMapping {
                identity,
                account: operator,
            }],
            actor: None,
        };
        let mut state = step(&runtime.client, target, operator, &empty(), vec![mapping]).await;
        runtime
            .client
            .command::<SeedRetained>(
                target,
                mutation_identity().unwrap(),
                Raw {
                    reset: false,
                    records: vec![(key, changed.unwrap_or(Value::Null))],
                },
            )
            .await
            .unwrap();
        let mut refused = false;
        while !state.complete {
            let query = state.query.clone().unwrap();
            let page = runtime
                .client
                .query::<Inspect>(target, None, query.clone())
                .await
                .unwrap()
                .output;
            let result = runtime
                .client
                .command::<Prepare>(
                    target,
                    mutation_identity().unwrap(),
                    Input {
                        source: "1".repeat(64),
                        actor: operator,
                        reason: "Preserve retained watch choices".into(),
                        writers_drained: true,
                        expected_revision: state.revision,
                        expected: page.digest,
                        query,
                        mappings: Vec::new(),
                    },
                )
                .await;
            match result {
                Ok(value) => match value.output {
                    Outcome::Applied(next) => state = next,
                    Outcome::Conflict => {
                        refused = true;
                        break;
                    }
                },
                Err(Error::Invalid(_)) => {
                    refused = true;
                    break;
                }
                Err(error) => panic!("Unexpected preparation failure: {error}"),
            }
        }
        assert!(refused);
        assert!(
            !runtime
                .client
                .query::<GetState>(target, None, ())
                .await
                .unwrap()
                .output
                .complete
        );
        runtime.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn retained_pending_notice_keeps_its_identity_and_restarts_only_uuid_paging() {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let target = Address::Repository(Uuid::now_v7());
    runtime.client.initialize(target).await.unwrap();
    let operator = Uuid::now_v7();
    let recipient = Uuid::now_v7();
    let id = Uuid::now_v7();
    let at = 100_u64;
    let identity = IdentityKey {
        issuer: "https://original.example".into(),
        subject: "reviewer".into(),
    };
    let actor = RepositoryActor {
        authority: ActorAuthority::Account { account: operator },
        attribution: RepositoryAuthor {
            issuer: "https://original.example".into(),
            subject: "sender".into(),
            name: "Sender".into(),
        },
    };
    let key = format!(
        "{}{:016x}/{:032x}",
        Kind::MentionOutbox.prefix(),
        !at,
        !id.as_u128()
    );
    let original = json!({
        "id":id,"target":{"kind":"issue","number":1},"version":4,"actor":actor.attribution,
        "created_at_ms":at,"previous":[],"current":[],"reviewers":[identity],"assignees":[],
        "watch":{"before":vec![8_u8;32]},"follow":null,"transfer_origin":null,
    });
    runtime
        .client
        .command::<SeedRetained>(
            target,
            mutation_identity().unwrap(),
            Raw {
                reset: true,
                records: vec![(key.clone(), original.clone())],
            },
        )
        .await
        .unwrap();
    let mut state = empty();
    while !state.complete {
        let mapping = if state
            .query
            .as_ref()
            .is_some_and(|query| query.kind == Kind::MentionOutbox)
        {
            vec![Mapping {
                key: key.clone(),
                accounts: vec![AccountMapping {
                    identity: identity.clone(),
                    account: recipient,
                }],
                actor: Some(actor.clone()),
            }]
        } else {
            Vec::new()
        };
        state = step(&runtime.client, target, operator, &state, mapping).await;
    }
    let pending = runtime
        .client
        .query::<mentions::Pending>(target, None, ())
        .await
        .unwrap()
        .output;
    let [event] = pending.discussions.as_slice() else {
        panic!("One retained pending notice must resume")
    };
    assert_eq!(
        (
            event.id,
            event.created_at_ms,
            event.version,
            event.authority,
            event.reviewers.as_slice(),
            event.watch
        ),
        (
            id,
            at,
            4,
            actor.authority,
            [recipient].as_slice(),
            Some(mentions::Watch::default())
        )
    );
    assert_eq!(
        runtime
            .client
            .query::<ReadOriginal>(target, None, key)
            .await
            .unwrap()
            .output,
        Some(original)
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn retained_follows_and_pending_markers_must_reference_each_other_before_certification() {
    for mode in [
        "marker_only",
        "outbox_only",
        "different_cutoff",
        "different_target",
        "matching",
    ] {
        let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
        let target = Address::Repository(Uuid::now_v7());
        runtime.client.initialize(target).await.unwrap();
        let account = Uuid::now_v7();
        let id = Uuid::now_v7();
        let activity = 5_u64;
        let actor = RepositoryActor {
            authority: ActorAuthority::Account { account },
            attribution: RepositoryAuthor {
                issuer: "https://original.example".into(),
                subject: "sender".into(),
                name: "Sender".into(),
            },
        };
        let outbox = format!(
            "{}{:016x}/{:032x}",
            Kind::FollowOutbox.prefix(),
            !activity,
            !id.as_u128()
        );
        let marker = format!(
            "{}issue/0000000000000001/pending-follows/{:016x}/{:032x}",
            Kind::Discussions.prefix(),
            !activity,
            !id.as_u128()
        );
        let event = json!({"id":id,"target":{"kind":"issue","number":if mode=="different_target" {2} else {1}},"version":activity,"actor":actor.attribution,"created_at_ms":100,"previous":[],"current":[],"reviewers":[],"assignees":[],"watch":null,"follow":{"activity":activity,"event":id},"transfer_origin":null});
        let mut records = Vec::new();
        if mode != "outbox_only" {
            records.push((
                marker.clone(),
                json!(if mode == "different_cutoff" {
                    activity + 1
                } else {
                    activity
                }),
            ));
        }
        if mode != "marker_only" {
            records.push((outbox.clone(), event));
        }
        runtime
            .client
            .command::<SeedRetained>(
                target,
                mutation_identity().unwrap(),
                Raw {
                    reset: true,
                    records,
                },
            )
            .await
            .unwrap();
        let mut state = empty();
        let mut refused = false;
        while !state.complete {
            let query = state.query.clone().unwrap_or(Query {
                kind: Kind::Preferences,
                after: None,
            });
            let page = runtime
                .client
                .query::<Inspect>(target, None, query.clone())
                .await
                .unwrap()
                .output;
            let mappings = page
                .entries
                .iter()
                .filter(|entry| entry.key == outbox)
                .map(|entry| Mapping {
                    key: entry.key.clone(),
                    accounts: Vec::new(),
                    actor: Some(actor.clone()),
                })
                .collect();
            let result = runtime
                .client
                .command::<Prepare>(
                    target,
                    mutation_identity().unwrap(),
                    Input {
                        source: "1".repeat(64),
                        actor: account,
                        reason: "Verify retained follow pairing".into(),
                        writers_drained: true,
                        expected_revision: state.revision,
                        expected: page.digest,
                        query,
                        mappings,
                    },
                )
                .await;
            match result {
                Ok(result) => match result.output {
                    Outcome::Applied(next) => state = next,
                    Outcome::Conflict => {
                        refused = true;
                        break;
                    }
                },
                Err(Error::Invalid(_)) => {
                    refused = true;
                    break;
                }
                Err(error) => panic!("Unexpected retained preparation error: {error}"),
            }
        }
        assert_eq!(
            (state.complete, refused),
            (mode == "matching", mode != "matching"),
            "{mode}"
        );
        runtime.shutdown().await.unwrap();
    }
}
