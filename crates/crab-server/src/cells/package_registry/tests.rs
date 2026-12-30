use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    CLASS, ConfigureRegistry, ConfigureRegistryInput, ListSummariesInput, RegistryVisibility,
    artifacts::{
        GetPackageDetail, GetPackageDetailInput, GetPackageUsage, ListPackageFiles,
        ListPackageFilesInput, ListPackageNames, ListPackageSummaries, ListPackageTags,
        ListPackageTagsInput, ListPackageVersions, ListPackageVersionsInput, ListRegistryVersions,
        ListRegistryVersionsInput, ListVersionFiles, ListVersionFilesInput, ListVersionSummaries,
        ListVersionSummariesInput, PackageVersionActionInput, PublishPackageAsset,
        PublishPackageAssetInput, PublishPackageOutcome, ResolvePackageAsset,
        ResolvePackageAssetInput, SetPackageTag, SetPackageTagInput, SetPackageYank,
        SetPackageYankInput, SetPackageYankOutcome, SoftDeletePackageVersion,
    },
    blobs::{
        BlobStorageKind, CommitDirectBlob, CommitDirectBlobInput, GetRepoBlob, GetRepoBlobInput,
    },
    manifests::{
        ChildKind, DeleteManifestOrTag, DeleteManifestOrTagInput, DeleteOutcome, GetImageUsage,
        ListImageSummaries, ManifestEdgeInput, PutManifest, PutManifestInput, PutManifestOutcome,
        ResolveManifest, ResolveManifestInput, RestoreManifest, RestoreManifestInput,
        RestoreOutcome, SetAliasOutcome, SetTagAlias, SetTagAliasInput,
    },
    tokens::{
        CreateToken, CreateTokenInput, RevokeToken, RevokeTokenInput, TokenScope, VerifyToken,
        VerifyTokenInput,
    },
    uploads::{
        AppendPartOutcome, AppendUploadPart, AppendUploadPartInput, CompleteUpload,
        CompleteUploadInput, CompleteUploadOutcome, StartUpload, StartUploadInput,
    },
};
use crate::cells::{
    Address, MutationIdentity, Result,
    application::{Mutation, MutationResult, SqlValue, Transaction},
    package_registry_catalog::{
        ActivateRegistry, ActivateRegistryInput, BeginRetireRegistry, FinishRetireRegistry,
        ListOwnerRegistries, ListOwnerRegistriesInput, ReserveOutcome, ReserveRegistry,
        ReserveRegistryInput, ResolveRegistry, ResolveRegistryInput, RetireRouteInput, RouteState,
        RouteTransitionOutcome,
    },
    runtime,
};

fn id() -> MutationIdentity {
    crate::app::mutation_identity().unwrap()
}

/// Moves an upload session's expiry back to its creation time.
pub(crate) struct ExpireUpload;

impl Mutation for ExpireUpload {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 990;
    type Input = Uuid;
    type Output = ();

    fn execute(context: &mut Transaction<'_>, upload_id: Uuid) -> Result<MutationResult<()>> {
        context.query(
            "UPDATE oci_uploads SET expires_at_ms = created_at_ms WHERE upload_id = ?",
            &[SqlValue::Blob(upload_id.as_bytes().to_vec())],
        )?;
        Ok(MutationResult::Success(()))
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) enum StateIndexProbe {
    /// Leaves the registry as one created before the index.
    Drop,
    /// Simulates an existing registry before cursor and recovery support.
    DropRegistryAdditions,
    RegistryAdditions,
    /// Plans a join from tags to live versions.
    PlanTagJoin,
}

/// Drops `pkg_versions_state`, or reports how a tag join would use it.
pub(super) struct InspectStateIndex;

impl Mutation for InspectStateIndex {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 992;
    type Input = StateIndexProbe;
    type Output = Vec<String>;

