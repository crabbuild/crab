use serde::{Deserialize, Serialize};

use crate::cells::{
    Error, Result,
    application::{Mutation, MutationResult, Read, Transaction},
};

const WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
const MAX_PUSHES: usize = 4;
pub(crate) const MAX_BRANCHES: usize = 8;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Branch {
    pub name: String,
    pub oid: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Intent {
    pub plan: String,
    pub branches: Vec<Branch>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RecordInput {
    pub actor: crate::auth::ActorAuthority,
    pub intent: Intent,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    intent: Intent,
    recorded_at: i64,
}

fn owner(actor: crate::auth::ActorAuthority) -> Result<super::actors::ActorAddress> {
    actor.validate().map_err(Error::Invalid)?;
    if !matches!(
        actor,
        crate::auth::ActorAuthority::Account { .. } | crate::auth::ActorAuthority::Local
    ) {
        return Err(Error::Invalid(
            "Recent push owner must be an account or local operator",
        ));
    }
    Ok(super::actors::ActorAddress::PrivateOwner {
        family: super::actors::PrivateFamily::RecentPush,
        scope: super::actors::PrivateScope::Repository,
        owner: actor,
    })
}

pub(in crate::cells::repository) fn validate_retained(raw: &serde_json::Value) -> Result<()> {
    let entries: Vec<Entry> = serde_json::from_value(raw.clone())?;
    if entries.len() > MAX_PUSHES {
        return Err(Error::Invalid("Recent push history exceeds its bound"));
    }
    for entry in entries {
        validate_intent(&entry.intent)?;
    }
    Ok(())
}

fn validate_intent(intent: &Intent) -> Result<()> {
    if intent.plan.len() != 64
        || blake3::Hash::from_hex(&intent.plan).is_err()
        || intent.branches.is_empty()
        || intent.branches.len() > MAX_BRANCHES
        || intent.branches.iter().any(|branch| {
            !branch.name.starts_with("refs/heads/")
                || branch.name.len() > 1_024
                || crab_git::validate_push_refname(&branch.name).is_err()
                || gix_hash::ObjectId::from_hex(branch.oid.as_bytes()).is_err()
                || branch.oid.len() != 40
        })
    {
        return Err(Error::Invalid("Recent push intent is invalid"));
    }
    Ok(())
}

fn retained(context: &Transaction<'_>, key: &str) -> Result<Vec<Entry>> {
    let mut entries: Vec<Entry> = context.document(key)?.ok_or(Error::SchemaUnavailable)?;
    if entries.len() > MAX_PUSHES {
        return Err(Error::SchemaUnavailable);
    }
    for entry in &entries {
        validate_intent(&entry.intent)?;
    }
    let earliest = context.now_ms().saturating_sub(WINDOW_MS);
    entries.retain(|entry| entry.recorded_at >= earliest);
    Ok(entries)
}

pub(crate) struct Record;
impl Mutation for Record {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 452;
    type Input = RecordInput;
    type Output = ();

    fn execute(context: &mut Transaction<'_>, input: RecordInput) -> Result<MutationResult<()>> {
        super::actors::ensure_ready(context)?;
        validate_intent(&input.intent)?;
        let owner = owner(input.actor)?;
        let (key, mut entries) = if let Some(key) = super::actors::load_location(context, &owner)? {
            let entries = retained(context, &key)?;
            (key, entries)
        } else {
            (
                super::actors::allocate_location(context, &owner)?,
                Vec::new(),
            )
        };
        if !entries
            .iter()
            .any(|entry| entry.intent.plan == input.intent.plan)
        {
            entries.insert(
                0,
                Entry {
                    intent: input.intent,
                    recorded_at: context.now_ms(),
                },
            );
            entries.truncate(MAX_PUSHES);
            context.put_document(&key, &entries)?;
        }
        Ok(MutationResult::Success(()))
    }
}

pub(crate) struct List;
impl Read for List {
    const CLASS: &'static str = super::CLASS;
    const ID: u32 = 452;
    type Input = crate::auth::ActorAuthority;
    type Output = Vec<Intent>;

    fn execute(
        context: &mut Transaction<'_>,
        actor: crate::auth::ActorAuthority,
    ) -> Result<Self::Output> {
        let Some(location) = super::actors::load_location(context, &owner(actor)?)? else {
            return Ok(Vec::new());
        };
        if context.document::<serde_json::Value>(&location)?.is_none() {
            return Err(Error::SchemaUnavailable);
        }
        Ok(retained(context, &location)?
            .into_iter()
            .map(|entry| entry.intent)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        auth::ActorAuthority,
        cells::{Address, runtime},
    };
    #[tokio::test(flavor = "multi_thread")]
    async fn recent_push_hints_follow_account_and_keep_other_account_and_local_history_private() {
        let runtime = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
        let target = Address::Repository(uuid::Uuid::now_v7());
        runtime.client.initialize(target).await.unwrap();
        let account = ActorAuthority::Account {
            account: uuid::Uuid::now_v7(),
        };
        runtime
            .client
            .command::<Record>(
                target,
                crate::app::mutation_identity().unwrap(),
                RecordInput {
                    actor: account,
                    intent: Intent {
                        plan: "a".repeat(64),
                        branches: vec![Branch {
                            name: "refs/heads/feature".into(),
                            oid: "1".repeat(40),
                        }],
                    },
                },
            )
            .await
            .unwrap();
        let own = runtime
            .client
            .query::<List>(target, None, account)
            .await
            .unwrap()
            .output;
        assert_eq!(own.len(), 1);
        assert_eq!(own[0].plan, "a".repeat(64));
        let another = runtime
            .client
            .query::<List>(
                target,
                None,
                ActorAuthority::Account {
                    account: uuid::Uuid::now_v7(),
                },
            )
            .await
            .unwrap()
            .output;
        assert!(another.is_empty());
        let local = runtime
            .client
            .query::<List>(target, None, ActorAuthority::Local)
            .await
            .unwrap()
            .output;
        assert!(local.is_empty());
        runtime.shutdown().await.unwrap();
    }
}
