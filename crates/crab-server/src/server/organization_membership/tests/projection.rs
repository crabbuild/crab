use super::*;
use crate::{
    catalog::membership_changes::{ManagedProjectionDecision, ProvisioningInitiator},
    cells::{
        directory::organizations::{Candidates, Query as CandidateQuery},
        organization::teams::{
            self,
            sync::{Binding, SyncAction, SyncInput, SyncOutcome},
        },
    },
};

const ISSUER: &str = "https://issuer.fixture.invalid";

impl Fixture {
    async fn register(&self, subject: &str) -> Uuid {
        self.server
            .cells()
            .unwrap()
            .command::<RegisterAccounts>(
                Address::Directory,
                app::mutation_identity().unwrap(),
                vec![IdentityKey {
                    issuer: ISSUER.into(),
                    subject: subject.into(),
                }],
            )
            .await
            .unwrap()
            .output[0]
    }

    async fn group(&self, name: &str, members: Vec<Uuid>) -> SyncInput {
        let team = Uuid::now_v7();
        let outcome = self
            .write::<teams::Change>(teams::Request {
                actor: self.owner,
                request_id: team,
                command: teams::Command::Create {
                    name: name.into(),
                    description: String::new(),
                    visibility: teams::Visibility::Closed,
                    parent: None,
                },
            })
            .await;
        assert_eq!(outcome, teams::Outcome::Applied { id: team });
        SyncInput {
            team,
            binding: Binding {
                group: Uuid::now_v7(),
                generation: Uuid::now_v7(),
                revision: 1,
                name: name.into(),
                enrollment: membership::Enrollment::EnrollMembers,
            },
            members,
            action: SyncAction::Link {
                actor: self.owner,
                version: 1,
            },
            origin: membership::ProjectionOrigin::Owner {
                issuer: ISSUER.into(),
                consent: Box::new(membership::OwnerConsent {
                    request_id: Uuid::now_v7(),
                    actor: self.owner,
                    identity: IdentityKey {
                        issuer: ISSUER.into(),
                        subject: "owner".into(),
                    },
                    member_version: 1,
                    membership_epoch: 1,
                    account_revision: 0,
                }),
            },
            after: None,
        }
    }

    async fn project(&self, input: SyncInput) -> membership::Progress {
        project(&self.server, self.organization, input, || async { Ok(()) })
            .await
            .unwrap()
    }

    async fn add_grant(&self, subject: &str) {
        let mut members = self
            .catalog
            .membership("team", "project")
            .await
            .unwrap()
            .members;
        members.push(RepositoryMember {
            subject: subject.into(),
            name: subject.into(),
            access: RepositoryAccess::Read,
        });
        self.catalog
            .set_members("team", "project", members, true)
            .await
            .unwrap();
    }

    async fn active(&self, person: Uuid) -> bool {
        self.server
            .cells()
            .unwrap()
            .query::<organization::GetMember>(
                Address::Organization(self.organization),
                None,
                MemberKey {
                    actor: self.owner,
                    member: person,
                },
            )
            .await
            .unwrap()
            .output
            .is_some_and(|member| member.active)
    }

    async fn revision(&self) -> u64 {
        self.server
            .cells()
            .unwrap()
            .query::<GetOrganization>(
                Address::Organization(self.organization),
                None,
                Caller { actor: self.owner },
            )
            .await
            .unwrap()
            .output
            .unwrap()
            .organization
            .version
    }

    async fn checked(&self, input: SyncInput) -> membership::Decision {
        let membership::CheckOutcome::Ready(decision) = self
            .server
            .cells()
            .unwrap()
            .query::<membership::Check>(Address::Organization(self.organization), None, input)
            .await
            .unwrap()
            .output
        else {
            panic!("managed frame is not ready")
        };
        *decision
    }

    async fn checkpoint(&self, decision: membership::Decision) -> ManagedProjectionDecision {
        let actors: Vec<_> = decision.departing().map(|person| person.actor).collect();
        let identities = self
            .server
            .cells()
            .unwrap()
            .query::<LookupIdentities>(Address::Directory, None, actors.clone())
            .await
            .unwrap()
            .output;
        let managed = ManagedProjectionDecision {
            initiator: ProvisioningInitiator {
                issuer: ISSUER.into(),
                group: decision.input.binding.group,
                generation: decision.input.binding.generation,
                projection_revision: decision.input.binding.revision,
            },
            decision,
            identities: actors
                .into_iter()
                .zip(identities)
                .map(|(actor, identity)| (actor, identity.unwrap()))
                .collect(),
        };
        let (document, _) = self.catalog.load().await.unwrap();
        self.catalog
            .prepare_managed_projection(
                self.organization,
                document.version,
                managed.clone(),
                &self.server.cancellation,
            )
            .await
            .unwrap();
        managed
    }
}

fn refresh(input: &SyncInput, members: Vec<Uuid>) -> SyncInput {
    let mut value = input.clone();
    value.binding.revision += 1;
    value.members = members;
    value.action = SyncAction::Refresh;
    value.origin = membership::ProjectionOrigin::Automatic {
        issuer: ISSUER.into(),
    };
    value.after = None;
    value
}

