use std::sync::Arc;

use bytes::Bytes;
use object_store::memory::InMemory;

use super::*;
use crab_metadata::{manifest_store, manifests::Manifest};

const PUSH_ID: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const TEST_MAX_PUSH_PLAN_BYTES: u64 = 1024;

use crab_storage::{StorageObservation, StorageObserver, StorageOperation};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Default)]
struct Writes(AtomicU64);

impl StorageObserver for Writes {
    fn started(&self, operation: StorageOperation) {
        if !matches!(
            operation,
            StorageOperation::Get
                | StorageOperation::Head
                | StorageOperation::Range
                | StorageOperation::List
        ) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn finished(&self, _: StorageObservation) {}
}

fn hash(ch: char) -> String {
    std::iter::repeat_n(ch, 64).collect()
}

fn oid(ch: char) -> String {
    std::iter::repeat_n(ch, 40).collect()
}

fn context() -> ReceiveContext {
    ReceiveContext::from_store(
        Store::new(Arc::new(InMemory::new())),
        "org/repo".to_owned(),
        PUSH_ID.to_owned(),
    )
    .with_max_push_plan_bytes(TEST_MAX_PUSH_PLAN_BYTES)
}

#[tokio::test]
async fn legacy_repository_receive_rejects_before_any_write() -> Result<()> {
    let mut outcomes = Vec::new();
    for operation in ["prepare", "verify", "commit"] {
        let store = Store::new(Arc::new(InMemory::new()));
        let layout = StoreLayout::new(store.clone(), "org/repo".to_owned());
        crab_metadata::layout_descriptor::ensure_canonical_layout(&store, &layout).await?;
        manifest_store::create_manifest(
            &store,
            &layout,
            &Manifest::default_for_repo("refs/heads/main"),
        )
        .await?;
        let writes = Arc::new(Writes::default());
        let observed = store.with_storage_observer(writes.clone());
        let ctx = ReceiveContext::from_store(observed, "org/repo".to_owned(), PUSH_ID.to_owned());
        let result = match operation {
            "prepare" => super::super::prepare_receive(
                &ctx,
                vec![PushRefUpdate {
                    ref_name: "refs/heads/main".to_owned(),
                    old_oid: None,
                    new_oid: oid('2'),
                }],
                None,
            )
            .await
            .map(|_| ()),
            "verify" => super::super::verify_receive(&ctx).await.map(|_| ()),
            _ => super::super::commit_receive(&ctx, "crab://bucket/org/repo", &hash('1'), None)
                .await
                .map(|_| ()),
        };
        let refused = matches!(result, Err(AuthServerError::NotFound { ref path }) if path == layout.capsule_root_path().as_ref());
        outcomes.push((refused, writes.0.load(Ordering::Relaxed)));
    }
    assert_eq!(outcomes, [(true, 0); 3]);
    Ok(())
}

fn legacy_plan(schema_version: u32) -> crab_remote::protected::ProtectedPushPlan {
    let mut manifest = Manifest::default_for_repo("refs/heads/main");
    manifest.generation = 1;
    manifest.refs.insert("refs/heads/main".to_owned(), oid('2'));
    manifest.seal_git_validation();
    crab_remote::protected::ProtectedPushPlan {
        schema_version,
        mirror_plan_id: (schema_version == 2).then(|| "a".repeat(32)),
        repo_prefix: "org/repo".to_owned(),
        push_id: PUSH_ID.to_owned(),
        upload_prefix: format!("org/repo/staging/{PUSH_ID}/"),
        base_manifest_generation: None,
        base_manifest_etag: None,
        ref_updates: vec![PushRefUpdate {
            ref_name: "refs/heads/main".to_owned(),
            old_oid: None,
            new_oid: oid('2'),
        }],
        candidate_manifest: manifest,
        push_commit_receipt: None,
        staged_objects: Vec::new(),
    }
}

#[tokio::test]
async fn legacy_plan_schemas_are_rejected() -> Result<()> {
    let ctx = context();
    let mut outcomes = Vec::new();
    for schema_version in [1, 2] {
        let plan = legacy_plan(schema_version);
        ctx.store()
            .put_overwrite(
                &ObjectPath::from(format!("org/repo/staging/{PUSH_ID}/push-plan.json")),
                Bytes::from(serde_json::to_vec(&plan).unwrap()),
            )
            .await?;
        outcomes.push(ctx.read_plan_document().await.is_err());
    }
    assert_eq!(outcomes, [true, true]);
    Ok(())
}

#[tokio::test]
async fn legacy_plan_admission_precedes_writer_fences() -> Result<()> {
    let mut outcomes = Vec::new();
    for schema in [1, 2] {
        let store = Store::new(Arc::new(InMemory::new()));
        let layout = StoreLayout::new(store.clone(), "org/repo".to_owned());
        crab_write::capsule_protocol::initialize(&layout, &hash('a'), "refs/heads/main").await?;
        let path = layout.repo_path(&format!("staging/{PUSH_ID}/push-plan.json"));
        store
            .put_exact(
                &path,
                Bytes::from(serde_json::to_vec(&legacy_plan(schema)).unwrap()),
            )
            .await?;
        let writes = Arc::new(Writes::default());
        let ctx = ReceiveContext::from_store(
            store.with_storage_observer(writes.clone()),
            "org/repo".to_owned(),
            PUSH_ID.to_owned(),
        );
        let result =
            super::super::commit_receive(&ctx, "crab://bucket/org/repo", &hash('1'), None).await;
        let refused = matches!(result, Err(AuthServerError::Configuration { .. }));
        outcomes.push((refused, writes.0.load(Ordering::Relaxed)));
    }
    assert_eq!(outcomes, [(true, 0); 2]);
    Ok(())
}

#[tokio::test]
async fn legacy_prepare_record_cannot_authorize_recovery() -> Result<()> {
    let ctx = context();
    let record = PushPrepareRecord {
        schema_version: 1,
        repo_prefix: "org/repo".to_owned(),
        push_id: PUSH_ID.to_owned(),
        source_manifest_generation: 0,
        source_manifest_etag: "verified-v1-etag".to_owned(),
        source_root_digest: None,
        view_ref_updates: vec![PushRefUpdate {
            ref_name: "refs/heads/main".to_owned(),
            old_oid: None,
            new_oid: oid('2'),
        }],
        source_ref_updates: vec![PushRefUpdate {
            ref_name: "refs/heads/main".to_owned(),
            old_oid: None,
            new_oid: oid('2'),
        }],
        view_scope: None,
    };
    ctx.store()
        .put_exact(
            &ctx.prepare_record_path(),
            Bytes::from(serde_json::to_vec(&record).unwrap()),
        )
        .await?;
    assert!(ctx.read_prepare_record().await.is_err());
    Ok(())
}

#[test]
fn explicit_global_prefix_routes_immutable_objects_inside_repository() {
    let context = ReceiveContext::from_store_with_global_prefix(
        Store::new(Arc::new(InMemory::new())),
        "org/repo".to_owned(),
        "org/repo/.crab".to_owned(),
        PUSH_ID.to_owned(),
    );

    assert_eq!(
        context.router().xorb_path(&hash('a')).as_ref(),
        format!("org/repo/.crab/xorbs/aa/{}", hash('a'))
    );
}

#[test]
fn open_requires_supported_repo_url_and_safe_prefix() {
    assert!(ReceiveContext::open("crab://bucket/org/repo", PUSH_ID, "s3").is_ok());

    for repo_url in [
        "bucket/org/repo",
        "https://bucket/org/repo",
        "crab://bucket",
        "crab://bucket/org/*",
        "crab://bucket/org/../repo",
    ] {
        assert!(
            ReceiveContext::open(repo_url, PUSH_ID, "s3").is_err(),
            "expected {repo_url} to be rejected"
        );
    }
}

#[tokio::test]
async fn read_plan_rejects_oversized_control_file() -> Result<()> {
    let ctx = context();
    let path = ObjectPath::from(format!("org/repo/staging/{PUSH_ID}/push-plan.json"));
    ctx.store()
        .put_exact(
            &path,
            Bytes::from(vec![b' '; TEST_MAX_PUSH_PLAN_BYTES as usize + 1]),
        )
        .await?;

    let err = ctx
        .read_plan_document()
        .await
        .expect_err("oversized push plan must be rejected before JSON parsing");

    assert!(
        err.to_string().contains("push-plan.json is too large"),
        "unexpected error: {err}"
    );
    Ok(())
}

#[tokio::test]
async fn read_plan_document_accepts_only_current_native_schema() -> Result<()> {
    let ctx = context();
    let path = ObjectPath::from(format!("org/repo/staging/{PUSH_ID}/push-plan.json"));
    let plan = ProtectedCapsulePushPlan {
        schema_version: crab_remote::protected::PROTECTED_CAPSULE_PUSH_PLAN_SCHEMA_VERSION,
        repo_prefix: "org/repo".to_owned(),
        push_id: PUSH_ID.to_owned(),
        upload_prefix: format!("org/repo/staging/{PUSH_ID}/"),
        base_root_digest: hash('1'),
        transaction_id: hash('2'),
        run_hash: hash('3'),
        run_size: 42,
        ref_updates: vec![PushRefUpdate {
            ref_name: "refs/heads/main".to_owned(),
            old_oid: Some(oid('1')),
            new_oid: oid('2'),
        }],
        staged_objects: Vec::new(),
    };
    ctx.store()
        .put_exact(
            &path,
            Bytes::from(serde_json::to_vec(&plan).expect("serialize capsule plan")),
        )
        .await?;

    let actual = ctx.read_plan_document().await?;

    assert_eq!(actual, plan);
    for schema_version in [0, 2, 3, u32::MAX] {
        let mut retired = plan.clone();
        retired.schema_version = schema_version;
        ctx.store()
            .put_overwrite(&path, Bytes::from(serde_json::to_vec(&retired).unwrap()))
            .await?;
        assert!(ctx.read_plan_document().await.is_err(), "{schema_version}");
    }
    Ok(())
}

#[tokio::test]
async fn prepare_cleanup_removes_verified_receive_evidence() -> Result<()> {
    let ctx = context();
    ctx.write_verified_receive(Bytes::from_static(b"verified"))
        .await?;

    ctx.cleanup_prepare_record().await?;

    assert!(matches!(
        ctx.read_verified_receive().await,
        Err(AuthServerError::NotFound { .. })
    ));
    Ok(())
}

#[tokio::test]
async fn prepare_record_captures_capsule_root_identity() -> Result<()> {
    let ctx = context();
    let root = crab_metadata::capsule_protocol::RootRecord::encode(
        crab_metadata::capsule_protocol::RepositoryRoot::initial(&hash('a'), "refs/heads/main")?,
    )?;
    crab_metadata::capsule_protocol::create_root(ctx.router(), root.clone()).await?;
    ctx.validate_root()
        .await
        .expect("v2 receive sessions do not require a legacy layout descriptor");

    let record = ctx
        .write_prepare_record(
            vec![PushRefUpdate {
                ref_name: "refs/heads/main".to_owned(),
                old_oid: None,
                new_oid: oid('2'),
            }],
            None,
        )
        .await?;

    assert_eq!(record.schema_version, 1);
    assert_eq!(record.source_manifest_generation, 0);
    assert!(record.source_manifest_etag.is_empty());
    assert_eq!(record.source_root_digest.as_deref(), Some(root.digest()));
    assert_eq!(record.source_ref_updates[0].old_oid, None);
    validate_prepare_record_shape(&record, "org/repo", PUSH_ID)
}

#[tokio::test]
async fn native_prepare_never_uses_legacy_metadata() -> Result<()> {
    for (valid_native, valid_legacy) in [(true, true), (true, false), (false, true)] {
        let ctx = context();
        let root = crab_metadata::capsule_protocol::RootRecord::encode(
            crab_metadata::capsule_protocol::RepositoryRoot::initial(
                &hash('a'),
                "refs/heads/main",
            )?,
        )?;
        crab_metadata::capsule_protocol::create_root(ctx.router(), root.clone()).await?;
        manifest_store::create_manifest(
            ctx.store(),
            ctx.router(),
            &Manifest::default_for_repo("refs/heads/legacy"),
        )
        .await?;
        let corrupt_path = if !valid_native {
            Some(ctx.router().capsule_root_path())
        } else if !valid_legacy {
            Some(ctx.router().manifest_path())
        } else {
            None
        };
        if let Some(path) = corrupt_path {
            ctx.store()
                .put_overwrite(&path, Bytes::from_static(b"corrupt authority"))
                .await?;
        }
        let result = ctx
            .write_prepare_record(
                vec![PushRefUpdate {
                    ref_name: "refs/heads/main".to_owned(),
                    old_oid: None,
                    new_oid: oid('2'),
                }],
                None,
            )
            .await;
        let correct = if valid_native {
            result.is_ok_and(|record| {
                record.schema_version == 1
                    && record.source_root_digest.as_deref() == Some(root.digest())
            })
        } else {
            matches!(result, Err(AuthServerError::CorruptObject { .. }))
                && matches!(
                    ctx.store().head(&ctx.prepare_record_path()).await,
                    Err(StorageError::NotFound { .. })
                )
        };
        assert!(correct, "native={valid_native}, legacy={valid_legacy}");
    }
    Ok(())
}
