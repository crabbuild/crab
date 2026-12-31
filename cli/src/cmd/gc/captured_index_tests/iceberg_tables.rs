use super::*;
use apache_avro::{Schema, Writer, types::Value};
use gix_hash::ObjectId;
use gix_object::Kind;
use object_store::ObjectStoreExt;
use uuid::Uuid;

fn add(objects: &mut Vec<(Kind, Vec<u8>)>, kind: Kind, bytes: Vec<u8>) -> ObjectId {
    let id = crab_remote::objects::object_id(kind, &bytes).unwrap();
    objects.push((kind, bytes));
    id
}

fn tree(objects: &mut Vec<(Kind, Vec<u8>)>, mode: &str, name: &str, oid: ObjectId) -> ObjectId {
    let mut data = format!("{mode} {name}\0").into_bytes();
    data.extend_from_slice(oid.as_bytes());
    add(objects, Kind::Tree, data)
}

fn commit(
    objects: &mut Vec<(Kind, Vec<u8>)>,
    root: ObjectId,
    parent: Option<ObjectId>,
) -> ObjectId {
    let parent = parent
        .map(|oid| format!("parent {oid}\n"))
        .unwrap_or_default();
    add(
        objects,
        Kind::Commit,
        format!("tree {root}\n{parent}author Crab <crab@example.com> 1 +0000\ncommitter Crab <crab@example.com> 1 +0000\n\nIceberg fixture\n").into_bytes(),
    )
}

