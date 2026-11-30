use super::*;
use crate::{
    app::mutation_identity,
    cells::{
        Address,
        application::{Mutation, MutationResult, Read},
        runtime,
    },
};

#[derive(Deserialize, Serialize)]
pub(crate) enum Edit {
    Unprepare {
        identity: crate::cells::directory::IdentityKey,
        duplicate: bool,
    },
    ViewedVersion {
        identity: crate::cells::directory::IdentityKey,
        version: u64,
    },
    Create {
        actor: RepositoryActor,
        body: String,
        abort: bool,
    },
    Update {
        actor: RepositoryActor,
        body: String,
    },
    Locate {
        address: ActorAddress,
        location: String,
    },
}

pub(crate) struct EditFixture;
impl Mutation for EditFixture {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 66_600;
    type Input = Edit;
    type Output = bool;
    fn execute(context: &mut Transaction<'_>, input: Edit) -> Result<MutationResult<bool>> {
        let address = ActorAddress::Resource {
            target: Target::Issue { number: 1 },
        };
        match input {
            Edit::ViewedVersion { identity, version } => {
                let mut hash = blake3::Hasher::new_derive_key("crab pull viewed files account v1");
                for part in [&identity.issuer, &identity.subject] {
                    hash.update(&(part.len() as u64).to_be_bytes());
                    hash.update(part.as_bytes());
                }
                context.put_document(
                    &format!(
                        "collaboration/v1/pulls/{:016x}/viewed/{}",
                        1,
                        hash.finalize()
                    ),
                    &serde_json::json!({"version":version,"files":{"a".repeat(64):"b".repeat(64)}}),
                )?;
            }
            Edit::Unprepare {
                identity,
                duplicate,
            } => {
                identity.validate()?;
                context.query("INSERT INTO repository_pull_review_decisions(pull_number,author_issuer,author_subject,review_number,author_name,state,commit_oid) SELECT pull_number,author_issuer,author_subject,number,author_name,state,commit_oid FROM repository_pull_reviews WHERE pull_number=1 AND number=1",&[])?;
                context.query("DELETE FROM repository_pull_actor_decisions", &[])?;
                context.query("DELETE FROM repository_actor_authorities", &[])?;
                context.delete_document("repository/actors/v1/preparation")?;
                for identity in std::iter::once(identity.clone()).chain(duplicate.then(|| {
                    crate::cells::directory::IdentityKey {
                        issuer: identity.issuer.clone(),
                        subject: "second-approved-login".into(),
                    }
                })) {
                    let mut hash =
                        blake3::Hasher::new_derive_key("crab pull viewed files account v1");
                    for part in [&identity.issuer, &identity.subject] {
                        hash.update(&(part.len() as u64).to_be_bytes());
                        hash.update(part.as_bytes());
                    }
                    context.put_document(
                        &format!(
                            "collaboration/v1/pulls/{:016x}/viewed/{}",
                            1,
                            hash.finalize()
                        ),
                        &serde_json::json!({"version":7,"files":{"a".repeat(64):"b".repeat(64)}}),
                    )?;
                }
            }
            Edit::Create { actor, body, abort } => {
                context.query("INSERT INTO repository_issues(number,author_issuer,author_subject,author_name,title,body,state,version,created_at_ms,updated_at_ms) VALUES (1,?,?,?,'Native owner fixture',?,0,1,0,0)",&[SqlValue::Text(actor.attribution.issuer.clone()),SqlValue::Text(actor.attribution.subject.clone()),SqlValue::Text(actor.attribution.name.clone()),SqlValue::Text(body)])?;
                bind(context, &address, &actor)?;
                if abort {
                    return Err(Error::Invalid(
                        "Abort native domain and binding transaction",
                    ));
                }
            }
            Edit::Update { actor, body } => {
                let rows=context.query("SELECT author_issuer,author_subject,author_name FROM repository_issues WHERE number=1",&[])?;
                let row = rows
                    .rows
                    .first()
                    .ok_or(Error::Invalid("Native owner fixture is missing"))?;
                let attribution = RepositoryAuthor {
                    issuer: super::super::result_text(row, 0)?,
                    subject: super::super::result_text(row, 1)?,
                    name: super::super::result_text(row, 2)?,
                };
                if load(context, &address, &attribution)?.authority != actor.authority {
                    return Ok(MutationResult::Rejected(false));
                }
                context.query(
                    "UPDATE repository_issues SET body=? WHERE number=1",
                    &[SqlValue::Text(body)],
                )?;
            }
            Edit::Locate { address, location } => {
                bind_location(context, &address, &location)?;
                context.put_document(
                    &location,
                    &serde_json::json!({"version":7,"files":{},"extra":0}),
                )?;
            }
        }
        Ok(MutationResult::Success(true))
    }
}

