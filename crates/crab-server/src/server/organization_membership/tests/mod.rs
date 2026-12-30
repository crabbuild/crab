use super::*;
use crate::{
    RepositoryAccess, RepositoryMember,
    catalog::{CatalogStore, OrganizationAccess},
    cells::{
        application::Mutation,
        directory::{IdentityKey, RegisterAccounts},
        organization::{self, Bootstrap, BootstrapInput, Invite, InviteInput},
    },
    tests::organization_sources::WithoutMembershipSources,
};
use std::sync::atomic::{AtomicBool, Ordering};

struct Fixture {
    server: Arc<Server>,
    node: Option<cellule::sdk::Node>,
    local: tempfile::TempDir,
    organization: Uuid,
    owner: Uuid,
    person: Uuid,
    catalog: CatalogStore,
}

impl Fixture {
    async fn new() -> Self {
        let local = tempfile::tempdir().unwrap();
        let started =
            crate::cells::runtime::test_node(local.path(), "127.0.0.1:8788".parse().unwrap()).await;
        let mut server = crate::tests::server::fixture_without_cells().await;
        let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
        let catalog = CatalogStore::new(crate::storage_root::StorageRoot::memory(
            store,
            "membership-recovery",
        ));
        let mutable = Arc::get_mut(&mut server).unwrap();
        mutable.cells = Some(Arc::clone(&started.client));
        mutable.catalog = Some(catalog.clone());
        started.client.initialize(Address::Directory).await.unwrap();
        let people = started
            .client
            .command::<RegisterAccounts>(
                Address::Directory,
                app::mutation_identity().unwrap(),
                vec![
                    IdentityKey {
                        issuer: "https://issuer.fixture.invalid".into(),
                        subject: "owner".into(),
                    },
                    IdentityKey {
                        issuer: "https://issuer.fixture.invalid".into(),
                        subject: "person".into(),
                    },
                ],
            )
            .await
            .unwrap()
            .output;
        let organization = Uuid::now_v7();
        started
            .client
            .initialize(Address::Organization(organization))
            .await
            .unwrap();
        started
            .client
            .command::<Bootstrap>(
                Address::Organization(organization),
                app::mutation_identity().unwrap(),
                BootstrapInput {
                    actor: people[0],
                    handle: crate::catalog::derive_organization_handle("recovery", organization),
                    name: "Recovery".into(),
                    description: String::new(),
                    website: String::new(),
                    email: String::new(),
                    location: String::new(),
                    avatar: None,
                },
            )
            .await
            .unwrap();
        let f = Self {
            server,
            node: Some(started.node),
            local,
            organization,
            owner: people[0],
            person: people[1],
            catalog,
        };
        f.write::<Invite>(InviteInput {
            actor: f.owner,
            recipient: f.person,
            role: Role::Member,
            version: 0,
            reinstate_version: None,
        })
        .await;
        f.write::<DecideInvitation>(Decision {
            actor: f.person,
            version: 1,
            accept: true,
        })
        .await;
        let record = f
            .catalog
            .create_repository(
                "team".into(),
                "project".into(),
                "team/project".into(),
                "main".into(),
                String::new(),
                vec![
                    RepositoryMember {
                        subject: "owner".into(),
                        name: "Owner".into(),
                        access: RepositoryAccess::Admin,
                    },
                    RepositoryMember {
                        subject: "person".into(),
                        name: "Person".into(),
                        access: RepositoryAccess::Read,
                    },
                ],
            )
            .await
            .unwrap();
        // Direct grants enter the departure archive only for published
        // repositories. Exercise the real Cell initialization/readiness owners.
        f.server
            .cells()
            .unwrap()
            .initialize(Address::Repository(record.id))
            .await
            .unwrap();
        let ready = f
            .catalog
            .publish_cell(
                record.id,
                crate::catalog::RepositoryBaseline::Organization,
                false,
            )
            .await
            .unwrap();
        assert_eq!(
            ready.application,
            crate::catalog::RepositoryApplicationState::CellReady
        );
        let (document, _) = f.catalog.load().await.unwrap();
        f.catalog
            .set_organization_access(
                "team",
                "project",
                record.id,
                document.version,
                OrganizationAccess {
                    id: f.organization,
                    teams: Vec::new(),
                },
                Self::identity("owner"),
            )
            .await
            .unwrap();
        f
    }

    fn identity(subject: &str) -> MembershipActor {
        MembershipActor {
            issuer: "https://issuer.fixture.invalid".into(),
            subject: subject.into(),
        }
    }

