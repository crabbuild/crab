use uuid::Uuid;

use super::{
    CLASS, ConfigureRegistry, ConfigureRegistryInput, RegistryVisibility,
    artifacts::{
        GetPackageDetail, GetPackageDetailInput, ListPackageFiles, ListPackageFilesInput,
        ListPackageVersions, ListPackageVersionsInput, ListRegistryVersions,
        ListRegistryVersionsInput, ListVersionFiles, ListVersionFilesInput, ListVersionSummaries,
        ListVersionSummariesInput, PackageVersionActionInput, PublishPackageAsset,
        PublishPackageAssetInput, PublishPackageOutcome, ResolvePackageAsset,
        ResolvePackageAssetInput, SetPackageYank, SetPackageYankInput, SoftDeletePackageVersion,
    },
    blobs::{
        BlobStorageKind, CommitDirectBlob, CommitDirectBlobInput, GetRepoBlob, GetRepoBlobInput,
    },
    manifests::{
        ChildKind, DeleteManifestOrTag, DeleteManifestOrTagInput, DeleteOutcome, ManifestEdgeInput,
        PutManifest, PutManifestInput, PutManifestOutcome, ResolveManifest, ResolveManifestInput,
        RestoreManifest, RestoreManifestInput, RestoreOutcome, SetAliasOutcome, SetTagAlias,
        SetTagAliasInput,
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
    Address, Error, MutationIdentity, Result,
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
pub(super) struct ExpireUpload;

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
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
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
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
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
    let done = client
        .command::<CompleteUpload>(
            addr,
            id(),
            CompleteUploadInput {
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
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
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
            .shutdown(cellar::sdk::ShutdownMode::Preserve)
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
        .await;
    assert!(matches!(result, Err(Error::Invalid(_))));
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
