use uuid::Uuid;

use super::{
    ApplyRetention, ApplyRetentionInput, Due, PreviewRetention, PreviewRetentionInput,
    RetentionCandidate, RetentionPolicy, SetRetentionPolicy, SetRetentionPolicyInput, take_batch,
};
use crate::cells::{
    Address, CellClient, MutationIdentity, Result,
    application::{Mutation, MutationResult, SqlValue, Transaction},
    package_registry::{
        CLASS, ConfigureRegistry, ConfigureRegistryInput, RegistryVisibility,
        artifacts::{
            ListPackageVersions, ListPackageVersionsInput, PublishPackageAsset,
            PublishPackageAssetInput, SetPackageTag, SetPackageTagInput, SetPackageYank,
            SetPackageYankInput,
        },
        blobs::BlobStorageKind,
    },
    package_registry_catalog::{
        ActivateRegistry, ActivateRegistryInput, BeginRetireRegistry, ClaimDueRetention,
        FinishRetireRegistry, NextRetentionDue, ReserveRegistry, ReserveRegistryInput,
        RetireRouteInput, ScheduleRetention,
    },
    runtime::{self, RunningCells},
};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// Moves a version's publication time the given number of days back.
pub(in crate::cells) struct BackdateVersion;

impl Mutation for BackdateVersion {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 991;
    type Input = (String, String, i64);
    type Output = ();

    fn execute(
        context: &mut Transaction<'_>,
        (package, version, days): Self::Input,
    ) -> Result<MutationResult<()>> {
        context.query(
            "UPDATE pkg_versions SET created_at_ms = created_at_ms - ?
             WHERE package = ? AND version = ?",
            &[
                SqlValue::Integer(days * DAY_MS),
                SqlValue::Text(package),
                SqlValue::Text(version),
            ],
        )?;
        Ok(MutationResult::Success(()))
    }
}

fn id() -> MutationIdentity {
    crate::app::mutation_identity().unwrap()
}

async fn node() -> (tempfile::TempDir, RunningCells) {
    let local = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = runtime::test_node(local.path(), listener.local_addr().unwrap()).await;
    (local, node)
}

