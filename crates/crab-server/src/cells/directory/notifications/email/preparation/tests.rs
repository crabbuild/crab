use super::*;
use crate::{app::mutation_identity, cells::Address, tests::http::Harness};
use serde_json::json;

#[derive(Deserialize, Serialize)]
pub(crate) struct Raw {
    pub reset: bool,
    pub account: Uuid,
    pub preference: Option<Value>,
    pub legacy: Option<LegacyConsent>,
    pub job: Option<Job>,
}
pub(crate) struct SeedRetained;
impl Mutation for SeedRetained {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 65_521;
    type Input = Raw;
    type Output = ();
    fn execute(context: &mut Transaction<'_>, input: Raw) -> Result<MutationResult<()>> {
        if input.reset {
            context.delete_document(KEY)?;
            context.delete_document(&consent_key(input.account))?;
            context.delete_document(&proof_key(input.account))?;
        }
        if let Some(value) = input.preference {
            context.put_document(&preference_key(input.account), &value)?;
        } else {
            context.delete_document(&preference_key(input.account))?;
        }
        let key = format!("{LEGACY}{}", input.account);
        if let Some(value) = input.legacy {
            context.put_document(&key, &value)?;
        } else {
            context.delete_document(&key)?;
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
    type Output = Option<String>;
    fn execute(context: &mut Transaction<'_>, key: String) -> Result<Self::Output> {
        context.raw_document(&key)
    }
}

async fn original(h: &Harness) -> (Consent, LegacyConsent) {
    use crate::cells::directory::identities::{LookupIdentity, preparation::Status};
    let cells = h.server.cells().unwrap();
    let auth = h.server.auth.as_ref().unwrap();
    let identity = auth.original_identity("bob-id").await.unwrap();
    let binding = cells
        .query::<LookupIdentity>(Address::Directory, None, identity.clone())
        .await
        .unwrap()
        .output
        .unwrap();
    let progress = cells
        .query::<Status>(Address::Directory, None, ())
        .await
        .unwrap()
        .output
        .unwrap();
    let account = auth.account_state(binding.account).await.unwrap();
    let provisioning = auth.provisioning_state(&identity).await.unwrap();
    let old = LegacyConsent {
        client: client_fingerprint(&progress.client).unwrap(),
        identity: identity.identity,
    };
    let consent = Consent::original(
        &progress,
        binding,
        account.revision,
        provisioning.revision(),
    )
    .unwrap();
    (consent, old)
}
async fn raw(h: &Harness, key: String) -> Option<String> {
    h.server
        .cells()
        .unwrap()
        .query::<ReadOriginal>(Address::Directory, None, key)
        .await
        .unwrap()
        .output
}

#[tokio::test(flavor = "multi_thread")]
async fn reviewed_original_conversion_preserves_exact_legacy_bytes_and_queued_mail() {
    let h = Harness::new(false).await;
    let (consent, legacy) = original(&h).await;
    let account = consent.binding.account;
    let actor = h.account_id("alice-id").await;
    let now = u64::try_from(crate::cells::unix_now_ms().unwrap()).unwrap();
    let job = Job {
        id: JobId {
            actor: account,
            notice: Uuid::now_v7(),
        },
        repository: h.server.repositories.values()[0].id,
        transfer: None,
        invitation: None,
        issue_transfer: None,
        preference_version: 4,
        expires: now + HORIZON_MS,
        due: now,
        attempt: 0,
    };
    let cells = h.server.cells().unwrap();
    cells
        .command::<SeedRetained>(
            Address::Directory,
            mutation_identity().unwrap(),
            Raw {
                reset: true,
                account,
                preference: Some(
                    json!({"address":"private@example.test","enabled":true,"version":4}),
                ),
                legacy: Some(legacy),
                job: Some(job.clone()),
            },
        )
        .await
        .unwrap();
    let keys = [
        preference_key(account),
        format!("{LEGACY}{account}"),
        job.id.key(),
    ];
    let mut before = Vec::new();
    for key in &keys {
        before.push(raw(&h, key.clone()).await.unwrap());
    }
    assert!(matches!(
        cells
            .command::<ClaimMail>(Address::Directory, mutation_identity().unwrap(), ())
            .await,
        Err(Error::SchemaUnavailable)
    ));
    let mut state = empty();
    for _ in 0..2 {
        let query = Query { after: state.after };
        let page = cells
            .query::<Inspect>(Address::Directory, None, query.clone())
            .await
            .unwrap()
            .output;
        let input = Input {
            source: crate::server::identity_preparation::resources::source(&h.server).unwrap(),
            client: Some(
                client_fingerprint(h.server.auth.as_ref().unwrap().original_client()).unwrap(),
            ),
            actor,
            reason: "Preserve exact original email consent".into(),
            writers_drained: true,
            expected_revision: state.revision,
            expected: page.digest,
            query,
            mappings: vec![Mapping {
                account,
                consent: Some(consent.clone()),
            }],
        };
        let Outcome::Applied(next) = cells
            .command::<Prepare>(
                Address::Directory,
                mutation_identity().unwrap(),
                input.clone(),
            )
            .await
            .unwrap()
            .output
        else {
            panic!("reviewed consent did not apply")
        };
        let Outcome::Applied(replay) = cells
            .command::<Prepare>(Address::Directory, mutation_identity().unwrap(), input)
            .await
            .unwrap()
            .output
        else {
            panic!("checkpoint retry failed")
        };
        assert_eq!(next, replay);
        state = next;
    }
    assert!(state.complete);
    for (key, expected) in keys.into_iter().zip(before) {
        assert_eq!(raw(&h, key).await.as_ref(), Some(&expected));
    }
    assert_eq!(
        cells
            .query::<GetConsent>(Address::Directory, None, account)
            .await
            .unwrap()
            .output,
        Some(consent)
    );
    let claimed = cells
        .command::<ClaimMail>(Address::Directory, mutation_identity().unwrap(), ())
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(claimed.id.provider_key(), job.id.provider_key());
    assert_eq!(
        cells
            .query::<MailDestination>(
                Address::Directory,
                None,
                MailAttempt {
                    id: claimed.id,
                    attempt: claimed.attempt
                }
            )
            .await
            .unwrap()
            .output,
        Some("private@example.test".into())
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retained_companion_without_preference_cannot_escape_the_full_source_inventory() {
    let h = Harness::new(false).await;
    let (consent, legacy) = original(&h).await;
    let cells = h.server.cells().unwrap();
    cells
        .command::<SeedRetained>(
            Address::Directory,
            mutation_identity().unwrap(),
            Raw {
                reset: true,
                account: consent.binding.account,
                preference: None,
                legacy: Some(legacy),
                job: None,
            },
        )
        .await
        .unwrap();
    assert!(
        cells
            .query::<Inspect>(Address::Directory, None, Query::default())
            .await
            .is_err()
    );
    assert!(
        !cells
            .query::<GetState>(Address::Directory, None, ())
            .await
            .unwrap()
            .output
            .complete
    );
    assert!(
        raw(&h, format!("{LEGACY}{}", consent.binding.account))
            .await
            .is_some()
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_legacy_companion_blocks_verification_until_exact_source_is_restored() {
    let h = Harness::new(false).await;
    let (consent, legacy) = original(&h).await;
    let account = consent.binding.account;
    let actor = h.account_id("alice-id").await;
    let cells = h.server.cells().unwrap();
    let preference = json!({"address":"retained@example.test","enabled":true,"version":4});
    cells
        .command::<SeedRetained>(
            Address::Directory,
            mutation_identity().unwrap(),
            Raw {
                reset: true,
                account,
                preference: Some(preference.clone()),
                legacy: Some(legacy.clone()),
                job: None,
            },
        )
        .await
        .unwrap();
    let page = cells
        .query::<Inspect>(Address::Directory, None, Query::default())
        .await
        .unwrap()
        .output;
    let input = Input {
        source: crate::server::identity_preparation::resources::source(&h.server).unwrap(),
        client: Some(legacy.client.clone()),
        actor,
        reason: "Verify retained companion bytes".into(),
        writers_drained: true,
        expected_revision: 0,
        expected: page.digest,
        query: page.query,
        mappings: vec![Mapping {
            account,
            consent: Some(consent.clone()),
        }],
    };
    let Outcome::Applied(captured) = cells
        .command::<Prepare>(Address::Directory, mutation_identity().unwrap(), input)
        .await
        .unwrap()
        .output
    else {
        panic!("capture failed")
    };
    assert!(captured.verifying && !captured.complete);
    let current = captured;
    let original_bytes = raw(&h, format!("{LEGACY}{account}")).await.unwrap();
    let mut changed = legacy.clone();
    changed.client = "f".repeat(64);
    cells
        .command::<SeedRetained>(
            Address::Directory,
            mutation_identity().unwrap(),
            Raw {
                reset: false,
                account,
                preference: Some(preference.clone()),
                legacy: Some(changed),
                job: None,
            },
        )
        .await
        .unwrap();
    let page = cells
        .query::<Inspect>(
            Address::Directory,
            None,
            Query {
                after: current.after,
            },
        )
        .await
        .unwrap()
        .output;
    let result = cells
        .command::<Prepare>(
            Address::Directory,
            mutation_identity().unwrap(),
            Input {
                source: current.source.clone().unwrap(),
                client: current.client.clone(),
                actor,
                reason: "Verify retained companion bytes".into(),
                writers_drained: true,
                expected_revision: current.revision,
                expected: page.digest,
                query: page.query,
                mappings: vec![],
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(result, Outcome::Conflict));
    assert_eq!(
        cells
            .query::<GetState>(Address::Directory, None, ())
            .await
            .unwrap()
            .output,
        current
    );
    cells
        .command::<SeedRetained>(
            Address::Directory,
            mutation_identity().unwrap(),
            Raw {
                reset: false,
                account,
                preference: Some(preference),
                legacy: Some(legacy),
                job: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        raw(&h, format!("{LEGACY}{account}")).await.unwrap(),
        original_bytes
    );
    let page = cells
        .query::<Inspect>(
            Address::Directory,
            None,
            Query {
                after: current.after,
            },
        )
        .await
        .unwrap()
        .output;
    let Outcome::Applied(done) = cells
        .command::<Prepare>(
            Address::Directory,
            mutation_identity().unwrap(),
            Input {
                source: current.source.unwrap(),
                client: current.client,
                actor,
                reason: "Verify retained companion bytes".into(),
                writers_drained: true,
                expected_revision: current.revision,
                expected: page.digest,
                query: page.query,
                mappings: vec![],
            },
        )
        .await
        .unwrap()
        .output
    else {
        panic!("restored source did not certify")
    };
    assert!(done.complete);
    h.close().await;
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
                reset: true,
                account,
                preference: None,
                legacy: None,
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
                    reset: true,
                    account,
                    preference: Some(preference.clone()),
                    legacy: None,
                    job,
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
                    reset: false,
                    account,
                    preference: Some(preference.clone()),
                    legacy: None,
                    job,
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
        context.put_document("notifications/v3/email/preparation", &input.state)?;
        context.put_document(
            &format!(
                "notifications/v3/email/preparation-receipts/{:016x}",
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
    let old_receipt = "notifications/v3/email/preparation-receipts/0000000000000000".to_owned();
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
            .query::<ReadOriginal>(target, None, "notifications/v3/email/preparation".into())
            .await
            .unwrap()
            .output
            .map(|raw| serde_json::from_str::<State>(&raw).unwrap()),
        Some(prior)
    );
    runtime.shutdown().await.unwrap();
}
