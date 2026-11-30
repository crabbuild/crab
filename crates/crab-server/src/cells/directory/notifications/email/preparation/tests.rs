use super::*;
use crate::{
    app::mutation_identity,
    cells::{
        Address,
        directory::{IdentityKey, RegisterAccounts},
        runtime,
    },
};
use serde_json::json;

#[derive(Deserialize, Serialize)]
pub(crate) struct Raw {
    pub account: Uuid,
    pub preference: Value,
    pub job: Option<Job>,
}
pub(crate) struct SeedRetained;
impl Mutation for SeedRetained {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 65_521;
    type Input = Raw;
    type Output = ();
    fn execute(context: &mut Transaction<'_>, input: Raw) -> Result<MutationResult<()>> {
        context.delete_document(KEY)?;
        context.delete_document(&consent_key(input.account))?;
        context.delete_document(&proof_key(input.account))?;
        if input.preference.is_null() {
            context.delete_document(&preference_key(input.account))?;
        } else {
            context.put_document(&preference_key(input.account), &input.preference)?;
        }
        if let Some(job) = input.job {
            store_job(context, &job)?;
        }
        Ok(MutationResult::Success(()))
    }
}
pub(crate) struct ReadOriginal;
impl Read for ReadOriginal {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 65_521;
    type Input = String;
    type Output = Option<Value>;
    fn execute(context: &mut Transaction<'_>, key: String) -> Result<Self::Output> {
        context.document(&key)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn consent_preparation_keeps_enabled_preference_and_pending_mail_identity_intact() {
    let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let target = Address::Directory;
    runtime.client.initialize(target).await.unwrap();
    let identity = IdentityKey {
        issuer: "https://first.example".into(),
        subject: "first-subject".into(),
    };
    let account = runtime
        .client
        .command::<RegisterAccounts>(target, mutation_identity().unwrap(), vec![identity.clone()])
        .await
        .unwrap()
        .output[0];
    let now = crate::cells::unix_now_ms().unwrap() as u64;
    let job = Job {
        id: JobId {
            actor: account,
            notice: Uuid::now_v7(),
        },
        repository: Uuid::now_v7(),
        transfer: None,
        invitation: None,
        issue_transfer: None,
        preference_version: 4,
        expires: now + HORIZON_MS,
        due: now,
        attempt: 0,
    };
    let original = json!({"address":"private@example.test","enabled":true,"version":4});
    runtime
        .client
        .command::<SeedRetained>(
            target,
            mutation_identity().unwrap(),
            Raw {
                account,
                preference: original.clone(),
                job: Some(job.clone()),
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        runtime
            .client
            .command::<ClaimMail>(target, mutation_identity().unwrap(), ())
            .await,
        Err(Error::SchemaUnavailable)
    ));
    let consent = Consent {
        client: "2".repeat(64),
        identity,
    };
    let mut current = empty();
    for _ in 0..2 {
        let query = Query {
            after: current.after,
        };
        let page = runtime
            .client
            .query::<Inspect>(target, None, query.clone())
            .await
            .unwrap()
            .output;
        let input = Input {
            source: "1".repeat(64),
            client: Some(consent.client.clone()),
            actor: account,
            reason: "Retain original verified email consent".into(),
            writers_drained: true,
            expected_revision: current.revision,
            expected: page.digest,
            query,
            mappings: vec![Mapping {
                account,
                consent: Some(consent.clone()),
            }],
        };
        let Outcome::Applied(next) = runtime
            .client
            .command::<Prepare>(target, mutation_identity().unwrap(), input.clone())
            .await
            .unwrap()
            .output
        else {
            panic!("Reviewed email consent must apply")
        };
        let Outcome::Applied(replay) = runtime
            .client
            .command::<Prepare>(target, mutation_identity().unwrap(), input)
            .await
            .unwrap()
            .output
        else {
            panic!("Exact preparation replay must recover")
        };
        assert_eq!(replay, next);
        current = next;
    }
    assert!(current.complete);
    assert_eq!(
        runtime
            .client
            .query::<ReadOriginal>(target, None, preference_key(account))
            .await
            .unwrap()
            .output,
        Some(original)
    );
    assert_eq!(
        runtime
            .client
            .query::<GetConsent>(target, None, account)
            .await
            .unwrap()
            .output,
        Some(consent)
    );
    let resumed = runtime
        .client
        .command::<ClaimMail>(target, mutation_identity().unwrap(), ())
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(
        (
            resumed.id.actor,
            resumed.id.notice,
            resumed.preference_version,
            resumed.attempt
        ),
        (job.id.actor, job.id.notice, job.preference_version, 1)
    );
    runtime.shutdown().await.unwrap();
}

fn inventory_job(actor: Uuid, notice: u128) -> Job {
    Job {
        id: JobId {
            actor,
            notice: Uuid::from_u128(notice),
        },
        repository: Uuid::from_u128(100),
        transfer: None,
        invitation: None,
        issue_transfer: None,
        preference_version: 2,
        expires: u64::MAX,
        due: 1,
        attempt: 0,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn orphaned_job_owner_refuses_certification_without_mutating_the_job() {
    let runtime =
        crate::cells::runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let target = Address::Directory;
    runtime.client.initialize(target).await.unwrap();
    let account = Uuid::from_u128(1);
    let job = inventory_job(account, 1);
    runtime
        .client
        .command::<SeedRetained>(
            target,
            mutation_identity().unwrap(),
            Raw {
                account: account,
                preference: Value::Null,
                job: Some(job.clone()),
            },
        )
        .await
        .unwrap();
    let before = runtime
        .client
        .query::<ReadOriginal>(target, None, job.id.key())
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(
        runtime
            .client
            .query::<Inspect>(target, None, Query::default())
            .await
            .is_err()
    );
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
            .command::<ClaimMail>(target, mutation_identity().unwrap(), ())
            .await,
        Err(Error::SchemaUnavailable)
    ));
    assert_eq!(
        runtime
            .client
            .query::<ReadOriginal>(target, None, job.id.key())
            .await
            .unwrap()
            .output,
        Some(before)
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn job_owner_pagination_seeks_past_large_queues_and_changes_the_frame_witness() {
    let runtime =
        crate::cells::runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let target = Address::Directory;
    runtime.client.initialize(target).await.unwrap();
    let preference = json!({"address":null,"enabled":false,"version":0});
    for owner in 1..=FRAME as u128 + 1 {
        let account = Uuid::from_u128(owner);
        let job = (owner != 1).then(|| inventory_job(account, 1));
        runtime
            .client
            .command::<SeedRetained>(
                target,
                mutation_identity().unwrap(),
                Raw {
                    account: account,
                    preference: preference.clone(),
                    job: job,
                },
            )
            .await
            .unwrap();
    }
    let before = runtime
        .client
        .query::<Inspect>(target, None, Query::default())
        .await
        .unwrap()
        .output;
    for notice in 1..=FRAME as u128 + 2 {
        let account = Uuid::from_u128(1);
        let job = Some(inventory_job(account, notice));
        runtime
            .client
            .command::<SeedRetained>(
                target,
                mutation_identity().unwrap(),
                Raw {
                    account: account,
                    preference: preference.clone(),
                    job: job,
                },
            )
            .await
            .unwrap();
    }
    let first = runtime
        .client
        .query::<Inspect>(target, None, Query::default())
        .await
        .unwrap()
        .output;
    assert_eq!(
        first
            .entries
            .iter()
            .map(|entry| entry.account)
            .collect::<Vec<_>>(),
        (1..=FRAME as u128).map(Uuid::from_u128).collect::<Vec<_>>()
    );
    assert_ne!(first.digest, before.digest);
    let cursor = first.next.unwrap();
    assert_eq!(cursor, Uuid::from_u128(FRAME as u128));
    let last = runtime
        .client
        .query::<Inspect>(
            target,
            None,
            Query {
                after: Some(cursor),
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(
        last.entries
            .iter()
            .map(|entry| entry.account)
            .collect::<Vec<_>>(),
        vec![Uuid::from_u128(FRAME as u128 + 1)]
    );
    assert!(last.next.is_none());
    runtime.shutdown().await.unwrap();
}

#[derive(Deserialize, Serialize)]
pub(crate) struct PriorPreparation {
    state: State,
    input: Input,
}
pub(crate) struct SeedPriorPreparation;
impl Mutation for SeedPriorPreparation {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 65_522;
    type Input = PriorPreparation;
    type Output = ();
    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<MutationResult<()>> {
        context.delete_document(KEY)?;
        context.put_document("notifications/v2/email/preparation", &input.state)?;
        context.put_document(
            &format!(
                "notifications/v2/email/preparation-receipts/{:016x}",
                input.input.expected_revision
            ),
            &Receipt {
                digest: blake3::hash(&serde_json::to_vec(&input.input)?)
                    .to_hex()
                    .to_string(),
                state: input.state,
            },
        )?;
        Ok(MutationResult::Success(()))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn prior_complete_certificate_and_revision_receipt_cannot_admit_or_replay_as_current() {
    let runtime =
        crate::cells::runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let target = Address::Directory;
    runtime.client.initialize(target).await.unwrap();
    let page = runtime
        .client
        .query::<Inspect>(target, None, Query::default())
        .await
        .unwrap()
        .output;
    let input = Input {
        source: "1".repeat(64),
        client: None,
        actor: Uuid::from_u128(1),
        reason: "Reinspect prior email certification".into(),
        writers_drained: true,
        expected_revision: 0,
        expected: page.digest,
        query: page.query,
        mappings: vec![],
    };
    let prior = State {
        source: Some(input.source.clone()),
        client: None,
        revision: 2,
        fresh: false,
        complete: true,
        verifying: true,
        after: None,
        captured: seed(&input.source),
        verified: seed(&input.source),
    };
    runtime
        .client
        .command::<SeedPriorPreparation>(
            target,
            mutation_identity().unwrap(),
            PriorPreparation {
                state: prior.clone(),
                input: input.clone(),
            },
        )
        .await
        .unwrap();
    let old_receipt = "notifications/v2/email/preparation-receipts/0000000000000000".to_owned();
    let bytes = runtime
        .client
        .query::<ReadOriginal>(target, None, old_receipt.clone())
        .await
        .unwrap()
        .output;
    assert_eq!(
        runtime
            .client
            .query::<GetState>(target, None, ())
            .await
            .unwrap()
            .output,
        empty()
    );
    assert!(matches!(
        runtime
            .client
            .command::<ClaimMail>(target, mutation_identity().unwrap(), ())
            .await,
        Err(Error::SchemaUnavailable)
    ));
    let Outcome::Applied(current) = runtime
        .client
        .command::<Prepare>(target, mutation_identity().unwrap(), input.clone())
        .await
        .unwrap()
        .output
    else {
        panic!("new capture refused")
    };
    assert_eq!(current.revision, 1);
    assert!(current.verifying && !current.complete);
    let Outcome::Applied(replay) = runtime
        .client
        .command::<Prepare>(target, mutation_identity().unwrap(), input)
        .await
        .unwrap()
        .output
    else {
        panic!("current receipt retry refused")
    };
    assert_eq!(current, replay);
    assert_eq!(
        runtime
            .client
            .query::<ReadOriginal>(target, None, old_receipt)
            .await
            .unwrap()
            .output,
        bytes
    );
    assert_eq!(
        runtime
            .client
            .query::<ReadOriginal>(target, None, "notifications/v2/email/preparation".into())
            .await
            .unwrap()
            .output,
        Some(serde_json::to_value(prior).unwrap())
    );
    runtime.shutdown().await.unwrap();
}
