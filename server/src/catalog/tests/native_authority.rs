use super::*;
use crate::{
    catalog::membership_changes::{
        ManagedProjectionDecision, NativeAuthorityCommand, NativeAuthorityEdit, Pending,
        ProvisioningInitiator, Rejoin,
    },
    cells::organization::{
        Decision, MemberChange, Role,
        membership::{Enrollment, ProjectionOrigin},
        teams::{
            self,
            sync::{Binding, SyncAction, SyncInput},
        },
    },
};
use tokio_util::sync::CancellationToken;

fn edits(organization: Uuid) -> [NativeAuthorityEdit; 3] {
    [
        NativeAuthorityEdit {
            organization,
            command: NativeAuthorityCommand::Member(MemberChange {
                actor: Uuid::now_v7(),
                request_id: Uuid::now_v7(),
                member: Uuid::now_v7(),
                version: 1,
                role: Some(Role::Owner),
            }),
        },
        NativeAuthorityEdit {
            organization,
            command: NativeAuthorityCommand::Team(Box::new(teams::Request {
                actor: Uuid::now_v7(),
                request_id: Uuid::now_v7(),
                command: teams::Command::Policy {
                    version: 1,
                    member_creation: true,
                },
            })),
        },
        NativeAuthorityEdit {
            organization,
            command: NativeAuthorityCommand::Invitation {
                decision: Decision {
                    actor: Uuid::now_v7(),
                    version: 1,
                    accept: true,
                },
                member_version: 0,
                reinstates: false,
            },
        },
    ]
}

fn projection(organization: Uuid) -> ManagedProjectionDecision {
    let input = SyncInput {
        team: Uuid::now_v7(),
        binding: Binding {
            group: Uuid::now_v7(),
            generation: Uuid::now_v7(),
            revision: 1,
            name: "Managed".into(),
            enrollment: Enrollment::ExistingMembers,
        },
        members: vec![],
        action: SyncAction::Refresh,
        origin: ProjectionOrigin::Automatic {
            issuer: actor().issuer,
        },
        after: None,
    };
    let initiator = ProvisioningInitiator {
        issuer: actor().issuer,
        group: input.binding.group,
        generation: input.binding.generation,
        projection_revision: input.binding.revision,
    };
    ManagedProjectionDecision {
        decision: serde_json::from_value(serde_json::json!({
            "organization":organization,
            "digest":blake3::hash(&serde_json::to_vec(&input).unwrap()).to_hex().to_string(),
            "input":input,"previous_generation":null,"people":[],"next":null
        }))
        .unwrap(),
        initiator,
        identities: BTreeMap::new(),
    }
}

async fn seed() -> CatalogStore {
    seed_with_store(crab_storage::Store::new(Arc::new(InMemory::new()))).await
}

async fn seed_with_store(store: crab_storage::Store) -> CatalogStore {
    let catalog = CatalogStore::new(StorageRoot::memory(store, "repositories"));
    catalog
        .create_repository(
            "owner".into(),
            "project".into(),
            "owner/project".into(),
            "main".into(),
            String::new(),
            vec![admin()],
        )
        .await
        .unwrap();
    catalog.flush_membership_audit().await.unwrap();
    catalog
}

#[derive(Debug)]
struct PausedPut {
    path: object_store::path::Path,
    entered: tokio::sync::oneshot::Sender<()>,
    release: tokio::sync::oneshot::Receiver<()>,
}

#[derive(Debug, Default)]
struct DelayedCatalog {
    inner: InMemory,
    next: std::sync::Mutex<Option<PausedPut>>,
}

impl std::fmt::Display for DelayedCatalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("delayed catalog CAS fixture")
    }
}

#[async_trait::async_trait]
impl object_store::ObjectStore for DelayedCatalog {
    async fn put_opts(
        &self,
        path: &object_store::path::Path,
        body: object_store::PutPayload,
        options: object_store::PutOptions,
    ) -> object_store::Result<object_store::PutResult> {
        let paused = {
            let mut next = self.next.lock().unwrap();
            if matches!(&options.mode, object_store::PutMode::Update(_))
                && next.as_ref().is_some_and(|paused| paused.path == *path)
            {
                next.take()
            } else {
                None
            }
        };
        if let Some(paused) = paused {
            paused.entered.send(()).unwrap();
            paused.release.await.unwrap();
        }
        // The gate precedes the provider's conditional update, not its reply.
        self.inner.put_opts(path, body, options).await
    }