async fn publish(
    layout: &StoreLayout<crab_storage::Store>,
    refs: &[(&str, ObjectId)],
    objects: &[(Kind, Vec<u8>)],
) {
    let mut bytes = Vec::new();
    crab_git::pack_writer::write_pack(
        &mut bytes,
        objects
            .iter()
            .map(|(kind, bytes)| Ok((*kind, bytes.len() as u64, bytes.as_slice()))),
        LIMIT,
        || false,
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("incoming.pack");
    std::fs::write(&path, &bytes).unwrap();
    let installed = crab_git::pack::install_pack_file_from_path(
        &dir.path().join("indexed"),
        &path,
        blake3::hash(&bytes).to_hex().as_ref(),
        LIMIT,
    )
    .unwrap();
    let kinds = objects.iter().map(|(kind, _)| *kind).collect::<Vec<_>>();
    let checksum = ObjectId::from_hex(installed.git_sha1.as_bytes()).unwrap();
    let kinds = crab_git::pack_locator::encode_pack_kind_metadata(checksum, &kinds).unwrap();
    let pack = CapsuleGitPack::new(
        bytes.into(),
        std::fs::read(installed.idx_path).unwrap().into(),
        std::fs::read(installed.rev_path).unwrap().into(),
        Bytes::from(kinds),
        installed.git_sha1,
        objects.len() as u64,
    )
    .unwrap();
    let root = crab_write::capsule_protocol::open_root(layout)
        .await
        .unwrap();
    let transaction = CapsuleTransaction::new(
        root.record().digest(),
        refs.iter()
            .map(|(name, oid)| CapsuleRefEdit::new(*name, None, Some(oid.to_string()), None))
            .collect(),
    )
    .unwrap();
    let capsule = Capsule::build(&transaction, vec![pack], vec![]).unwrap();
    crab_write::capsule_protocol::publish(layout, root, &transaction, capsule)
        .await
        .unwrap();
}

fn avro(schema: &str, value: Value) -> Bytes {
    let schema = Schema::parse_str(schema).unwrap();
    let mut writer = Writer::new(&schema, Vec::new());
    writer.append(value).unwrap();
    writer.into_inner().unwrap().into()
}

fn old_parquet() -> Bytes {
    use parquet::{
        data_type::Int64Type, file::writer::SerializedFileWriter,
        schema::parser::parse_message_type,
    };
    let schema = parse_message_type("message table { REQUIRED INT64 id = 1; }").unwrap();
    let mut writer =
        SerializedFileWriter::new(Vec::new(), Arc::new(schema), Default::default()).unwrap();
    let mut group = writer.next_row_group().unwrap();
    let mut column = group.next_column().unwrap().unwrap();
    column
        .typed::<Int64Type>()
        .write_batch(&[7], None, None)
        .unwrap();
    column.close().unwrap();
    group.close().unwrap();
    writer.into_inner().unwrap().into()
}

async fn assert_table_sweep(origin: Arc<dyn ObjectStore>) {
    const OLD_TAG: &str = "refs/tags/iceberg-v1";
    let provider = Arc::new(AgedObjects::new(
        origin,
        SystemTime::now() - Duration::from_secs(5 * 24 * 3600),
    ));
    let store = Store::new(provider.clone());
    let layout = StoreLayout::new(store.as_storage().clone(), "org/tables".into());
    let router = StoreLayout::new(store.clone(), "org/tables".into());
    let repo = Uuid::from_u128(1);
    let table = Uuid::from_u128(2);
    let pending = Uuid::from_u128(3);
    crab_write::capsule_protocol::initialize(
        &layout,
        blake3::hash(repo.as_bytes()).to_hex().as_ref(),
        "refs/heads/main",
    )
    .await
    .unwrap();

    let root = format!("s3://{}--tables/{table}", repo.simple());
    let meta_name = "metadata/00000-00000000-0000-0000-0000-000000000001.metadata.json";
    let metadata_location = format!("{root}/{meta_name}");
    let metadata = layout.table_path(&format!("{table}/{meta_name}"));
    let list = layout.table_path(&format!("{table}/metadata/list.avro"));
    let manifest = layout.table_path(&format!("{table}/metadata/manifest.avro"));
    let data = layout.table_path(&format!("{table}/data/old.parquet"));
    let orphan = layout.table_path(&format!("{table}/data/abandoned.parquet"));
    let uploading = layout.table_path(&format!("{pending}/data/retried.parquet"));
    let young = layout.table_path(&format!("{table}/data/recent.parquet"));
    let staging = layout.table_upload_prefix().join("abandoned");
    let unmarked = layout.table_path(&format!("{}/data/unmarked.parquet", Uuid::from_u128(4)));
    let write = layout.table_write_marker(&table.to_string());

    let json = serde_json::json!({
        "format-version": 2,
        "table-uuid": table,
        "location": root,
        "snapshots": [{"manifest-list": format!("{root}/metadata/list.avro")}],
    });
    for (path, bytes) in [
        (
            layout.table_gc_identity_path(),
            Bytes::copy_from_slice(repo.as_bytes()),
        ),
        (write.clone(), Bytes::from_static(b"1")),
        (
            layout.table_write_marker(&pending.to_string()),
            Bytes::from_static(b"1"),
        ),
        (metadata.clone(), serde_json::to_vec(&json).unwrap().into()),
        (
            list.clone(),
            avro(
                r#"{"type":"record","name":"manifest_file","fields":[{"name":"manifest_path","type":"string"}]}"#,
                Value::Record(vec![(
                    "manifest_path".into(),
                    Value::String(format!("{root}/metadata/manifest.avro")),
                )]),
            ),
        ),
        (
            manifest.clone(),
            avro(
                r#"{"type":"record","name":"manifest_entry","fields":[{"name":"status","type":"int"},{"name":"data_file","type":{"type":"record","name":"data_file","fields":[{"name":"file_path","type":"string"}]}}]}"#,
                Value::Record(vec![
                    ("status".into(), Value::Int(1)),
                    (
                        "data_file".into(),
                        Value::Record(vec![(
                            "file_path".into(),
                            Value::String(format!("{root}/data/old.parquet")),
                        )]),
                    ),
                ]),
            ),
        ),
        (data.clone(), old_parquet()),
        (orphan.clone(), Bytes::from_static(b"abandoned")),
        (uploading.clone(), Bytes::from_static(b"same-content retry")),
        (unmarked.clone(), Bytes::from_static(b"unknown writer")),
        (staging.clone(), Bytes::from_static(b"staged")),
    ] {
        layout.store().put(&path, bytes).await.unwrap();
    }
    provider.age(&[
        write,
        unmarked.clone(),
        staging.clone(),
        metadata,
        list,
        manifest,
        data.clone(),
        orphan.clone(),
        uploading.clone(),
    ]);
    let mut objects = Vec::new();
    let pointer = add(
        &mut objects,
        Kind::Blob,
        serde_json::to_vec(&serde_json::json!({
            "format": "iceberg",
            "table-uuid": table,
            "metadata-location": metadata_location,
        }))
        .unwrap(),
    );
    let ns = tree(&mut objects, "100644", "events.json", pointer);
    let catalog = tree(&mut objects, "40000", "analytics", ns);
    let root_tree = tree(&mut objects, "40000", ".iceberg", catalog);
    let tagged = commit(&mut objects, root_tree, None);
    let tag = add(&mut objects, Kind::Tag, format!(
        "object {tagged}\ntype commit\ntag iceberg-v1\ntagger Crab <crab@example.com> 1 +0000\n\nRetained table\n"
    ).into_bytes());
    let empty = add(&mut objects, Kind::Tree, Vec::new());
    let main = commit(&mut objects, empty, None);
    publish(
        &layout,
        &[("refs/heads/main", main), (OLD_TAG, tag)],
        &objects,
    )
    .await;

    let cancel = CancellationToken::new();
    let sweep = async || {
        Box::pin(super::super::run_repo_remote_gc(
            &GcArgs::default(),
            &store,
            &router,
            &HashSet::new(),
            &cancel,
            Duration::from_secs(3600),
            None,
        ))
        .await
    };
    // A scan can still be using a file absent from the sweep's Git roots.
    // Keep a real capture and split the range read across writer and reader gates.
    let owner = blake3::hash(Uuid::now_v7().as_bytes()).to_hex().to_string();
    let (_, mut reader) = Box::pin(crab_read::acquire_pointer_retention(&layout, &owner, LIMIT))
        .await
        .unwrap();
    let writer = crab_coordination::GcFenceLease::acquire_writer(
        layout.store().inner(),
        layout.repo_prefix(),
        Duration::from_secs(90),
    )
    .await
    .unwrap();
    let payload = Bytes::from_static(b"recent orphan");
    let (first, upload, blocked) = tokio::join!(
        provider.get_range(&orphan, 0..4),
        layout.store().put(&young, payload.clone()),
        sweep(),
    );
    let first = first.unwrap();
    upload.unwrap();
    assert!(blocked.is_err(), "sweep admitted during a table upload");
    assert!(layout.store().head(&orphan).await.is_ok());
    writer.release().await.unwrap();
    reader.renew().await.unwrap();
    let deferred = sweep().await.unwrap();
    assert_eq!(deferred.table_objects_deleted, 0);
    let held = deferred.to_summary().iceberg.unwrap();
    assert_eq!(held.eligible, 0);
    assert_eq!(
        held.reader_deferred,
        (b"abandoned".len() + b"staged".len()) as u64
    );
    reader.ensure_valid().unwrap();
    let last = provider.get_range(&orphan, 4..9).await.unwrap();
    assert_eq!([first.as_ref(), last.as_ref()].concat(), b"abandoned");
    reader.release().await.unwrap();
    let preview = Box::pin(super::super::run_repo_remote_gc(
        &GcArgs {
            dry_run: true,
            ..Default::default()
        },
        &store,
        &router,
        &HashSet::new(),
        &cancel,
        Duration::from_secs(3600),
        None,
    ))
    .await
    .unwrap();
    let bytes = preview.to_summary().iceberg.unwrap();
    assert_eq!(
        bytes.eligible,
        (b"abandoned".len() + b"staged".len()) as u64
    );
    assert_eq!(bytes.reader_deferred, 0);
    assert_eq!(bytes.aged_staging, b"staged".len() as u64);
    assert_eq!(bytes.orphan, b"abandoned".len() as u64);
    assert_eq!(bytes.unmarked, b"unknown writer".len() as u64);
    assert_eq!(bytes.active_writer, b"same-content retry".len() as u64);
    assert_eq!(bytes.recent, b"recent orphan".len() as u64);
    assert!(bytes.history > old_parquet().len() as u64);
    assert!(layout.store().head(&orphan).await.is_ok());
    let outcome = sweep().await.unwrap();
    assert_eq!(outcome.table_objects_deleted, 2);
    assert!(layout.store().head(&staging).await.is_err());
    assert!(layout.store().head(&unmarked).await.is_ok());
    assert!(layout.store().head(&orphan).await.is_err());
    assert!(layout.store().head(&uploading).await.is_ok());
    assert_eq!(
        provider
            .get_range(&young, 0..payload.len() as u64)
            .await
            .unwrap(),
        payload
    );

    // Later sweeps may reclaim newly aged garbage without disturbing either
    // a tag-only file or identical content retried on the active table.
    provider.age(std::slice::from_ref(&young));
    for expected in [1, 0] {
        let outcome = sweep().await.unwrap();
        assert_eq!(outcome.table_objects_deleted, expected);
        assert!(layout.store().head(&young).await.is_err());
        assert!(layout.store().head(&uploading).await.is_ok());
    }

    let repository = view(&layout)
        .await
        .git_repository_from_store(
            layout.clone(),
            RepositoryIdentity::new("local", "org/tables", 1).unwrap(),
            Arc::new(RemoteGitRuntime::default()),
            RepositoryOptions::default(),
            LIMIT,
            &cancel,
            None,
        )
        .await
        .unwrap();
    let op = repository
        .operation(crab_remote_git::OperationKind::Content, &cancel)
        .await
        .unwrap();
    let snapshot = repository
        .snapshot(&crab_remote_git::Revision::parse(OLD_TAG).unwrap(), &op)
        .await
        .unwrap();
    let file = snapshot
        .read_blob(
            &crab_remote_git::GitPath::new(".iceberg/analytics/events.json").unwrap(),
            &op,
        )
        .await
        .unwrap();
    op.finish(Ok(())).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&file.bytes).unwrap()["metadata-location"],
        metadata_location
    );
    use parquet::{
        file::reader::{FileReader, SerializedFileReader},
        record::RowAccessor,
    };
    let bytes = layout
        .store()
        .get_with_etag_bounded(&data, 1024)
        .await
        .unwrap()
        .0;
    let parquet = SerializedFileReader::new(bytes).unwrap();
    let rows = parquet
        .get_row_iter(None)
        .unwrap()
        .map(|row| row.unwrap().get_long(0).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(rows, vec![7]);
}