#[tokio::test(flavor = "multi_thread")]
async fn managed_retirement_recovers_exact_native_ack_and_replay_preserves_new_outside_grants() {
    for finalized in [false, true] {
        let mut f = Fixture::new().await;
        let outsider = f.register("managed-outsider").await;
        f.add_grant("managed-outsider").await;
        let link = f.group("Managed", vec![outsider]).await;
        let enrolled = f.project(link.clone()).await;
        let enrolled_grant = f
            .catalog
            .membership("team", "project")
            .await
            .unwrap()
            .members
            .iter()
            .any(|member| member.subject == "managed-outsider");
        let discovery = f
            .server
            .cells()
            .unwrap()
            .query::<Candidates>(
                Address::Directory,
                None,
                CandidateQuery {
                    actor: Some(outsider),
                    after: None,
                },
            )
            .await
            .unwrap()
            .output;
        let removal = refresh(&link, Vec::new());
        let managed = f.checkpoint(f.checked(removal.clone()).await).await;
        let prepared_active = f.active(outsider).await;
        let prepared_grants = f
            .catalog
            .membership("team", "project")
            .await
            .unwrap()
            .members;
        let finalized_checkpoint = if finalized {
            f.write::<membership::Finalize>(managed.decision.clone())
                .await;
            Some((
                !f.active(outsider).await,
                f.catalog
                    .load()
                    .await
                    .unwrap()
                    .0
                    .pending_membership_changes
                    .contains_key(&f.organization),
            ))
        } else {
            None
        };
        f.restart().await;
        recover(&f.server, f.organization).await.unwrap();
        let retired = !f.active(outsider).await;
        let settled = f.catalog.load().await.unwrap().0;
        let settled_pending = settled
            .pending_membership_changes
            .contains_key(&f.organization);
        f.add_grant("managed-outsider").await;
        let before = serde_json::to_vec(&f.catalog.load().await.unwrap().0).unwrap();
        let revision = f.revision().await;
        let replayed = f.project(removal).await;
        let after = serde_json::to_vec(&f.catalog.load().await.unwrap().0).unwrap();
        let replay_revision = f.revision().await;
        let retained = f
            .catalog
            .membership("team", "project")
            .await
            .unwrap()
            .members
            .iter()
            .any(|member| member.subject == "managed-outsider");
        f.close().await;
        assert_eq!(enrolled.outcome, SyncOutcome::Applied);
        assert!(enrolled_grant);
        assert!(finalized_checkpoint.is_none_or(|(inactive, pending)| inactive && pending));
        assert!(
            discovery
                .items
                .iter()
                .any(|candidate| candidate.organization == managed.decision.organization)
        );
        assert!(
            prepared_active
                && prepared_grants
                    .iter()
                    .all(|member| member.subject != "managed-outsider")
        );
        assert!(retired && !settled_pending);
        assert_eq!(replayed.outcome, SyncOutcome::Applied);
        assert!(retained && before == after && revision == replay_revision);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn source_cleanup_keeps_manual_owner_and_other_source_direct_grants() {
    let f = Fixture::new().await;
    let outsider = f.register("independent-source").await;
    f.add_grant("independent-source").await;
    let primary = f.group("Primary", vec![f.owner, f.person, outsider]).await;
    let secondary = f.group("Secondary", vec![outsider]).await;
    f.project(primary.clone()).await;
    f.project(secondary).await;
    let before = f
        .catalog
        .membership("team", "project")
        .await
        .unwrap()
        .members;
    f.project(refresh(&primary, Vec::new())).await;
    let after = f
        .catalog
        .membership("team", "project")
        .await
        .unwrap()
        .members;
    let active = f.active(f.owner).await && f.active(f.person).await && f.active(outsider).await;
    f.close().await;
    assert!(active && before == after);
}

#[tokio::test(flavor = "multi_thread")]
async fn conversion_hold_preserves_explicit_outside_grants_during_source_retirement() {
    let f = Fixture::new().await;
    let outsider = f.register("converted-source").await;
    f.add_grant("converted-source").await;
    let link = f.group("Converted", vec![outsider]).await;
    f.project(link.clone()).await;
    let departure = Departure {
        owner: f.owner,
        members: vec![DepartureMember {
            actor: outsider,
            version: 1,
        }],
        mode: DepartureMode::Convert,
    };
    // The real human native conversion creates the removal hold while its
    // explicit current outside grant remains independent of managed sources.
    f.write::<FinalizeDeparture>(departure).await;
    let checked = f.checked(refresh(&link, Vec::new())).await;
    let departing = checked.departing().count();
    let before = f
        .catalog
        .membership("team", "project")
        .await
        .unwrap()
        .members;
    f.project(checked.input).await;
    let after = f
        .catalog
        .membership("team", "project")
        .await
        .unwrap()
        .members;
    let inactive = !f.active(outsider).await;
    f.close().await;
    assert!(inactive && departing == 0 && before == after);
}