pub(in crate::cells::repository) struct ReadFixture;
impl Read for ReadFixture {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 66_600;
    type Input = Option<ActorAddress>;
    type Output = Option<String>;
    fn execute(context: &mut Transaction<'_>, address: Self::Input) -> Result<Self::Output> {
        if let Some(address) = address {
            return load_location(context, &address);
        }
        let rows = context.query("SELECT body FROM repository_issues WHERE number=1", &[])?;
        rows.rows
            .first()
            .map(|row| super::super::result_text(row, 0))
            .transpose()
    }
}

fn actor(account: Uuid, subject: &str) -> RepositoryActor {
    RepositoryActor {
        authority: ActorAuthority::Account { account },
        attribution: RepositoryAuthor {
            issuer: "https://identity.test".into(),
            subject: subject.into(),
            name: "Recorded actor".into(),
        },
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn native_owner_equality_follows_the_account_and_denies_colliding_provenance() {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let target = Address::Repository(Uuid::now_v7());
    runtime.client.initialize(target).await.unwrap();
    let account = Uuid::now_v7();
    runtime
        .client
        .command::<EditFixture>(
            target,
            mutation_identity().unwrap(),
            Edit::Create {
                actor: actor(account, "original-login"),
                body: "Original body".into(),
                abort: false,
            },
        )
        .await
        .unwrap();
    assert!(
        runtime
            .client
            .command::<EditFixture>(
                target,
                mutation_identity().unwrap(),
                Edit::Update {
                    actor: actor(account, "another-approved-login"),
                    body: "Same account visible edit".into()
                }
            )
            .await
            .unwrap()
            .output
    );
    assert!(
        !runtime
            .client
            .command::<EditFixture>(
                target,
                mutation_identity().unwrap(),
                Edit::Update {
                    actor: actor(Uuid::now_v7(), "original-login"),
                    body: "Must not replace".into()
                }
            )
            .await
            .unwrap()
            .output
    );
    assert_eq!(
        runtime
            .client
            .query::<ReadFixture>(target, None, None)
            .await
            .unwrap()
            .output
            .as_deref(),
        Some("Same account visible edit")
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn native_domain_failure_rolls_back_its_authority_binding_and_resource() {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let target = Address::Repository(Uuid::now_v7());
    runtime.client.initialize(target).await.unwrap();
    let account = Uuid::now_v7();
    assert!(
        runtime
            .client
            .command::<EditFixture>(
                target,
                mutation_identity().unwrap(),
                Edit::Create {
                    actor: actor(account, "alice"),
                    body: "Uncommitted body".into(),
                    abort: true
                }
            )
            .await
            .is_err()
    );
    assert!(
        runtime
            .client
            .query::<ReadFixture>(target, None, None)
            .await
            .unwrap()
            .output
            .is_none()
    );
    assert!(
        runtime
            .client
            .command::<EditFixture>(
                target,
                mutation_identity().unwrap(),
                Edit::Create {
                    actor: actor(Uuid::now_v7(), "different-account"),
                    body: "Committed replacement after rollback".into(),
                    abort: false
                }
            )
            .await
            .unwrap()
            .output
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn canonical_private_location_preserves_opaque_source_and_has_one_owner() {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let target = Address::Repository(Uuid::now_v7());
    runtime.client.initialize(target).await.unwrap();
    let owner = ActorAuthority::Account {
        account: Uuid::now_v7(),
    };
    let address = ActorAddress::PrivateOwner {
        family: PrivateFamily::Viewed,
        scope: PrivateScope::Pull { pull: 1 },
        owner,
    };
    let old_location = format!(
        "collaboration/v1/pulls/{:016x}/viewed/{}",
        1,
        "a".repeat(64)
    );
    assert!(
        runtime
            .client
            .command::<EditFixture>(
                target,
                mutation_identity().unwrap(),
                Edit::Locate {
                    address: address.clone(),
                    location: old_location.clone()
                }
            )
            .await
            .unwrap()
            .output
    );
    assert_eq!(
        runtime
            .client
            .query::<ReadFixture>(target, None, Some(address.clone()))
            .await
            .unwrap()
            .output
            .as_deref(),
        Some(old_location.as_str())
    );
    let another = ActorAddress::PrivateOwner {
        family: PrivateFamily::Viewed,
        scope: PrivateScope::Pull { pull: 1 },
        owner: ActorAuthority::Account {
            account: Uuid::now_v7(),
        },
    };
    assert!(
        runtime
            .client
            .command::<EditFixture>(
                target,
                mutation_identity().unwrap(),
                Edit::Locate {
                    address: another,
                    location: old_location
                }
            )
            .await
            .is_err()
    );
    let outside = format!(
        "collaboration/v1/pulls/{:016x}/viewed/{}",
        2,
        "b".repeat(64)
    );
    assert!(
        runtime
            .client
            .command::<EditFixture>(
                target,
                mutation_identity().unwrap(),
                Edit::Locate {
                    address,
                    location: outside
                }
            )
            .await
            .is_err()
    );
    runtime.shutdown().await.unwrap();
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
enum RetainedCell {
    Null,
    Integer(i64),
    Real(u64),
    Text(String),
    Blob(Vec<u8>),
}
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct RetainedSnapshot {
    sql: Vec<(String, Vec<Vec<RetainedCell>>)>,
    documents: Vec<(String, String)>,
}
pub(crate) struct InspectRetained;
impl Read for InspectRetained {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 66_620;
    type Input = ();
    type Output = RetainedSnapshot;
    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<Self::Output> {
        let mut sql = Vec::new();
        for table in [
            "repository_issues",
            "repository_issue_comments",
            "repository_pulls",
            "repository_pull_reviews",
            "repository_pull_review_decisions",
            "repository_issue_submissions",
            "repository_comment_submissions",
            "repository_pull_submissions",
            "repository_pull_review_submissions",
        ] {
            let rows = context
                .query(&format!("SELECT * FROM {table} ORDER BY 1,2 LIMIT 16"), &[])?
                .rows
                .into_iter()
                .map(|row| {
                    row.into_iter()
                        .map(|value| match value {
                            SqlValue::Null => RetainedCell::Null,
                            SqlValue::Integer(v) => RetainedCell::Integer(v),
                            SqlValue::Real(v) => RetainedCell::Real(v.to_bits()),
                            SqlValue::Text(v) => RetainedCell::Text(v),
                            SqlValue::Blob(v) => RetainedCell::Blob(v),
                        })
                        .collect()
                })
                .collect();
            sql.push((table.to_owned(), rows));
        }
        let mut documents = Vec::new();
        for prefix in [
            "collaboration/v1/activity/events/",
            "collaboration/v1/pulls/0000000000000001/viewed/",
        ] {
            for (key, _) in context.documents::<serde_json::Value>(prefix, None, 16)? {
                let bytes = context
                    .raw_document(&key)?
                    .ok_or(Error::SchemaUnavailable)?;
                documents.push((key, bytes));
            }
        }
        Ok(RetainedSnapshot { sql, documents })
    }
}