    async fn write<M: Mutation>(&self, input: M::Input) -> M::Output {
        self.server
            .cells()
            .unwrap()
            .command::<M>(
                Address::Organization(self.organization),
                app::mutation_identity().unwrap(),
                input,
            )
            .await
            .unwrap()
            .output
    }

    async fn pending_departure(&self) -> Departure {
        let decision = Departure {
            owner: self.owner,
            members: vec![DepartureMember {
                actor: self.person,
                version: 1,
            }],
            mode: DepartureMode::Remove,
        };
        let (document, _) = self.catalog.load().await.unwrap();
        self.catalog
            .prepare_departure(
                Begin {
                    organization: self.organization,
                    revision: document.version,
                    decision: decision.clone(),
                    members: vec![DepartureGrants {
                        identity: Some(Self::identity("person")),
                        name: String::new(),
                        teams: Default::default(),
                    }],
                    actor: Self::identity("owner"),
                },
                &self.server.cancellation,
            )
            .await
            .unwrap();
        decision
    }

    async fn state(&self) -> OrganizationMembershipStatus {
        preparation_status(&self.server, self.organization, self.owner)
            .await
            .unwrap()
    }

    async fn step(&self, status: OrganizationMembershipStatus) -> OrganizationMembershipStatus {
        let step = match status.native {
            membership::OrganizationMembershipState::Building { version, .. } => {
                membership::Step::Step { version }
            }
            _ => membership::Step::Begin,
        };
        prepare(
            &self.server,
            self.organization,
            membership::PrepareInput {
                actor: self.owner,
                step,
            },
        )
        .await
        .unwrap()
    }

    async fn restart(&mut self) {
        crate::tests::server::close(&self.server).await;
        let stopped = self
            .node
            .take()
            .unwrap()
            .shutdown(cellule::sdk::ShutdownMode::Preserve)
            .await
            .unwrap();
        crate::cells::runtime::finish_shutdown(stopped).unwrap();
        let started =
            crate::cells::runtime::test_node(self.local.path(), "127.0.0.1:8788".parse().unwrap())
                .await;
        let mut server = crate::tests::server::fixture_without_cells().await;
        let mutable = Arc::get_mut(&mut server).unwrap();
        mutable.cells = Some(started.client);
        mutable.catalog = Some(self.catalog.clone());
        self.server = server;
        self.node = Some(started.node);
    }