    fn execute(
        context: &mut Transaction<'_>,
        probe: StateIndexProbe,
    ) -> Result<MutationResult<Vec<String>>> {
        let plans = match probe {
            StateIndexProbe::Drop => {
                context.install_schema("DROP INDEX pkg_versions_state;")?;
                Vec::new()
            }
            StateIndexProbe::DropRegistryAdditions => {
                context.install_schema(
                    "DROP INDEX registry_tokens_by_creation;
                    DROP INDEX pkg_versions_deleted;
                    DROP INDEX oci_manifests_deleted;
                    ALTER TABLE registry_metadata DROP COLUMN writes_paused;
                    DROP TABLE pkg_restores;",
                )?;
                Vec::new()
            }
            StateIndexProbe::RegistryAdditions => context
                .query(
                    "SELECT name FROM sqlite_master WHERE name IN (
                    'registry_tokens_by_creation', 'pkg_versions_deleted',
                    'oci_manifests_deleted', 'pkg_restores') ORDER BY name",
                    &[],
                )?
                .rows
                .iter()
                .map(|row| super::req_text(&row[0]))
                .collect::<Result<_>>()?,
            StateIndexProbe::PlanTagJoin => context
                .query(
                    "EXPLAIN QUERY PLAN
                     SELECT t.tag FROM pkg_tags t
                     JOIN pkg_versions v ON v.package = t.package AND v.version = t.version
                     WHERE t.package = 'crab' AND v.deleted_at_ms IS NULL",
                    &[],
                )?
                .rows
                .iter()
                .map(|row| super::req_text(&row[3]))
                .collect::<Result<_>>()?,
        };
        Ok(MutationResult::Success(plans))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn starting_an_upload_reclaims_parts_of_expired_sessions() {
    let local = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = runtime::test_node(local.path(), listener.local_addr().unwrap()).await;
    let client = &node.client;
    let reg_id = Uuid::now_v7();
    let addr = Address::PackageRegistry(reg_id);
    client.initialize(addr).await.unwrap();
    client
        .command::<ConfigureRegistry>(
            addr,
            id(),
            ConfigureRegistryInput {
                id: reg_id,
                owner: "acme".into(),
                slug: "oci".into(),
                ecosystem: "oci".into(),
                display_name: "OCI".into(),
                description: String::new(),
                visibility: RegistryVisibility::Private,
                actor: "local".into(),
            },
        )
        .await
        .unwrap();
    let start = || async {
        client
            .command::<StartUpload>(
                addr,
                id(),
                StartUploadInput {
                    upload_id: Uuid::now_v7(),
                    image: "app".into(),
                    actor: "local".into(),
                },
            )
            .await
            .unwrap()
            .output
    };
    let abandoned = start().await.upload.upload_id;
    client
        .command::<AppendUploadPart>(
            addr,
            id(),
            AppendUploadPartInput {
                upload_id: abandoned,
                image: "app".into(),
                expected_offset: 0,
                length: 4,
                object_key: "abandoned-part".into(),
                sha256: "aa".repeat(32),
            },
        )
        .await
        .unwrap();
    client
        .command::<ExpireUpload>(addr, id(), abandoned)
        .await
        .unwrap();

    let reclaimed = [start().await, start().await].map(|started| started.expired_part_keys);

    assert_eq!(reclaimed, [vec!["abandoned-part".to_owned()], Vec::new()]);
    runtime::finish_shutdown(
        node.node
            .shutdown(cellule::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn catalog_two_phase_reservation_retirement_and_reuse() {
    let local = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = runtime::test_node(local.path(), listener.local_addr().unwrap()).await;
    let client = &node.client;

    client
        .initialize(Address::PackageRegistryCatalog)
        .await
        .unwrap();

    let reg_id = Uuid::now_v7();
    let req_id = Uuid::now_v7();
    let res = client
        .command::<ReserveRegistry>(
            Address::PackageRegistryCatalog,
            id(),
            ReserveRegistryInput {
                owner: "acme".into(),
                slug: "oci".into(),
                registry_id: reg_id,
                ecosystem: "oci".into(),
                creation_request_id: req_id,
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(res, ReserveOutcome::Reserved(r) if r.state == RouteState::Reserved));

    // Not resolved until activated.
    let unresolved = client
        .query::<ResolveRegistry>(
            Address::PackageRegistryCatalog,
            None,
            ResolveRegistryInput {
                owner: "acme".into(),
                slug: "oci".into(),
            },
        )
        .await
        .unwrap()
        .output;
    assert!(unresolved.is_none());

    let act = client
        .command::<ActivateRegistry>(
            Address::PackageRegistryCatalog,
            id(),
            ActivateRegistryInput {
                owner: "acme".into(),
                slug: "oci".into(),
                registry_id: reg_id,
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(act, RouteTransitionOutcome::Updated(r) if r.state == RouteState::Active));

    let listed = client
        .query::<ListOwnerRegistries>(
            Address::PackageRegistryCatalog,
            None,
            ListOwnerRegistriesInput {
                owner: "acme".into(),
                after_slug: None,
                ecosystem: None,
                prefix: String::new(),
                limit: 10,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(listed.items.len(), 1);

    let retire_id = Uuid::now_v7();
    let _ = client
        .command::<BeginRetireRegistry>(
            Address::PackageRegistryCatalog,
            id(),
            RetireRouteInput {
                registry_id: reg_id,
                retirement_request_id: retire_id,
            },
        )
        .await
        .unwrap();
    let _ = client
        .command::<FinishRetireRegistry>(
            Address::PackageRegistryCatalog,
            id(),
            RetireRouteInput {
                registry_id: reg_id,
                retirement_request_id: retire_id,
            },
        )
        .await
        .unwrap();

    // Slug can be re-reserved once retired.
    let reg_id_2 = Uuid::now_v7();
    let res2 = client
        .command::<ReserveRegistry>(
            Address::PackageRegistryCatalog,
            id(),
            ReserveRegistryInput {
                owner: "acme".into(),
                slug: "oci".into(),
                registry_id: reg_id_2,
                ecosystem: "oci".into(),
                creation_request_id: Uuid::now_v7(),
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(res2, ReserveOutcome::Reserved(r) if r.registry_id == reg_id_2));

    runtime::finish_shutdown(
        node.node
            .shutdown(cellule::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn registry_cell_enforces_upload_offsets_dependencies_tokens_and_restore() {
    let local = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = runtime::test_node(local.path(), listener.local_addr().unwrap()).await;
    let client = &node.client;

    let reg_id = Uuid::now_v7();
    let addr = Address::PackageRegistry(reg_id);
    client.initialize(addr).await.unwrap();
    client
        .command::<ConfigureRegistry>(
            addr,
            id(),
            ConfigureRegistryInput {
                id: reg_id,
                owner: "acme".into(),
                slug: "oci".into(),
                ecosystem: "oci".into(),
                display_name: "OCI".into(),
                description: String::new(),
                visibility: RegistryVisibility::Private,
                actor: "local".into(),
            },
        )
        .await
        .unwrap();

    // Token creation, verification, and revocation.
    let tok_id = Uuid::now_v7();
    let digest = [7_u8; 32];
    client
        .command::<CreateToken>(
            addr,
            id(),
            CreateTokenInput {
                token_id: tok_id,
                name: "ci".into(),
                scope: TokenScope::Write,
                secret_digest: digest,
                created_by: "local".into(),
                expires_at_ms: None,
            },
        )
        .await
        .unwrap();
    assert!(
        client
            .query::<VerifyToken>(
                addr,
                None,
                VerifyTokenInput {
                    token_id: tok_id,
                    secret_digest: digest,
                },
            )
            .await
            .unwrap()
            .output
            .is_some()
    );
    client
        .command::<RevokeToken>(
            addr,
            id(),
            RevokeTokenInput {
                token_id: tok_id,
                actor: "local".into(),
            },
        )
        .await
        .unwrap();
    assert!(
        client
            .query::<VerifyToken>(
                addr,
                None,
                VerifyTokenInput {
                    token_id: tok_id,
                    secret_digest: digest,
                },
            )
            .await
            .unwrap()
            .output
            .is_none()
    );

    let original = client
        .query::<super::tokens::ListTokensV1>(addr, None, ())
        .await
        .unwrap()
        .output;
    let paged = client
        .query::<super::tokens::ListTokens>(
            addr,
            None,
            super::tokens::ListTokensInput {
                before: None,
                limit: 20,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(original, paged.tokens);
    assert!(original[0].revoked_at_ms.is_some());
    let denied = client
        .command::<CommitDirectBlob>(
            addr,
            id(),
            CommitDirectBlobInput {
                image: "app".into(),
                digest: format!("sha256:{}", "ab".repeat(32)),
                size: 32,
                locator_id: Uuid::now_v7(),
                storage_kind: BlobStorageKind::Whole,
                actor: format!("token:{tok_id}"),
            },
        )
        .await;
    assert!(matches!(denied, Err(crate::cells::Error::AccessDenied)));

    // Upload offset tracking and mismatch rejection.
    let upload_id = Uuid::now_v7();
    client
        .command::<StartUpload>(
            addr,
            id(),
            StartUploadInput {
                upload_id,
                image: "app".into(),
                actor: "local".into(),
            },
        )
        .await
        .unwrap();
    let mismatch = client
        .command::<AppendUploadPart>(
            addr,
            id(),
            AppendUploadPartInput {
                upload_id,
                image: "app".into(),
                expected_offset: 5,
                length: 4,
                object_key: "k0".into(),
                sha256: "aa".repeat(32),
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(
        mismatch,
        AppendPartOutcome::OffsetMismatch {
            committed_offset: 0
        }
    ));
    let ok_part = client
        .command::<AppendUploadPart>(
            addr,
            id(),
            AppendUploadPartInput {
                upload_id,
                image: "app".into(),
                expected_offset: 0,
                length: 10,
                object_key: "k0".into(),
                sha256: "aa".repeat(32),
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(ok_part, AppendPartOutcome::Appended(u) if u.committed_offset == 10));

    let layer_digest = format!("sha256:{}", "b".repeat(64));
    let stale = client
        .command::<CompleteUpload>(
            addr,
            id(),
            CompleteUploadInput {
                upload_id,
                expected_revision: 1,
                image: "app".into(),
                digest: layer_digest.clone(),
                size: 10,
                locator_id: Uuid::now_v7(),
                storage_kind: Default::default(),
                actor: "local".into(),
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(
        stale,
        CompleteUploadOutcome::Changed {
            committed_offset: 10
        }
    );
    let done = client
        .command::<CompleteUpload>(
            addr,
            id(),
            CompleteUploadInput {
                expected_revision: 2,
                upload_id,
                image: "app".into(),
                digest: layer_digest.clone(),
                size: 10,
                locator_id: Uuid::now_v7(),
                storage_kind: Default::default(),
                actor: "local".into(),
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(
        done,
        CompleteUploadOutcome::Completed {
            reused_existing_blob: false,
            ..
        }
    ));

    // Blob is visible to "app" but not "other".
    assert!(
        client
            .query::<GetRepoBlob>(
                addr,
                None,
                GetRepoBlobInput {
                    image: "other".into(),
                    digest: layer_digest.clone(),
                },
            )
            .await
            .unwrap()
            .output
            .is_none()
    );

    // Manifest referencing missing config is rejected; after committing config it succeeds.
    let cfg_digest = format!("sha256:{}", "c".repeat(64));
    let m_digest = format!("sha256:{}", "d".repeat(64));
    let put_missing = client
        .command::<PutManifest>(
            addr,
            id(),
            PutManifestInput {
                image: "app".into(),
                digest: m_digest.clone(),
                tag: Some("v1".into()),
                publication_id: Uuid::now_v7(),
                media_type: "application/vnd.oci.image.manifest.v1+json".into(),
                artifact_type: None,
                subject_digest: None,
                size: 128,
                locator_id: Uuid::now_v7(),
                config_digest: Some(cfg_digest.clone()),
                annotations_json: None,
                edges: vec![
                    ManifestEdgeInput {
                        child_kind: ChildKind::Config,
                        child_digest: cfg_digest.clone(),
                        media_type: "application/vnd.oci.image.config.v1+json".into(),
                        size: 2,
                        platform_json: None,
                    },
                    ManifestEdgeInput {
                        child_kind: ChildKind::Layer,
                        child_digest: layer_digest.clone(),
                        media_type: "application/vnd.oci.image.layer.v1.tar".into(),
                        size: 10,
                        platform_json: None,
                    },
                ],
                actor: "local".into(),
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(
        put_missing,
        PutManifestOutcome::MissingDependency { .. }
    ));

    client
        .command::<CommitDirectBlob>(
            addr,
            id(),
            CommitDirectBlobInput {
                image: "app".into(),
                digest: cfg_digest.clone(),
                size: 2,
                locator_id: Uuid::now_v7(),
                storage_kind: Default::default(),
                actor: "local".into(),
            },
        )
        .await
        .unwrap();

    let put_ok = client
        .command::<PutManifest>(
            addr,
            id(),
            PutManifestInput {
                image: "app".into(),
                digest: m_digest.clone(),
                tag: Some("v1".into()),
                publication_id: Uuid::now_v7(),
                media_type: "application/vnd.oci.image.manifest.v1+json".into(),
                artifact_type: None,
                subject_digest: None,
                size: 128,
                locator_id: Uuid::now_v7(),
                config_digest: Some(cfg_digest.clone()),
                annotations_json: None,
                edges: vec![
                    ManifestEdgeInput {
                        child_kind: ChildKind::Config,
                        child_digest: cfg_digest,
                        media_type: "application/vnd.oci.image.config.v1+json".into(),
                        size: 2,
                        platform_json: None,
                    },
                    ManifestEdgeInput {
                        child_kind: ChildKind::Layer,
                        child_digest: layer_digest,
                        media_type: "application/vnd.oci.image.layer.v1.tar".into(),
                        size: 10,
                        platform_json: None,
                    },
                ],
                actor: "local".into(),
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(put_ok, PutManifestOutcome::Committed { .. }));

    // CAS tag update + delete + restore.
    let cas = client
        .command::<SetTagAlias>(
            addr,
            id(),
            SetTagAliasInput {
                image: "app".into(),
                tag: "v1".into(),
                target_digest: m_digest.clone(),
                expected_revision: 1,
                actor: "local".into(),
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(cas, SetAliasOutcome::Updated { revision: 2, .. }));

    let del = client
        .command::<DeleteManifestOrTag>(
            addr,
            id(),
            DeleteManifestOrTagInput {
                image: "app".into(),
                reference: m_digest.clone(),
                actor: "local".into(),
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(del, DeleteOutcome::Deleted);
    assert!(
        client
            .query::<ResolveManifest>(
                addr,
                None,
                ResolveManifestInput {
                    image: "app".into(),
                    reference: m_digest.clone(),
                },
            )
            .await
            .unwrap()
            .output
            .is_none()
    );

    let restored = client
        .command::<RestoreManifest>(
            addr,
            id(),
            RestoreManifestInput {
                image: "app".into(),
                digest: m_digest.clone(),
                actor: "local".into(),
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(restored, RestoreOutcome::Restored(_)));

    runtime::finish_shutdown(
        node.node
            .shutdown(cellule::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}

/// A test node holding one registry of `ecosystem`, with `assets` published
/// in order.
async fn registry_with(
    ecosystem: &str,
    assets: Vec<PublishPackageAssetInput>,
) -> (tempfile::TempDir, runtime::RunningCells, Address) {
    let local = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = runtime::test_node(local.path(), listener.local_addr().unwrap()).await;
    let reg_id = Uuid::now_v7();
    let addr = Address::PackageRegistry(reg_id);
    node.client.initialize(addr).await.unwrap();
    node.client
        .command::<ConfigureRegistry>(
            addr,
            id(),
            ConfigureRegistryInput {
                id: reg_id,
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
    for asset in assets {
        node.client
            .command::<PublishPackageAsset>(addr, id(), asset)
            .await
            .unwrap();
    }
    (local, node, addr)
}

/// A version of `package` with one asset and no metadata.
fn asset(package: &str, version: &str) -> PublishPackageAssetInput {
    PublishPackageAssetInput {
        package: package.into(),
        display_name: package.into(),
        version: version.into(),
        summary: String::new(),
        description: String::new(),
        license: None,
        author: None,
        homepage: None,
        metadata_json: None,
        filename: format!("{package}-{version}"),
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
    }
}

async fn shutdown(node: runtime::RunningCells) {
    runtime::finish_shutdown(
        node.node
            .shutdown(cellule::sdk::ShutdownMode::Preserve)
            .await
            .unwrap(),
    )
    .unwrap();
}

/// Rows within the SQL budget whose escaped text fills a page on its own
/// still page through, one row at a time.
#[tokio::test(flavor = "multi_thread")]
async fn version_pages_stay_within_the_reply_limit() {
    // A control character takes six bytes once escaped in a reply, so each
    // version encodes to just under its limit.
    let description = "\u{1}".repeat(170_000);
    let assets = ["1.0.0", "2.0.0", "3.0.0"].map(|version| PublishPackageAssetInput {
        description: description.clone(),
        ..asset("crab.lib", version)
    });
    let (_local, node, addr) = registry_with("nuget", assets.into()).await;

    let mut pages = Vec::new();
    let mut after = None;
    loop {
        let page = node
            .client
            .query::<ListPackageVersions>(
                addr,
                None,
                ListPackageVersionsInput {
                    package: "crab.lib".into(),
                    after,
                },
            )
            .await
            .unwrap()
            .output;
        let versions: Vec<String> = page
            .versions
            .into_iter()
            .map(|record| record.version)
            .collect();
        after = versions.last().cloned();
        pages.push(versions);
        if !page.more {
            break;
        }
    }
    assert_eq!(pages, [["1.0.0"], ["2.0.0"], ["3.0.0"]]);
    shutdown(node).await;
}

/// Index pages cover every version, of the whole registry or of one package,
/// even when each row's escaped metadata fills a page on its own.
#[tokio::test(flavor = "multi_thread")]
async fn index_pages_cover_every_version_within_the_reply_limit() {
    // A control character takes six bytes once escaped in a reply, so each
    // version encodes to just under its limit.
    let metadata = "\u{1}".repeat(170_000);
    let assets = [
        ("crab_a", "1.0.0"),
        ("crab_a", "2.0.0"),
        ("crab_b", "1.0.0"),
    ]
    .map(|(package, version)| PublishPackageAssetInput {
        metadata_json: Some(metadata.clone()),
        ..asset(package, version)
    });
    let (_local, node, addr) = registry_with("rubygems", assets.into()).await;

    let mut listed = Vec::new();
    for package in [None, Some("crab_a")] {
        let mut pages = Vec::new();
        let mut after = None;
        loop {
            let page = node
                .client
                .query::<ListRegistryVersions>(
                    addr,
                    None,
                    ListRegistryVersionsInput {
                        package: package.map(str::to_owned),
                        after,
                    },
                )
                .await
                .unwrap()
                .output;
            pages.push(
                page.versions
                    .iter()
                    .map(|version| format!("{} {}", version.package, version.version))
                    .collect::<Vec<_>>(),
            );
            after = page.next;
            if after.is_none() {
                break;
            }
        }
        listed.push(pages);
    }
    assert_eq!(
        listed,
        [
            vec![
                vec!["crab_a 1.0.0"],
                vec!["crab_a 2.0.0"],
                vec!["crab_b 1.0.0"]
            ],
            vec![vec!["crab_a 1.0.0"], vec!["crab_a 2.0.0"]],
        ]
    );
    shutdown(node).await;
}

/// File pages cover every file, of a package or of one version, even when a
/// few files' escaped names fill a reply.
#[tokio::test(flavor = "multi_thread")]
async fn file_pages_cover_every_file_within_the_reply_limit() {
    // A control character takes six bytes once escaped in a reply.
    let padding = "\u{1}".repeat(40_000);
    let assets = ["1.0.0", "2.0.0"]
        .into_iter()
        .flat_map(|version| (0..5).map(move |file| (version, file)))
        .map(|(version, file)| PublishPackageAssetInput {
            filename: format!("{file}{padding}"),
            allow_multi_asset: true,
            ..asset("crab", version)
        })
        .collect();
    let (_local, node, addr) = registry_with("maven", assets).await;

    let mut listed = Vec::new();
    for version in [None, Some("2.0.0")] {
        let mut pages = Vec::new();
        let mut after = None;
        loop {
            let page = node
                .client
                .query::<ListPackageFiles>(
                    addr,
                    None,
                    ListPackageFilesInput {
                        package: "crab".into(),
                        version: version.map(str::to_owned),
                        after,
                    },
                )
                .await
                .unwrap()
                .output;
            after = page
                .files
                .last()
                .map(|file| (file.version.clone(), file.filename.clone()));
            pages.push(
                page.files
                    .iter()
                    .map(|file| format!("{} {}", file.version, &file.filename[..1]))
                    .collect::<Vec<_>>(),
            );
            if !page.more {
                break;
            }
        }
        listed.push(pages);
    }
    assert_eq!(
        listed,
        [
            vec![
                vec!["1.0.0 0", "1.0.0 1", "1.0.0 2", "1.0.0 3"],
                vec!["1.0.0 4", "2.0.0 0", "2.0.0 1", "2.0.0 2"],
                vec!["2.0.0 3", "2.0.0 4"],
            ],
            vec![
                vec!["2.0.0 0", "2.0.0 1", "2.0.0 2", "2.0.0 3"],
                vec!["2.0.0 4"],
            ],
        ]
    );
    shutdown(node).await;
}

/// Publication refuses a version or a file whose record would not fit one
/// index page, and keeps nothing of it.
#[tokio::test(flavor = "multi_thread")]
async fn publication_refuses_records_that_would_overflow_an_index_page() {
    let (_local, node, addr) = registry_with("npm", Vec::new()).await;
    // A control character takes six bytes once escaped in a reply.
    let oversized = [
        PublishPackageAssetInput {
            metadata_json: Some("\u{1}".repeat(180_000)),
            ..asset("crab", "1.0.0")
        },
        PublishPackageAssetInput {
            filename: "\u{1}".repeat(50_000),
            ..asset("crab", "1.0.0")
        },
    ];
    let mut outcomes = Vec::new();
    for input in oversized {
        let outcome = node
            .client
            .command::<PublishPackageAsset>(addr, id(), input)
            .await
            .unwrap()
            .output;
        outcomes.push(outcome);
    }
    let stored = node
        .client
        .query::<ListRegistryVersions>(
            addr,
            None,
            ListRegistryVersionsInput {
                package: None,
                after: None,
            },
        )
        .await
        .unwrap()
        .output
        .versions;
    assert_eq!(
        (outcomes, stored),
        (vec![PublishPackageOutcome::TooLarge; 2], Vec::new())
    );
    shutdown(node).await;
}

/// A registry created before `pkg_versions_state` gains it on its next
/// request, and a tag join then reads it instead of whole version rows.
#[tokio::test(flavor = "multi_thread")]
async fn older_registries_gain_the_version_state_index() {
    let (_local, node, addr) = registry_with("npm", vec![asset("crab", "1.0.0")]).await;
    node.client
        .command::<InspectStateIndex>(addr, id(), StateIndexProbe::Drop)
        .await
        .unwrap();
    let plans = node
        .client
        .command::<InspectStateIndex>(addr, id(), StateIndexProbe::PlanTagJoin)
        .await
        .unwrap()
        .output;
    assert!(
        plans
            .iter()
            .any(|plan| plan.contains("COVERING INDEX pkg_versions_state")),
        "{plans:?}"
    );
    shutdown(node).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn opening_an_existing_registry_adds_recovery_state_without_republishing() {
    let original = asset("tool", "1");
    let (local, node, addr) = registry_with("generic", vec![original.clone()]).await;
    node.client
        .command::<InspectStateIndex>(addr, id(), StateIndexProbe::DropRegistryAdditions)
        .await
        .unwrap();
    shutdown(node).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = runtime::test_node(local.path(), listener.local_addr().unwrap()).await;
    let additions = node
        .client
        .command::<InspectStateIndex>(addr, id(), StateIndexProbe::RegistryAdditions)
        .await
        .unwrap()
        .output;
    assert_eq!(
        additions,
        [
            "oci_manifests_deleted",
            "pkg_restores",
            "pkg_versions_deleted",
            "registry_tokens_by_creation"
        ]
    );
    let restored = node
        .client
        .query::<ResolvePackageAsset>(
            addr,
            None,
            ResolvePackageAssetInput {
                package: Some(original.package),
                version: Some(original.version),
                filename: Some(original.filename),
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(restored.blob.locator_id, original.locator_id);
    shutdown(node).await;
}

/// A yank reason cannot grow a version past what one index page holds.
#[tokio::test(flavor = "multi_thread")]
async fn yanking_refuses_a_reason_that_would_overflow_an_index_page() {
    let (_local, node, addr) = registry_with("npm", vec![asset("crab", "1.0.0")]).await;
    let result = node
        .client
        .command::<SetPackageYank>(
            addr,
            id(),
            SetPackageYankInput {
                package: "crab".into(),
                version: "1.0.0".into(),
                yanked: true,
                // A control character takes six bytes once escaped in a reply.
                reason: Some("\u{1}".repeat(180_000)),
                actor: "local".into(),
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(result, SetPackageYankOutcome::TooLarge);
    shutdown(node).await;
}

/// RubyGems downloads name a gem by file name alone, so a second gem cannot
/// publish a file name that another gem holds.
#[tokio::test(flavor = "multi_thread")]
async fn rubygems_refuses_a_file_name_another_gem_publishes() {
    // `a-1-2.gem` reads as gem `a-1` at 2 or as gem `a` at 1-2.
    let first = PublishPackageAssetInput {
        filename: "a-1-2.gem".into(),
        ..asset("a-1", "2")
    };
    let (_local, node, addr) = registry_with("rubygems", vec![first]).await;
    let outcome = node
        .client
        .command::<PublishPackageAsset>(
            addr,
            id(),
            PublishPackageAssetInput {
                filename: "a-1-2.gem".into(),
                ..asset("a", "1-2")
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(
        outcome,
        PublishPackageOutcome::FilenameTaken {
            package: "a-1".into()
        }
    );
    shutdown(node).await;
}

/// An asset lookup finds a file by any combination of package, version and
/// file name, taking a version's first file when no name is given.
#[tokio::test(flavor = "multi_thread")]
async fn asset_lookups_match_any_combination_of_keys() {
    let assets = vec![
        PublishPackageAssetInput {
            filename: "b.crate".into(),
            allow_multi_asset: true,
            ..asset("crab", "1.0.0")
        },
        PublishPackageAssetInput {
            filename: "a.crate".into(),
            allow_multi_asset: true,
            ..asset("crab", "1.0.0")
        },
        PublishPackageAssetInput {
            filename: "c.gem".into(),
            ..asset("crab", "2.0.0")
        },
    ];
    let (_local, node, addr) = registry_with("cargo", assets).await;
    let lookups = [
        (None, None, Some("c.gem")),
        (Some("crab"), Some("1.0.0"), None),
        (Some("crab"), None, Some("b.crate")),
        (None, None, Some("missing.gem")),
    ];
    let mut found = Vec::new();
    for (package, version, filename) in lookups {
        let resolved = node
            .client
            .query::<ResolvePackageAsset>(
                addr,
                None,
                ResolvePackageAssetInput {
                    package: package.map(str::to_owned),
                    version: version.map(str::to_owned),
                    filename: filename.map(str::to_owned),
                },
            )
            .await
            .unwrap()
            .output;
        found.push(
            resolved
                .map(|resolved| format!("{} {}", resolved.asset.version, resolved.asset.filename)),
        );
    }
    assert_eq!(
        found,
        [
            Some("2.0.0 c.gem".to_owned()),
            Some("1.0.0 a.crate".to_owned()),
            Some("1.0.0 b.crate".to_owned()),
            None,
        ]
    );
    shutdown(node).await;
}

async fn soft_delete(node: &runtime::RunningCells, addr: Address, version: &str) {
    node.client
        .command::<SoftDeletePackageVersion>(
            addr,
            id(),
            PackageVersionActionInput {
                package: "crab".into(),
                version: version.into(),
                actor: "local".into(),
            },
        )
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn deleted_versions_page_across_the_last_live_release() {
    let versions: Vec<_> = (0..55).map(|n| format!("1.0.{n:03}")).collect();
    let assets = versions.iter().map(|v| asset("crab", v)).collect();
    let (local, node, addr) = registry_with("generic", assets).await;
    for version in &versions {
        soft_delete(&node, addr, version).await;
    }
    shutdown(node).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = runtime::test_node(local.path(), listener.local_addr().unwrap()).await;
    let mut before = None;
    let mut listed = Vec::new();
    loop {
        let page = node
            .client
            .query::<super::deleted::ListDeleted>(addr, None, before)
            .await
            .unwrap()
            .output;
        let last = page.items.last().unwrap();
        before = Some((
            last.deleted_at_ms as i64,
            last.package.clone(),
            last.version.clone(),
        ));
        listed.extend(page.items.into_iter().map(|item| item.version));
        if !page.more {
            break;
        }
    }
    assert_eq!(listed, versions.into_iter().rev().collect::<Vec<_>>());
    shutdown(node).await;
}

/// The package page lists every version, newest first and deleted ones
/// included, a page at a time.
#[tokio::test(flavor = "multi_thread")]
async fn version_summaries_list_every_version_newest_first() {
    let assets = (0..205)
        .map(|n| asset("crab", &format!("1.0.{n:03}")))
        .collect();
    let (_local, node, addr) = registry_with("npm", assets).await;
    soft_delete(&node, addr, "1.0.150").await;

    let mut pages = Vec::new();
    let mut before = None;
    loop {
        let page = node
            .client
            .query::<ListVersionSummaries>(
                addr,
                None,
                ListVersionSummariesInput {
                    package: "crab".into(),
                    before,
                },
            )
            .await
            .unwrap()
            .output;
        before = page
            .versions
            .last()
            .map(|version| (version.created_at_ms, version.version.clone()));
        pages.push(page.versions);
        if !page.more {
            break;
        }
    }
    let sizes: Vec<usize> = pages.iter().map(Vec::len).collect();
    let listed: Vec<String> = pages
        .iter()
        .flatten()
        .map(|version| {
            let deleted = if version.deleted_at_ms.is_some() {
                " deleted"
            } else {
                ""
            };
            format!("{} {}{deleted}", version.version, version.asset_count)
        })
        .collect();
    let expected: Vec<String> = (0..205)
        .rev()
        .map(|n| format!("1.0.{n:03} 1{}", if n == 150 { " deleted" } else { "" }))
        .collect();
    assert_eq!((sizes, listed), (vec![100, 100, 5], expected));
    shutdown(node).await;
}

/// The package page describes the chosen version, deleted or not, and
/// otherwise the newest version that is not deleted, with counts over every
/// version.
#[tokio::test(flavor = "multi_thread")]
async fn package_detail_describes_one_version_with_counts_over_all() {
    let assets = vec![
        asset("crab", "1.0.0"),
        PublishPackageAssetInput {
            filename: "a.tgz".into(),
            allow_multi_asset: true,
            ..asset("crab", "2.0.0")
        },
        PublishPackageAssetInput {
            filename: "b.tgz".into(),
            allow_multi_asset: true,
            ..asset("crab", "2.0.0")
        },
        asset("crab", "3.0.0"),
    ];
    let (_local, node, addr) = registry_with("npm", assets).await;
    node.client
        .command::<SetPackageYank>(
            addr,
            id(),
            SetPackageYankInput {
                package: "crab".into(),
                version: "1.0.0".into(),
                yanked: true,
                reason: None,
                actor: "local".into(),
            },
        )
        .await
        .unwrap();
    soft_delete(&node, addr, "3.0.0").await;

    let mut described = Vec::new();
    for version in [None, Some("3.0.0"), Some("9.9.9")] {
        let detail = node
            .client
            .query::<GetPackageDetail>(
                addr,
                None,
                GetPackageDetailInput {
                    package: "crab".into(),
                    version: version.map(str::to_owned),
                },
            )
            .await
            .unwrap()
            .output
            .unwrap();
        described.push((
            detail.version.version,
            detail.asset_count,
            detail.total_size_bytes,
            (
                detail.version_count,
                detail.yanked_count,
                detail.deleted_count,
            ),
        ));
    }
    assert_eq!(
        described,
        [
            ("2.0.0".to_owned(), 2, 20, (3, 1, 1)),
            ("3.0.0".to_owned(), 1, 10, (3, 1, 1)),
            ("2.0.0".to_owned(), 2, 20, (3, 1, 1)),
        ]
    );
    shutdown(node).await;
}

/// One version's files page through by name, each with the blob that stores
/// it, after the version is deleted too.
#[tokio::test(flavor = "multi_thread")]
async fn version_files_page_through_every_file_of_a_deleted_version() {
    let assets = (0..150)
        .map(|n| PublishPackageAssetInput {
            filename: format!("file-{n:03}"),
            allow_multi_asset: true,
            ..asset("crab", "1.0.0")
        })
        .collect();
    let (_local, node, addr) = registry_with("maven", assets).await;
    soft_delete(&node, addr, "1.0.0").await;

    let mut pages = Vec::new();
    let mut after = None;
    loop {
        let page = node
            .client
            .query::<ListVersionFiles>(
                addr,
                None,
                ListVersionFilesInput {
                    package: "crab".into(),
                    version: "1.0.0".into(),
                    after,
                },
            )
            .await
            .unwrap()
            .output;
        after = page.files.last().map(|file| file.record.filename.clone());
        pages.push(
            page.files
                .iter()
                .filter(|file| file.blob.is_some())
                .map(|file| file.record.filename.clone())
                .collect::<Vec<_>>(),
        );
        if !page.more {
            break;
        }
    }
    let expected: Vec<String> = (0..150).map(|n| format!("file-{n:03}")).collect();
    assert_eq!(pages, [&expected[..100], &expected[100..]]);
    shutdown(node).await;
}

/// The package page's reads fit a reply however large each version's record
/// is, where one read of every version's record would not.
#[tokio::test(flavor = "multi_thread")]
async fn package_page_reads_fit_versions_at_the_record_limit() {
    // A control character takes six bytes once escaped in a reply, so each
    // version encodes to just under its limit.
    let description = "\u{1}".repeat(170_000);
    let assets = ["1.0.0", "2.0.0", "3.0.0"].map(|version| PublishPackageAssetInput {
        description: description.clone(),
        ..asset("crab", version)
    });
    let (_local, node, addr) = registry_with("npm", assets.into()).await;
    let detail = node
        .client
        .query::<GetPackageDetail>(
            addr,
            None,
            GetPackageDetailInput {
                package: "crab".into(),
                version: None,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let versions = node
        .client
        .query::<ListVersionSummaries>(
            addr,
            None,
            ListVersionSummariesInput {
                package: "crab".into(),
                before: None,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(
        (
            detail.version.version,
            versions.versions.len(),
            versions.more
        ),
        ("3.0.0".to_owned(), 3, false)
    );
    shutdown(node).await;
}

/// Package lists, the name index and registry usage each cover every
/// package, however many the registry holds.
#[tokio::test(flavor = "multi_thread")]
async fn package_reads_cover_every_package_past_one_page() {
    let names: Vec<String> = (0..501).map(|n| format!("pkg-{n:03}")).collect();
    let assets = names.iter().map(|name| asset(name, "1.0.0")).collect();
    let (_local, node, addr) = registry_with("generic", assets).await;

    let mut listed = Vec::new();
    let mut total;
    loop {
        let page = node
            .client
            .query::<ListPackageSummaries>(
                addr,
                None,
                ListSummariesInput {
                    after: None,
                    name_contains: String::new(),
                    skip: listed.len() as u64,
                    limit: 100,
                },
            )
            .await
            .unwrap()
            .output;
        total = page.total;
        if page.packages.is_empty() {
            break;
        }
        listed.extend(page.packages.into_iter().map(|summary| summary.package));
    }
    let mut indexed: Vec<String> = Vec::new();
    loop {
        let page = node
            .client
            .query::<ListPackageNames>(addr, None, indexed.last().cloned())
            .await
            .unwrap()
            .output;
        indexed.extend(page.names);
        if !page.more {
            break;
        }
    }
    let usage = node
        .client
        .query::<GetPackageUsage>(addr, None, ())
        .await
        .unwrap()
        .output;
    assert_eq!(
        (
            listed,
            total,
            indexed,
            usage.package_count,
            usage.asset_count
        ),
        (names.clone(), Some(501), names, 501, 501)
    );
    shutdown(node).await;
}

/// A package search matches names and display names whatever their case.
#[tokio::test(flavor = "multi_thread")]
async fn package_search_ignores_case_in_names_and_display_names() {
    let assets = vec![
        asset("serde-lite", "1.0.0"),
        PublishPackageAssetInput {
            display_name: "Serde.Extra".into(),
            ..asset("extra", "1.0.0")
        },
        asset("tokio-lite", "1.0.0"),
    ];
    let (_local, node, addr) = registry_with("nuget", assets).await;
    let page = node
        .client
        .query::<ListPackageSummaries>(
            addr,
            None,
            ListSummariesInput {
                after: None,
                name_contains: "SERDE".into(),
                skip: 0,
                limit: 10,
            },
        )
        .await
        .unwrap()
        .output;
    let found: Vec<String> = page.packages.into_iter().map(|s| s.package).collect();
    assert_eq!(
        (found, page.total),
        (vec!["extra".into(), "serde-lite".into()], Some(2))
    );
    shutdown(node).await;
}

/// Registry usage totals live versions and names the packages updated last,
/// counting a tag moved later as an update.
#[tokio::test(flavor = "multi_thread")]
async fn package_usage_counts_live_versions_and_names_recent_packages() {
    let (_local, node, addr) = registry_with("npm", Vec::new()).await;
    // Each step gets its own millisecond, so recency orders them.
    let step = || tokio::time::sleep(std::time::Duration::from_millis(5));
    for (package, version) in [
        ("a", "1.0.0"),
        ("b", "1.0.0"),
        ("b", "2.0.0"),
        ("c", "1.0.0"),
        ("d", "1.0.0"),
        ("e", "1.0.0"),
    ] {
        node.client
            .command::<PublishPackageAsset>(addr, id(), asset(package, version))
            .await
            .unwrap();
        step().await;
    }
    node.client
        .command::<SoftDeletePackageVersion>(
            addr,
            id(),
            PackageVersionActionInput {
                package: "b".into(),
                version: "2.0.0".into(),
                actor: "local".into(),
            },
        )
        .await
        .unwrap();
    step().await;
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
    let usage = node
        .client
        .query::<GetPackageUsage>(addr, None, ())
        .await
        .unwrap()
        .output;
    let recent: Vec<String> = usage.recent.into_iter().map(|s| s.package).collect();
    assert_eq!(
        (usage.package_count, usage.version_count, recent),
        (5, 5, ["a", "e", "d", "c"].map(String::from).to_vec())
    );
    shutdown(node).await;
}

/// A package's tags page by name once they pass what one reply holds.
#[tokio::test(flavor = "multi_thread")]
async fn package_tags_page_past_one_reply() {
    let (_local, node, addr) = registry_with("npm", vec![asset("crab", "1.0.0")]).await;
    let tags: Vec<String> = (0..20)
        .map(|n| format!("{n:02}{}", "t".repeat(60 * 1024)))
        .collect();
    for tag in &tags {
        node.client
            .command::<SetPackageTag>(
                addr,
                id(),
                SetPackageTagInput {
                    package: "crab".into(),
                    tag: tag.clone(),
                    target_version: "1.0.0".into(),
                    expected_revision: None,
                    actor: "local".into(),
                },
            )
            .await
            .unwrap();
    }
    let mut pages = Vec::new();
    let mut after = None;
    loop {
        let page = node
            .client
            .query::<ListPackageTags>(
                addr,
                None,
                ListPackageTagsInput {
                    package: "crab".into(),
                    after,
                },
            )
            .await
            .unwrap()
            .output;
        let names: Vec<String> = page.tags.into_iter().map(|tag| tag.tag).collect();
        after = names.last().cloned();
        pages.push(names);
        if !page.more {
            break;
        }
    }
    assert_eq!((pages.len() > 1, pages.concat()), (true, tags));
    shutdown(node).await;
}

/// Pushes a manifest of `image` whose one config blob, `config`, holds `size`
/// bytes, tagged `tag` when one is given, and returns its digest.
async fn push_image(
    node: &runtime::RunningCells,
    addr: Address,
    image: &str,
    tag: Option<&str>,
    config: &str,
    size: u64,
) -> String {
    node.client
        .command::<CommitDirectBlob>(
            addr,
            id(),
            CommitDirectBlobInput {
                image: image.into(),
                digest: config.into(),
                size,
                locator_id: Uuid::now_v7(),
                storage_kind: Default::default(),
                actor: "local".into(),
            },
        )
        .await
        .unwrap();
    let digest = format!("sha256:{:064x}", Uuid::now_v7().as_u128());
    let pushed = node
        .client
        .command::<PutManifest>(
            addr,
            id(),
            PutManifestInput {
                image: image.into(),
                digest: digest.clone(),
                tag: tag.map(String::from),
                publication_id: Uuid::now_v7(),
                media_type: "application/vnd.oci.image.manifest.v1+json".into(),
                artifact_type: None,
                subject_digest: None,
                size: 128,
                locator_id: Uuid::now_v7(),
                config_digest: Some(config.into()),
                annotations_json: None,
                edges: vec![ManifestEdgeInput {
                    child_kind: ChildKind::Config,
                    child_digest: config.into(),
                    media_type: "application/vnd.oci.image.config.v1+json".into(),
                    size,
                    platform_json: None,
                }],
                actor: "local".into(),
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(pushed, PutManifestOutcome::Committed { .. }));
    digest
}

/// Image lists page through every image in name order, a search matches
/// names whatever its case, and usage counts every image.
#[tokio::test(flavor = "multi_thread")]
async fn image_reads_cover_every_image_past_one_page() {
    let (_local, node, addr) = registry_with("oci", Vec::new()).await;
    let names: Vec<String> = (0..501).map(|n| format!("img-{n:03}")).collect();
    let config = format!("sha256:{:064x}", 1);
    for name in &names {
        push_image(&node, addr, name, None, &config, 10).await;
    }
    let page = |name_contains: &str, skip: usize| ListSummariesInput {
        after: None,
        name_contains: name_contains.into(),
        skip: skip as u64,
        limit: 100,
    };
    let mut listed = Vec::new();
    let mut total;
    loop {
        let read = node
            .client
            .query::<ListImageSummaries>(addr, None, page("", listed.len()))
            .await
            .unwrap()
            .output;
        total = read.total;
        listed.extend(read.summaries.into_iter().map(|summary| summary.image));
        if !read.more {
            break;
        }
    }
    let searched = node
        .client
        .query::<ListImageSummaries>(addr, None, page("IMG-05", 0))
        .await
        .unwrap()
        .output;
    let usage = node
        .client
        .query::<GetImageUsage>(addr, None, ())
        .await
        .unwrap()
        .output;
    assert_eq!(
        (
            listed,
            total,
            (searched.summaries.len(), searched.total),
            (usage.image_count, usage.total_size_bytes)
        ),
        (names, Some(501), (10, Some(10)), (501, 5010))
    );
    shutdown(node).await;
}

/// Registry usage totals live images, counting each image's distinct blobs,
/// and names the images updated last, counting a tag moved later as an
/// update.
#[tokio::test(flavor = "multi_thread")]
async fn image_usage_counts_live_images_and_names_recent_images() {
    let (_local, node, addr) = registry_with("oci", Vec::new()).await;
    // Each step gets its own millisecond, so recency orders them.
    let step = || tokio::time::sleep(std::time::Duration::from_millis(5));
    let mut digests = Vec::new();
    for (image, tag, config, size) in [
        ("a", Some("v1"), 1_u32, 10),
        ("b", None, 2, 20),
        ("b", None, 3, 5),
        ("c", None, 1, 10),
        ("d", None, 4, 7),
        ("e", None, 5, 3),
    ] {
        let config = format!("sha256:{config:064x}");
        digests.push(push_image(&node, addr, image, tag, &config, size).await);
        step().await;
    }
    let deleted = node
        .client
        .command::<DeleteManifestOrTag>(
            addr,
            id(),
            DeleteManifestOrTagInput {
                image: "b".into(),
                reference: digests[2].clone(),
                actor: "local".into(),
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(deleted, DeleteOutcome::Deleted);
    step().await;
    node.client
        .command::<SetTagAlias>(
            addr,
            id(),
            SetTagAliasInput {
                image: "a".into(),
                tag: "stable".into(),
                target_digest: digests[0].clone(),
                expected_revision: 0,
                actor: "local".into(),
            },
        )
        .await
        .unwrap();
    let usage = node
        .client
        .query::<GetImageUsage>(addr, None, ())
        .await
        .unwrap()
        .output;
    let recent: Vec<String> = usage.recent.into_iter().map(|s| s.image).collect();
    assert_eq!(
        (
            (usage.image_count, usage.manifest_count, usage.tag_count),
            usage.total_size_bytes,
            recent
        ),
        (
            (5, 5, 2),
            50,
            ["a", "e", "d", "c"].map(String::from).to_vec()
        )
    );
    shutdown(node).await;
}

#[test]
fn backfill_distinguishes_stored_bytes_from_live_versions_and_shared_layers() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(include_str!("schema.sql")).unwrap();
    db.execute_batch(
        "INSERT INTO registry_blobs VALUES ('shared', 42, zeroblob(16), 1, 'whole', 1);
         INSERT INTO pkg_versions(package, version, display_name, publication_id, published_by, created_at_ms, updated_at_ms, deleted_at_ms)
         VALUES ('p','1','p',zeroblob(16),'ci',1,1,2), ('p','2','p',zeroblob(16),'ci',2,2,NULL);
         INSERT INTO pkg_assets(package, version, filename, digest, media_type, size, created_at_ms)
         SELECT package, version, 'file', 'shared', 'binary', 42, 1 FROM pkg_versions;
         INSERT INTO pkg_tags VALUES ('p', 'latest', '2', 1, 'ci', 3);
         INSERT INTO oci_manifests(image,digest,publication_id,media_type,size,locator_id,storage_generation,created_at_ms)
         VALUES ('app','a',zeroblob(16),'manifest',4,zeroblob(16),1,1),
                ('app','b',zeroblob(16),'manifest',5,zeroblob(16),1,2);
         INSERT INTO oci_manifest_edges
         SELECT image,digest,'layer','shared','binary',42,NULL FROM oci_manifests;
         INSERT INTO oci_tags VALUES ('app','latest','a',1,'ci',3);"
    ).unwrap();
    db.execute_batch(include_str!("usage.sql")).unwrap();
    let usage = || {
        db.query_row(
        "SELECT stored_bytes, packages, versions, assets, live_bytes,
            (SELECT updated_at_ms FROM pkg_usage), (SELECT COALESCE(SUM(live_bytes),0) FROM oci_usage),
            (SELECT SUM(tag_count) FROM oci_manifests)
         FROM registry_usage",
        [], |row| Ok(std::array::from_fn::<i64, 8, _>(|i| row.get(i).unwrap())),
    ).unwrap()
    };
    assert_eq!(usage(), [51, 1, 1, 1, 42, 3, 42, 1]);
    db.execute_batch(
        "UPDATE pkg_versions SET deleted_at_ms=NULL WHERE version='1';
        UPDATE oci_tags SET digest='b';
        UPDATE oci_manifests SET deleted_at_ms=4 WHERE digest='a';",
    )
    .unwrap();
    assert_eq!(usage(), [51, 1, 2, 2, 84, 3, 42, 1]);
    db.execute_batch("DELETE FROM oci_tags; UPDATE oci_manifests SET deleted_at_ms=5;")
        .unwrap();
    assert_eq!(usage(), [51, 1, 2, 2, 84, 3, 0, 0]);
    db.execute_batch("UPDATE oci_manifests SET deleted_at_ms=NULL;")
        .unwrap();
    assert_eq!(usage(), [51, 1, 2, 2, 84, 3, 42, 0]);
}