#[tokio::test(flavor = "multi_thread")]
async fn repository_sweep_keeps_old_git_tag_and_uploads_awaiting_commit() {
    assert_table_sweep(Arc::new(InMemory::new())).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an isolated RustFS bucket"]
async fn rustfs_repository_sweep_preserves_tagged_rows() {
    let value = |name| std::env::var(name).unwrap();
    let endpoint = value("CRAB_HTTP_CELL_TEST_ENDPOINT");
    assert_eq!(
        url::Url::parse(&endpoint).unwrap().host_str(),
        Some("127.0.0.1")
    );
    let store = crab_storage::build_explicit_store(
        &value("CRAB_HTTP_CELL_TEST_BUCKET"),
        crab_storage::ObjectStoreCredentials::Aws {
            access_key_id: value("AWS_ACCESS_KEY_ID"),
            secret_access_key: value("AWS_SECRET_ACCESS_KEY"),
            session_token: None,
            region: "us-east-1".into(),
        },
        Some(&endpoint),
        true,
    )
    .unwrap();
    let prefix = format!(
        "{}/table-gc-{}",
        value("CRAB_HTTP_CELL_TEST_PREFIX"),
        Uuid::now_v7()
    );
    let store = object_store::prefix::PrefixStore::new(Arc::clone(store.inner()), prefix);
    assert_table_sweep(Arc::new(store)).await;
}