    async fn close(mut self) {
        crate::tests::server::close(&self.server).await;
        crate::cells::runtime::finish_shutdown(
            self.node
                .take()
                .unwrap()
                .shutdown(cellule::sdk::ShutdownMode::Preserve)
                .await
                .unwrap(),
        )
        .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn source_preparation_recovers_old_human_departures_across_backfill_restart() {
    for already_finalized in [false, true] {
        let mut f = Fixture::new().await;
        let decision = f.pending_departure().await;
        if already_finalized {
            f.write::<FinalizeDeparture>(decision).await;
        }
        f.write::<WithoutMembershipSources>(Caller { actor: f.owner })
            .await;
        let performed = Arc::new(AtomicBool::new(false));
        let marker = Arc::clone(&performed);
        let rejected = with_policy(&f.server, f.organization, move |_| async move {
            marker.store(true, Ordering::SeqCst);
            Ok(())
        })
        .await
        .is_err();
        let missing = f.state().await;
        let begun = f.step(missing.clone()).await;
        let halfway = f.step(begun).await;
        f.restart().await;
        let restored = f.state().await;
        let mut status = restored.clone();
        while !status.admitted {
            status = f.step(status).await;
        }
        let held = app::query_output(
            f.server
                .cells()
                .unwrap()
                .query::<membership::InspectSources>(
                    Address::Organization(f.organization),
                    None,
                    membership::SourceQuery {
                        actor: f.owner,
                        member: f.person,
                        after: None,
                    },
                )
                .await,
        )
        .unwrap();
        let (document, _) = f.catalog.load().await.unwrap();
        let member = app::query_output(
            f.server
                .cells()
                .unwrap()
                .query::<organization::GetMember>(
                    Address::Organization(f.organization),
                    None,
                    MemberKey {
                        actor: f.owner,
                        member: f.person,
                    },
                )
                .await,
        )
        .unwrap();
        let pending = document
            .pending_membership_changes
            .contains_key(&f.organization);
        f.close().await;
        assert!(rejected && !performed.load(Ordering::SeqCst));
        assert_eq!(
            missing.native,
            membership::OrganizationMembershipState::Missing
        );
        assert!(!halfway.admitted);
        assert_eq!(
            serde_json::to_value(halfway).unwrap(),
            serde_json::to_value(restored).unwrap()
        );
        assert!(status.admitted && !pending);
        assert!(member.is_some_and(|member| !member.active && member.version == 2));
        let membership::SourcePage::Page(held) = held else {
            panic!("source snapshot changed")
        };
        assert_eq!(held.removed_version, Some(2));
        assert!(!held.manual);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn native_ready_is_not_admission_until_exact_old_rejoin_and_catalog_finish_settle() {
    for already_accepted in [false, true] {
        let mut f = Fixture::new().await;
        f.pending_departure().await;
        recover(&f.server, f.organization).await.unwrap();
        let ChangeOutcome::Applied(offer) = f
            .write::<Invite>(InviteInput {
                actor: f.owner,
                recipient: f.person,
                role: Role::Member,
                version: 2,
                reinstate_version: Some(2),
            })
            .await
        else {
            panic!("rejoin invitation missing")
        };
        f.catalog
            .prepare_rejoin(
                f.organization,
                f.catalog.load().await.unwrap().0.version,
                Rejoin {
                    recipient: f.person,
                    invitation_version: offer.version,
                    member_version: 2,
                    reinstates: true,
                    identity: Fixture::identity("person"),
                },
                &f.server.cancellation,
            )
            .await
            .unwrap();
        if already_accepted {
            f.write::<DecideInvitation>(Decision {
                actor: f.person,
                version: offer.version,
                accept: true,
            })
            .await;
        }
        let revision_before = app::query_output(
            f.server
                .cells()
                .unwrap()
                .query::<GetOrganization>(
                    Address::Organization(f.organization),
                    None,
                    Caller { actor: f.owner },
                )
                .await,
        )
        .unwrap()
        .unwrap()
        .organization
        .version;
        f.write::<WithoutMembershipSources>(Caller { actor: f.owner })
            .await;
        // Simulate a process stopping after the authority-neutral native backfill,
        // before its lease holder can recover the old accepted human decision.
        let mut native = f
            .write::<membership::Prepare>(membership::PrepareInput {
                actor: f.owner,
                step: membership::Step::Begin,
            })
            .await;
        while let membership::OrganizationMembershipState::Building { version, .. } = native {
            native = f
                .write::<membership::Prepare>(membership::PrepareInput {
                    actor: f.owner,
                    step: membership::Step::Step { version },
                })
                .await;
        }
        let before = f.state().await;
        f.restart().await;
        let after = f.step(before.clone()).await;
        let snapshot = f.catalog.membership("team", "project").await.unwrap();
        let member = app::query_output(
            f.server
                .cells()
                .unwrap()
                .query::<organization::GetMember>(
                    Address::Organization(f.organization),
                    None,
                    MemberKey {
                        actor: f.owner,
                        member: f.person,
                    },
                )
                .await,
        )
        .unwrap();
        let sources = app::query_output(
            f.server
                .cells()
                .unwrap()
                .query::<membership::InspectSources>(
                    Address::Organization(f.organization),
                    None,
                    membership::SourceQuery {
                        actor: f.owner,
                        member: f.person,
                        after: None,
                    },
                )
                .await,
        )
        .unwrap();
        let (document, _) = f.catalog.load().await.unwrap();
        let pending = document
            .pending_membership_changes
            .contains_key(&f.organization);
        let revision_after = app::query_output(
            f.server
                .cells()
                .unwrap()
                .query::<GetOrganization>(
                    Address::Organization(f.organization),
                    None,
                    Caller { actor: f.owner },
                )
                .await,
        )
        .unwrap()
        .unwrap()
        .organization
        .version;
        f.close().await;
        assert_eq!(
            before.native,
            membership::OrganizationMembershipState::Ready
        );
        assert!(!before.admitted);
        assert!(after.admitted && !pending);
        assert!(member.is_some_and(|member| member.active && member.version == 3));
        assert!(
        snapshot
            .members
            .iter()
            .any(|member| member.subject == "person" && member.access == RepositoryAccess::Read)
    );
        let membership::SourcePage::Page(sources) = sources else {
            panic!("source snapshot changed")
        };
        assert!(sources.manual && sources.removed_version.is_none());
        assert_eq!(
            revision_after - revision_before,
            u64::from(!already_accepted)
        );
    }
}

mod projection;

mod native_authority;