async fn shutdown(node: RunningCells) {
    runtime::finish_shutdown(
        node.node
            .shutdown(cellule::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}

/// A registry of `ecosystem` holding `versions`, each published `days` ago.
async fn registry(client: &CellClient, ecosystem: &str, versions: &[(&str, &str, i64)]) -> Address {
    let registry_id = Uuid::now_v7();
    let addr = Address::PackageRegistry(registry_id);
    client.initialize(addr).await.unwrap();
    client
        .command::<ConfigureRegistry>(
            addr,
            id(),
            ConfigureRegistryInput {
                id: registry_id,
                owner: "acme".into(),
                slug: ecosystem.into(),
                ecosystem: ecosystem.into(),
                display_name: ecosystem.into(),
                description: String::new(),
                visibility: RegistryVisibility::Private,
                actor: "local".into(),
            },
        )
        .await
        .unwrap();
    for (package, version, days) in versions {
        client
            .command::<PublishPackageAsset>(
                addr,
                id(),
                PublishPackageAssetInput {
                    package: (*package).into(),
                    display_name: (*package).into(),
                    version: (*version).into(),
                    summary: String::new(),
                    description: String::new(),
                    license: None,
                    author: None,
                    homepage: None,
                    metadata_json: None,
                    filename: format!("{package}-{version}.tgz"),
                    digest: format!("sha256:{:064x}", Uuid::now_v7().as_u128()),
                    sha1: None,
                    sha512_sri: None,
                    md5: None,
                    media_type: "application/octet-stream".into(),
                    size: 10,
                    locator_id: Uuid::now_v7(),
                    storage_generation: 1,
                    storage_kind: BlobStorageKind::Whole,
                    asset_metadata_json: None,
                    tags: Vec::new(),
                    allow_multi_asset: false,
                    actor: "local".into(),
                },
            )
            .await
            .unwrap();
        client
            .command::<BackdateVersion>(addr, id(), ((*package).into(), (*version).into(), *days))
            .await
            .unwrap();
    }
    addr
}

async fn candidates(client: &CellClient, addr: Address, policy: RetentionPolicy) -> Vec<String> {
    client
        .query::<PreviewRetention>(
            addr,
            None,
            PreviewRetentionInput {
                policy: Some(policy),
                limit: 100,
            },
        )
        .await
        .unwrap()
        .output
        .versions
        .into_iter()
        .map(|candidate| format!("{}@{}", candidate.package, candidate.version))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn retention_selects_versions_beyond_the_newest_and_past_the_age() {
    let (_dir, node) = node().await;
    let addr = registry(
        &node.client,
        "npm",
        &[
            ("a", "1.0.0", 43),
            ("a", "2.0.0", 42),
            ("a", "3.0.0", 41),
            ("a", "4.0.0", 0),
            ("b", "1.0.0", 50),
            ("c", "1.0.0", 20),
            ("c", "2.0.0", 10),
            ("c", "3.0.0", 0),
        ],
    )
    .await;

    let due = candidates(
        &node.client,
        addr,
        RetentionPolicy {
            delete_after_days: 30,
            keep_latest: 2,
        },
    )
    .await;

    assert_eq!(due, ["a@1.0.0", "a@2.0.0"]);
    shutdown(node).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retention_keeps_tagged_versions() {
    let (_dir, node) = node().await;
    let addr = registry(
        &node.client,
        "npm",
        &[("a", "1.0.0", 3), ("a", "2.0.0", 2), ("a", "3.0.0", 1)],
    )
    .await;
    node.client
        .command::<SetPackageTag>(
            addr,
            id(),
            SetPackageTagInput {
                package: "a".into(),
                tag: "stable".into(),
                target_version: "1.0.0".into(),
                expected_revision: None,
                actor: "local".into(),
            },
        )
        .await
        .unwrap();

    let due = candidates(
        &node.client,
        addr,
        RetentionPolicy {
            delete_after_days: 0,
            keep_latest: 1,
        },
    )
    .await;

    assert_eq!(due, ["a@2.0.0"]);
    shutdown(node).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retention_ranks_yanked_versions_after_installable_ones() {
    let (_dir, node) = node().await;
    let addr = registry(
        &node.client,
        "npm",
        &[("a", "1.0.0", 3), ("a", "2.0.0", 2), ("a", "3.0.0", 1)],
    )
    .await;
    node.client
        .command::<SetPackageYank>(
            addr,
            id(),
            SetPackageYankInput {
                package: "a".into(),
                version: "3.0.0".into(),
                yanked: true,
                reason: None,
                actor: "local".into(),
            },
        )
        .await
        .unwrap();

    let due = candidates(
        &node.client,
        addr,
        RetentionPolicy {
            delete_after_days: 0,
            keep_latest: 1,
        },
    )
    .await;

    assert_eq!(due, ["a@1.0.0", "a@3.0.0"]);
    shutdown(node).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retention_removes_a_gem_release_with_all_its_platform_builds() {
    let (_dir, node) = node().await;
    let addr = registry(
        &node.client,
        "rubygems",
        &[
            ("native", "1.0.0", 40),
            ("native", "1.0.0-x86_64-linux", 39),
            ("native", "2.0.0", 35),
            ("native", "2.0.0-x86_64-linux", 34),
        ],
    )
    .await;

    let due = candidates(
        &node.client,
        addr,
        RetentionPolicy {
            delete_after_days: 30,
            keep_latest: 1,
        },
    )
    .await;

    assert_eq!(due, ["native@1.0.0", "native@1.0.0-x86_64-linux"]);
    shutdown(node).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retention_keeps_a_gem_release_until_its_newest_build_ages_out() {
    let (_dir, node) = node().await;
    let addr = registry(
        &node.client,
        "rubygems",
        &[
            ("native", "1.0.0", 40),
            ("native", "2.0.0", 35),
            ("native", "1.0.0-java", 5),
        ],
    )
    .await;

    let due = candidates(
        &node.client,
        addr,
        RetentionPolicy {
            delete_after_days: 30,
            keep_latest: 1,
        },
    )
    .await;

    assert_eq!(due, Vec::<String>::new());
    shutdown(node).await;
}

fn build(package: &str, release: &str, version: &str) -> Due {
    Due {
        release: release.into(),
        candidate: RetentionCandidate {
            package: package.into(),
            version: version.into(),
            created_at_ms: 0,
            size: 0,
        },
    }
}

fn batch(mut due: Vec<Due>, size: usize) -> (Vec<String>, bool) {
    let more = take_batch(&mut due, size);
    let versions = due
        .iter()
        .map(|due| format!("{}@{}", due.candidate.package, due.candidate.version))
        .collect();
    (versions, more)
}

#[test]
fn a_retention_batch_ends_before_a_release_it_would_split() {
    let due = vec![
        build("a", "1.0.0", "1.0.0"),
        build("b", "1.0.0", "1.0.0"),
        build("b", "1.0.0", "1.0.0-java"),
    ];

    assert_eq!(batch(due, 2), (vec!["a@1.0.0".to_owned()], true));
}

#[test]
fn a_release_larger_than_a_retention_batch_spans_batches() {
    let due = vec![
        build("b", "1.0.0", "1.0.0"),
        build("b", "1.0.0", "1.0.0-java"),
        build("b", "1.0.0", "1.0.0-x86_64-linux"),
    ];

    assert_eq!(
        batch(due, 2),
        (vec!["b@1.0.0".to_owned(), "b@1.0.0-java".to_owned()], true)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn applying_saved_retention_rules_removes_due_versions() {
    let (_dir, node) = node().await;
    let addr = registry(
        &node.client,
        "npm",
        &[("a", "1.0.0", 40), ("a", "2.0.0", 35), ("a", "3.0.0", 0)],
    )
    .await;
    node.client
        .command::<SetRetentionPolicy>(
            addr,
            id(),
            SetRetentionPolicyInput {
                expected_policy_revision: 1,
                retention: Some(RetentionPolicy {
                    delete_after_days: 30,
                    keep_latest: 1,
                }),
                actor: "local".into(),
            },
        )
        .await
        .unwrap();

    node.client
        .command::<ApplyRetention>(
            addr,
            id(),
            ApplyRetentionInput {
                actor: "retention".into(),
            },
        )
        .await
        .unwrap();
    let live: Vec<String> = node
        .client
        .query::<ListPackageVersions>(
            addr,
            None,
            ListPackageVersionsInput {
                package: "a".into(),
                after: None,
            },
        )
        .await
        .unwrap()
        .output
        .versions
        .into_iter()
        .map(|record| record.version)
        .collect();

    assert_eq!(live, ["3.0.0"]);
    shutdown(node).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_concurrent_sweep_cannot_immediately_undo_a_restore() {
    use crate::cells::package_registry::artifacts::{
        PackageVersionActionInput, RestorePackageVersion, SoftDeletePackageVersion,
    };
    let (_dir, node) = node().await;
    let client = &node.client;
    let addr = registry(client, "generic", &[("tool", "1", 40), ("tool", "2", 0)]).await;
    let policy = RetentionPolicy {
        delete_after_days: 0,
        keep_latest: 1,
    };
    client
        .command::<SetRetentionPolicy>(
            addr,
            id(),
            SetRetentionPolicyInput {
                expected_policy_revision: 1,
                retention: Some(policy),
                actor: "local".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(candidates(client, addr, policy).await, ["tool@1"]);
    let version = PackageVersionActionInput {
        package: "tool".into(),
        version: "1".into(),
        actor: "local".into(),
    };
    client
        .command::<SoftDeletePackageVersion>(addr, id(), version.clone())
        .await
        .unwrap();
    let (restored, sweep) = tokio::join!(
        client.command::<RestorePackageVersion>(addr, id(), version),
        client.command::<ApplyRetention>(
            addr,
            id(),
            ApplyRetentionInput {
                actor: "retention".into()
            }
        ),
    );
    restored.unwrap();
    assert_eq!(sweep.unwrap().output.removed, 0);
    let result = client
        .query::<ListPackageVersions>(
            addr,
            None,
            ListPackageVersionsInput {
                package: "tool".into(),
                after: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(result.output.versions.len(), 2);
    assert!(candidates(client, addr, policy).await.is_empty());
    shutdown(node).await;
}

async fn active_route(client: &CellClient) -> Uuid {
    let registry_id = Uuid::now_v7();
    client
        .command::<ReserveRegistry>(
            Address::PackageRegistryCatalog,
            id(),
            ReserveRegistryInput {
                owner: "acme".into(),
                slug: format!("npm-{}", registry_id.simple()),
                registry_id,
                ecosystem: "npm".into(),
                creation_request_id: Uuid::now_v7(),
            },
        )
        .await
        .unwrap();
    client
        .command::<ActivateRegistry>(
            Address::PackageRegistryCatalog,
            id(),
            ActivateRegistryInput {
                owner: "acme".into(),
                slug: format!("npm-{}", registry_id.simple()),
                registry_id,
            },
        )
        .await
        .unwrap();
    registry_id
}

#[tokio::test(flavor = "multi_thread")]
async fn due_registries_are_claimed_once_per_interval() {
    let (_dir, node) = node().await;
    let client = &node.client;
    client
        .initialize(Address::PackageRegistryCatalog)
        .await
        .unwrap();
    let mut enrolled = [Uuid::now_v7(), Uuid::now_v7()];
    for registry_id in enrolled {
        client
            .command::<ScheduleRetention>(Address::PackageRegistryCatalog, id(), registry_id)
            .await
            .unwrap();
    }
    let claim = || async {
        let mut claimed = client
            .command::<ClaimDueRetention>(Address::PackageRegistryCatalog, id(), 10)
            .await
            .unwrap()
            .output;
        claimed.sort();
        claimed
    };

    let claims = [claim().await, claim().await];

    enrolled.sort();
    assert_eq!(claims, [enrolled.to_vec(), Vec::new()]);
    shutdown(node).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retiring_a_registry_ends_its_retention_enrollment() {
    let (_dir, node) = node().await;
    let client = &node.client;
    client
        .initialize(Address::PackageRegistryCatalog)
        .await
        .unwrap();
    let registry_id = active_route(client).await;
    client
        .command::<ScheduleRetention>(Address::PackageRegistryCatalog, id(), registry_id)
        .await
        .unwrap();
    let retirement = RetireRouteInput {
        registry_id,
        retirement_request_id: Uuid::now_v7(),
    };
    client
        .command::<BeginRetireRegistry>(Address::PackageRegistryCatalog, id(), retirement.clone())
        .await
        .unwrap();
    client
        .command::<FinishRetireRegistry>(Address::PackageRegistryCatalog, id(), retirement)
        .await
        .unwrap();

    let next = client
        .query::<NextRetentionDue>(Address::PackageRegistryCatalog, None, ())
        .await
        .unwrap()
        .output;

    assert_eq!(next, None);
    shutdown(node).await;
}