    async fn put_multipart_opts(
        &self,
        path: &object_store::path::Path,
        options: object_store::PutMultipartOptions,
    ) -> object_store::Result<Box<dyn object_store::MultipartUpload>> {
        self.inner.put_multipart_opts(path, options).await
    }

    async fn get_opts(
        &self,
        path: &object_store::path::Path,
        options: object_store::GetOptions,
    ) -> object_store::Result<object_store::GetResult> {
        self.inner.get_opts(path, options).await
    }

    fn delete_stream(
        &self,
        paths: futures_util::stream::BoxStream<
            'static,
            object_store::Result<object_store::path::Path>,
        >,
    ) -> futures_util::stream::BoxStream<'static, object_store::Result<object_store::path::Path>>
    {
        self.inner.delete_stream(paths)
    }

    fn list(
        &self,
        prefix: Option<&object_store::path::Path>,
    ) -> futures_util::stream::BoxStream<'static, object_store::Result<object_store::ObjectMeta>>
    {
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(
        &self,
        prefix: Option<&object_store::path::Path>,
    ) -> object_store::Result<object_store::ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &object_store::path::Path,
        to: &object_store::path::Path,
        options: object_store::CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn lease_lost_managed_cas_cannot_cross_native_authority_handoff() {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        for managed_first in [false, true] {
            let provider = Arc::new(DelayedCatalog::default());
            let catalog = seed_with_store(crab_storage::Store::new(provider.clone())).await;
            let organization = Uuid::now_v7();
            let before = catalog.load().await.unwrap().0;
            let source = projection(organization);
            let [edit, _, _] = edits(organization);
            let (entered, issued) = tokio::sync::oneshot::channel();
            let (release, blocked) = tokio::sync::oneshot::channel();
            let mut release = Some(release);
            *provider.next.lock().unwrap() = Some(PausedPut {
                path: catalog.path.clone(),
                entered,
                release: blocked,
            });
            let cancel = CancellationToken::new();
            let (finished, acknowledged) = tokio::sync::oneshot::channel();
            let old_prepare = async {
                let result = catalog
                    .prepare_managed_projection(
                        organization,
                        before.version,
                        source.clone(),
                        &cancel,
                    )
                    .await;
                if managed_first {
                    finished.send(()).unwrap();
                }
                result
            };
            let competing = async {
                issued.await.unwrap();
                // This request passed its cancellation check before the provider
                // gate. Lease loss cannot retract a PUT already in flight.
                cancel.cancel();
                if managed_first {
                    release.take().unwrap().send(()).unwrap();
                    acknowledged.await.unwrap();
                    let prepared = catalog.load().await.unwrap();
                    let mut expected = before.clone();
                    expected.version += 1;
                    expected.pending_membership_changes.insert(
                        organization,
                        Pending::ManagedProjection(Box::new(source.clone())),
                    );
                    assert_eq!(prepared.0, expected);
                    for revision in [before.version, prepared.0.version] {
                        assert!(matches!(
                            catalog
                                .prepare_native_authority(
                                    organization,
                                    revision,
                                    edit.clone(),
                                    &CancellationToken::new(),
                                )
                                .await,
                            Err(CatalogError::Conflict)
                        ));
                    }
                    assert!(matches!(
                        catalog
                            .membership_barrier(
                                organization,
                                prepared.0.version,
                                &CancellationToken::new(),
                            )
                            .await,
                        Err(CatalogError::Conflict)
                    ));
                    assert_eq!(catalog.load().await.unwrap(), prepared);
                    catalog
                        .finish_membership_change(
                            organization,
                            &Pending::ManagedProjection(Box::new(source.clone())),
                            false,
                        )
                        .await
                        .unwrap();
                }
                let revision = catalog.load().await.unwrap().0.version;
                catalog
                    .prepare_native_authority(
                        organization,
                        revision,
                        edit.clone(),
                        &CancellationToken::new(),
                    )
                    .await
                    .unwrap();
                catalog
                    .finish_membership_change(
                        organization,
                        &Pending::NativeAuthority(Box::new(edit)),
                        false,
                    )
                    .await
                    .unwrap();
                let mut expected = before.clone();
                expected.version += if managed_first { 4 } else { 2 };
                let completed = catalog.load().await.unwrap();
                assert_eq!(completed.0, expected);
                if !managed_first {
                    release.take().unwrap().send(()).unwrap();
                }
                completed
            };
            let (result, completed) = tokio::join!(old_prepare, competing);
            if managed_first {
                assert!(result.is_ok());
            } else {
                assert!(matches!(result, Err(CatalogError::Conflict)));
            }
            assert_eq!(catalog.load().await.unwrap(), completed);
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn native_authority_fences_captured_projection_before_and_after_finish() {
    let organization = Uuid::now_v7();
    for edit in edits(organization) {
        let catalog = seed().await;
        let before = catalog.load().await.unwrap().0;
        let source = projection(organization);
        let pending = Pending::NativeAuthority(Box::new(edit.clone()));
        catalog
            .prepare_native_authority(
                organization,
                before.version,
                edit,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        let prepared = catalog.load().await.unwrap();
        let mut expected = before.clone();
        expected.version += 1;
        expected
            .pending_membership_changes
            .insert(organization, pending.clone());
        assert_eq!(prepared.0, expected);
        for revision in [before.version, prepared.0.version] {
            assert!(matches!(
                catalog
                    .prepare_managed_projection(
                        organization,
                        revision,
                        source.clone(),
                        &CancellationToken::new(),
                    )
                    .await,
                Err(CatalogError::Conflict)
            ));
            assert_eq!(catalog.load().await.unwrap(), prepared);
        }
        // A restarted worker finishes the exact saved request, not a recaptured
        // desired state. The next retry observes no journal and performs no CAS.
        let reopened = CatalogStore::new(catalog.root.clone());
        reopened
            .finish_membership_change(organization, &pending, false)
            .await
            .unwrap();
        expected.version += 1;
        expected.pending_membership_changes.clear();
        assert_eq!(reopened.load().await.unwrap().0, expected);
        assert!(matches!(
            reopened
                .prepare_managed_projection(
                    organization,
                    before.version,
                    source,
                    &CancellationToken::new(),
                )
                .await,
            Err(CatalogError::Conflict)
        ));
        let finished = reopened.load().await.unwrap();
        reopened
            .finish_membership_change(organization, &pending, false)
            .await
            .unwrap();
        assert_eq!(reopened.load().await.unwrap(), finished);
    }
}

#[tokio::test]
async fn native_authority_finish_requires_exact_body_and_preserves_other_organizations() {
    let catalog = seed().await;
    let organization = Uuid::now_v7();
    let other_organization = Uuid::now_v7();
    let [edit, _, _] = edits(organization);
    let [_, other, _] = edits(other_organization);
    let revision = catalog.load().await.unwrap().0.version;
    catalog
        .prepare_native_authority(
            organization,
            revision,
            edit.clone(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let prepared = catalog.load().await.unwrap();
    assert!(matches!(
        catalog
            .prepare_native_authority(
                organization,
                prepared.0.version,
                edit.clone(),
                &CancellationToken::new(),
            )
            .await,
        Err(CatalogError::Conflict)
    ));
    for change_nonce in [false, true] {
        let mut wrong = edit.clone();
        let NativeAuthorityCommand::Member(changed) = &mut wrong.command else {
            unreachable!()
        };
        if change_nonce {
            changed.request_id = Uuid::now_v7();
        } else {
            changed.role = Some(Role::Member);
        }
        assert!(matches!(
            catalog
                .finish_membership_change(
                    organization,
                    &Pending::NativeAuthority(Box::new(wrong)),
                    false,
                )
                .await,
            Err(CatalogError::Conflict)
        ));
        assert_eq!(catalog.load().await.unwrap(), prepared);
    }
    catalog
        .prepare_native_authority(
            other_organization,
            prepared.0.version,
            other.clone(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let both = catalog.load().await.unwrap().0;
    catalog
        .finish_membership_change(
            organization,
            &Pending::NativeAuthority(Box::new(edit)),
            false,
        )
        .await
        .unwrap();
    let mut expected = both;
    expected.version += 1;
    expected.pending_membership_changes.remove(&organization);
    assert_eq!(catalog.load().await.unwrap().0, expected);
    assert_eq!(
        expected.pending_membership_changes[&other_organization],
        Pending::NativeAuthority(Box::new(other))
    );
}

#[tokio::test]
async fn native_authority_rejects_unbound_or_cancelled_requests_without_catalog_effects() {
    let catalog = seed().await;
    let organization = Uuid::now_v7();
    let [valid, _, invitation] = edits(organization);
    let before = catalog.load().await.unwrap();
    let mut invalid = vec![
        (Uuid::nil(), valid.clone()),
        (Uuid::now_v7(), valid.clone()),
    ];
    for field in ["actor", "request_id", "member"] {
        let mut wire = serde_json::to_value(&valid).unwrap();
        wire["command"]["request"][field] = serde_json::json!(Uuid::nil());
        invalid.push((organization, serde_json::from_value(wire).unwrap()));
    }
    let mut removal = valid.clone();
    let NativeAuthorityCommand::Member(request) = &mut removal.command else {
        unreachable!()
    };
    request.role = None;
    invalid.push((organization, removal));
    let mut overflow = valid.clone();
    let NativeAuthorityCommand::Member(request) = &mut overflow.command else {
        unreachable!()
    };
    request.version = u64::MAX;
    invalid.push((organization, overflow));
    let mut declined = invitation.clone();
    let NativeAuthorityCommand::Invitation { decision, .. } = &mut declined.command else {
        unreachable!()
    };
    decision.accept = false;
    invalid.push((organization, declined));
    let mut impossible_restore = invitation;
    let NativeAuthorityCommand::Invitation { reinstates, .. } = &mut impossible_restore.command
    else {
        unreachable!()
    };
    *reinstates = true;
    invalid.push((organization, impossible_restore));
    for (scope, edit) in invalid {
        assert!(matches!(
            catalog
                .prepare_native_authority(scope, before.0.version, edit, &CancellationToken::new(),)
                .await,
            Err(CatalogError::Invalid(_))
        ));
        assert_eq!(catalog.load().await.unwrap(), before);
    }
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(matches!(
        catalog
            .prepare_native_authority(organization, before.0.version, valid, &cancelled,)
            .await,
        Err(CatalogError::Conflict)
    ));
    assert_eq!(catalog.load().await.unwrap(), before);
}

#[tokio::test]
async fn rejoin_prepare_fences_captured_revision_without_changing_archives() {
    let catalog = catalog();
    super::managed_projection::managed_roundtrip(&catalog).await;
    let before = catalog.load().await.unwrap();
    let (&organization, people) = before.0.former_repository_grants.iter().next().unwrap();
    let (&recipient, archived) = people.iter().next().unwrap();
    assert!(archived.matches(2));
    let rejoin = Rejoin {
        recipient,
        invitation_version: 1,
        member_version: 2,
        reinstates: false,
        identity: MembershipActor {
            issuer: actor().issuer,
            subject: "departing".into(),
        },
    };
    assert!(matches!(
        catalog
            .prepare_rejoin(
                organization,
                before.0.version - 1,
                rejoin.clone(),
                &CancellationToken::new(),
            )
            .await,
        Err(CatalogError::Conflict)
    ));
    assert_eq!(catalog.load().await.unwrap(), before);
    catalog
        .prepare_rejoin(
            organization,
            before.0.version,
            rejoin.clone(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let pending = Pending::Rejoin(rejoin);
    let mut expected = before.0.clone();
    expected.version += 1;
    expected
        .pending_membership_changes
        .insert(organization, pending.clone());
    assert_eq!(catalog.load().await.unwrap().0, expected);
    assert!(matches!(
        catalog
            .prepare_managed_projection(
                organization,
                before.0.version,
                projection(organization),
                &CancellationToken::new(),
            )
            .await,
        Err(CatalogError::Conflict)
    ));
    catalog
        .finish_membership_change(organization, &pending, false)
        .await
        .unwrap();
    expected.version += 1;
    expected.pending_membership_changes.clear();
    assert_eq!(catalog.load().await.unwrap().0, expected);
    assert!(matches!(
        catalog
            .prepare_managed_projection(
                organization,
                before.0.version,
                projection(organization),
                &CancellationToken::new(),
            )
            .await,
        Err(CatalogError::Conflict)
    ));
}
