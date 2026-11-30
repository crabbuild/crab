use super::*;
use crate::auth::connections::{ClientConfig, Draft, validate_draft};

pub(crate) mod lifecycle;

const DRAFTS: &str = "directory/v1/platform-connection-drafts/";
const AUDIT: &str = "directory/v1/platform-connection-audit/";

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Change {
    pub actor: Uuid,
    pub connection: Uuid,
    pub expected_version: u64,
    pub name: String,
    pub client: ClientConfig,
    pub reason: String,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Applied(Draft),
    Conflict,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Event {
    pub revision: u64,
    pub actor: Uuid,
    pub connection: Uuid,
    pub version: u64,
    pub reason: String,
    pub created_at_ms: u64,
}

pub(crate) struct SetDraft;
impl Mutation for SetDraft {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 42;
    type Input = Change;
    type Output = Outcome;
    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> Result<MutationResult<Self::Output>> {
        validate_operator_attribution(context, input.actor, &input.reason)?;
        validate_draft(&input.name, &input.client).map_err(Error::Invalid)?;
        identities::preparation::validate_draft_change(context, input.connection, &input.client)?;
        if input.expected_version > MAX_VERSION {
            return Err(Error::Invalid(
                "Connection configuration version is invalid",
            ));
        }
        let reservation = claim(
            context,
            &ConnectionClaim {
                connection: input.connection,
                owner: Owner::Platform,
            },
        )?;
        if reservation == ClaimOutcome::Conflict {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        }
        let key = format!("{DRAFTS}{}", input.connection);
        let previous = context.document::<Draft>(&key)?;
        if previous.is_some() && reservation == ClaimOutcome::Created {
            return Err(Error::Invalid(
                "Platform draft is missing its ownership reservation",
            ));
        }
        let version = previous.as_ref().map_or(0, |draft| draft.version);
        if input.expected_version != version {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        }
        if let Some(previous) = &previous {
            input
                .client
                .validate_replacement(&previous.client)
                .map_err(Error::Invalid)?;
        }
        if let Some(previous) = previous
            && previous.name == input.name
            && previous.client == input.client
        {
            return Ok(MutationResult::Success(Outcome::Applied(previous)));
        }
        if version == MAX_VERSION {
            return Err(Error::Invalid(
                "Connection configuration revision limit reached",
            ));
        }
        let draft = Draft {
            id: input.connection,
            name: input.name,
            client: input.client,
            version: version + 1,
        };
        // Platform ownership, configuration, revision and audit share one Cell.
        // A rejected update must not leave a separately committed reservation.
        context.put_document(&key, &draft)?;
        advance(context)?;
        let revision = GetDirectoryRevision::execute(context, ())?;
        lifecycle::configuration_changed(context, input.connection, input.actor, &input.reason)?;
        context.put_document(
            &format!("{AUDIT}{}/{revision:016x}", input.connection),
            &Event {
                revision,
                actor: input.actor,
                connection: input.connection,
                version: draft.version,
                reason: input.reason,
                created_at_ms: u64::try_from(context.now_ms())
                    .map_err(|_| Error::Invalid("Directory clock is negative"))?,
            },
        )?;
        Ok(MutationResult::Success(Outcome::Applied(draft)))
    }
}

pub(crate) struct GetDraft;
impl Read for GetDraft {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 45;
    type Input = Uuid;
    type Output = Option<Draft>;
    fn execute(context: &mut Transaction<'_>, connection: Uuid) -> Result<Self::Output> {
        let owner = GetConnectionOwner::execute(context, connection)?;
        let draft: Option<Draft> = context.document(&format!("{DRAFTS}{connection}"))?;
        if let Some(draft) = &draft {
            if draft.id != connection || !(1..=MAX_VERSION).contains(&draft.version) {
                return Err(Error::Invalid(
                    "Platform draft identity or revision is invalid",
                ));
            }
            validate_draft(&draft.name, &draft.client).map_err(Error::Invalid)?;
        }
        if draft.is_some() && owner != Some(Owner::Platform) {
            return Err(Error::Invalid(
                "Platform draft and connection ownership disagree",
            ));
        }
        Ok(draft)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuditQuery {
    pub connection: Uuid,
    pub after: Option<u64>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuditPage {
    pub items: Vec<Event>,
    pub next: Option<u64>,
}

pub(crate) struct ReadAudit;
impl Read for ReadAudit {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 46;
    type Input = AuditQuery;
    type Output = AuditPage;
    fn execute(context: &mut Transaction<'_>, input: Self::Input) -> Result<Self::Output> {
        valid_id(input.connection)?;
        if input.after.is_some_and(|revision| revision > MAX_VERSION) {
            return Err(Error::Invalid("Connection audit cursor is invalid"));
        }
        let prefix = format!("{AUDIT}{}/", input.connection);
        let after = input
            .after
            .map(|revision| format!("{prefix}{revision:016x}"));
        let mut entries = context.documents_after::<Event>(&prefix, after.as_deref(), 51)?;
        let more = entries.len() > 50;
        entries.truncate(50);
        let items = entries
            .into_iter()
            .map(|(key, event)| {
                if event.connection != input.connection
                    || key != format!("{prefix}{:016x}", event.revision)
                {
                    return Err(Error::Invalid(
                        "Connection audit index disagrees with its event",
                    ));
                }
                Ok(event)
            })
            .collect::<Result<Vec<_>>>()?;
        let next = if more {
            items.last().map(|event| event.revision)
        } else {
            None
        };
        Ok(AuditPage { items, next })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::mutation_identity,
        cells::{Address, runtime},
    };

    #[tokio::test(flavor = "multi_thread")]
    async fn platform_configuration_keeps_ownership_and_audit_atomic_across_restart() {
        let local = tempfile::tempdir().unwrap();
        let address = "127.0.0.1:8788".parse().unwrap();
        let started = runtime::test_node(local.path(), address).await;
        started.client.initialize(Address::Directory).await.unwrap();
        let registered = started
            .client
            .command::<RegisterAccounts>(
                Address::Directory,
                mutation_identity().unwrap(),
                vec![IdentityKey {
                    issuer: "https://old.test".into(),
                    subject: "operator".into(),
                }],
            )
            .await
            .unwrap();
        let actor = registered.output[0];
        let connection = Uuid::now_v7();
        let request = mutation_identity().unwrap();
        let input = Change {
            actor,
            connection,
            expected_version: 0,
            name: "Platform GitHub".into(),
            client: ClientConfig::GitHub {
                issuer: "https://github.com".into(),
                client_id: "crab".into(),
                client_secret_file: "/run/secrets/crab/github-client".into(),
                endpoints: Default::default(),
            },
            reason: "Prepare platform sign-in".into(),
        };
        let abandoned = Uuid::now_v7();
        let mut stale = input.clone();
        stale.connection = abandoned;
        stale.expected_version = 1;
        let rejected = started
            .client
            .command::<SetDraft>(Address::Directory, mutation_identity().unwrap(), stale)
            .await
            .unwrap();
        assert_eq!(rejected.output, Outcome::Conflict);
        assert!(
            started
                .client
                .query::<GetConnectionOwner>(Address::Directory, None, abandoned)
                .await
                .unwrap()
                .output
                .is_none()
        );
        let created = started
            .client
            .command::<SetDraft>(Address::Directory, request, input.clone())
            .await
            .unwrap();
        assert_eq!(created.receipt.revision, registered.receipt.revision + 1);
        let collision = started
            .client
            .command::<ClaimConnection>(
                Address::Directory,
                mutation_identity().unwrap(),
                ConnectionClaim {
                    connection,
                    owner: Owner::Tenant {
                        tenant: Uuid::now_v7(),
                    },
                },
            )
            .await
            .unwrap();
        assert_eq!(collision.output, ClaimOutcome::Conflict);
        let tenant_connection = Uuid::now_v7();
        started
            .client
            .command::<ClaimConnection>(
                Address::Directory,
                mutation_identity().unwrap(),
                ConnectionClaim {
                    connection: tenant_connection,
                    owner: Owner::Tenant {
                        tenant: Uuid::now_v7(),
                    },
                },
            )
            .await
            .unwrap();
        let mut collision = input.clone();
        collision.connection = tenant_connection;
        assert_eq!(
            started
                .client
                .command::<SetDraft>(Address::Directory, mutation_identity().unwrap(), collision)
                .await
                .unwrap()
                .output,
            Outcome::Conflict
        );
        runtime::finish_shutdown(
            started
                .node
                .shutdown(cellar::sdk::ShutdownMode::Preserve)
                .await
                .unwrap(),
        )
        .unwrap();
        let restored = runtime::test_node(local.path(), address).await;
        let replay = restored
            .client
            .command::<SetDraft>(Address::Directory, request, input)
            .await
            .unwrap();
        assert_eq!(replay, created);
        let owner = restored
            .client
            .query::<GetConnectionOwner>(Address::Directory, None, connection)
            .await
            .unwrap()
            .output;
        assert_eq!(owner, Some(Owner::Platform));
        assert!(
            restored
                .client
                .query::<GetDraft>(Address::Directory, None, tenant_connection)
                .await
                .unwrap()
                .output
                .is_none()
        );
        let audit = restored
            .client
            .query::<ReadAudit>(
                Address::Directory,
                None,
                AuditQuery {
                    connection,
                    after: None,
                },
            )
            .await
            .unwrap()
            .output;
        assert_eq!(audit.items.len(), 1);
        assert_eq!(audit.items[0].revision, created.receipt.revision);
        runtime::finish_shutdown(
            restored
                .node
                .shutdown(cellar::sdk::ShutdownMode::Preserve)
                .await
                .unwrap(),
        )
        .unwrap();
    }
    #[tokio::test(flavor = "multi_thread")]
    async fn protocol_is_fixed_while_same_protocol_edits_and_historical_receipts_remain_safe() {
        let started = runtime::TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
        let client = &started.client;
        client.initialize(Address::Directory).await.unwrap();
        let actor = client
            .command::<RegisterAccounts>(
                Address::Directory,
                mutation_identity().unwrap(),
                vec![IdentityKey {
                    issuer: "https://operator.test".into(),
                    subject: "operator".into(),
                }],
            )
            .await
            .unwrap()
            .output[0];
        let oidc = ClientConfig::Oidc {
            issuer: "https://identity.test".into(),
            client_id: "browser".into(),
            client_secret_file: None,
        };
        let github = ClientConfig::GitHub {
            issuer: "https://identity.test".into(),
            client_id: "browser".into(),
            client_secret_file: "/run/secrets/provider".into(),
            endpoints: Default::default(),
        };
        for (original, opposite) in [(oidc.clone(), github.clone()), (github, oidc)] {
            let connection = Uuid::now_v7();
            let request = mutation_identity().unwrap();
            let input = Change {
                actor,
                connection,
                expected_version: 0,
                name: "Fixed protocol".into(),
                client: original,
                reason: "Create an explicit platform registration".into(),
            };
            let created = client
                .command::<SetDraft>(Address::Directory, request, input.clone())
                .await
                .unwrap();
            let mut edit = input.clone();
            edit.expected_version = 1;
            edit.name = "Updated registration".into();
            match &mut edit.client {
                ClientConfig::Oidc { client_id, .. } | ClientConfig::GitHub { client_id, .. } => {
                    *client_id = "replacement-client".into()
                }
            }
            let Outcome::Applied(updated) = client
                .command::<SetDraft>(
                    Address::Directory,
                    mutation_identity().unwrap(),
                    edit.clone(),
                )
                .await
                .unwrap()
                .output
            else {
                panic!("Same-protocol metadata edit refused")
            };
            assert_eq!(updated.version, 2);
            let before = client
                .query::<GetDirectoryRevision>(Address::Directory, None, ())
                .await
                .unwrap()
                .output;
            let lifecycle = client
                .query::<lifecycle::GetLifecycle>(Address::Directory, None, connection)
                .await
                .unwrap()
                .output;
            let audit = client
                .query::<ReadAudit>(
                    Address::Directory,
                    None,
                    AuditQuery {
                        connection,
                        after: None,
                    },
                )
                .await
                .unwrap()
                .output
                .items;
            assert_eq!(audit.len(), 2);
            let mut swap = edit;
            swap.expected_version = 2;
            swap.client = opposite;
            assert!(matches!(
                client
                    .command::<SetDraft>(
                        Address::Directory,
                        mutation_identity().unwrap(),
                        swap.clone()
                    )
                    .await,
                Err(Error::Invalid(_))
            ));
            assert!(matches!(
                client
                    .command::<SetDraft>(Address::Directory, request, swap)
                    .await,
                Err(Error::RequestConflict)
            ));
            assert_eq!(
                client
                    .command::<SetDraft>(Address::Directory, request, input)
                    .await
                    .unwrap(),
                created
            );
            assert_eq!(
                client
                    .query::<GetDraft>(Address::Directory, None, connection)
                    .await
                    .unwrap()
                    .output,
                Some(updated)
            );
            assert_eq!(
                client
                    .query::<GetConnectionOwner>(Address::Directory, None, connection)
                    .await
                    .unwrap()
                    .output,
                Some(Owner::Platform)
            );
            assert_eq!(
                client
                    .query::<GetDirectoryRevision>(Address::Directory, None, ())
                    .await
                    .unwrap()
                    .output,
                before
            );
            assert_eq!(
                client
                    .query::<lifecycle::GetLifecycle>(Address::Directory, None, connection)
                    .await
                    .unwrap()
                    .output,
                lifecycle
            );
            assert_eq!(
                client
                    .query::<ReadAudit>(
                        Address::Directory,
                        None,
                        AuditQuery {
                            connection,
                            after: None
                        }
                    )
                    .await
                    .unwrap()
                    .output
                    .items,
                audit
            );
        }
        started.shutdown().await.unwrap();
    }
}
