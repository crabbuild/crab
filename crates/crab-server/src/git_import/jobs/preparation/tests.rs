use super::*;
use serde_json::json;
use tokio_util::sync::CancellationToken;

pub(crate) const JOB: Uuid = Uuid::from_bytes([4; 16]);
const ACCOUNT: Uuid = Uuid::from_bytes([1; 16]);
const OPERATOR: Uuid = Uuid::from_bytes([2; 16]);
const SOURCE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

pub(crate) fn legacy() -> Value {
    // Frozen unversioned v1 wire fields, independent of the current Document.
    // The request digest comes from the original compact four-string intent.
    json!({
        "digest":"3080c0c4f9846aa21b114ee12534bbc1e8cbc34313f9051056731057bf9194b3",
        "expires_at_ms":0,
        "status":{"id":JOB,"source":"https://github.com/crabbuild/fixture.git","owner":"team","name":"retained","visibility":"private","state":"failed","message":"Worker stopped","resumable":true},
        "lease":"05050505-0505-0505-0505-050505050505",
        "description":"Retained description",
        "snapshot":{"default_branch":"main","refs_digest":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}
    })
}

pub(crate) async fn seed(
    root: &StorageRoot,
    origin: Origin,
) -> (Query, Bytes, object_store::path::Path) {
    let path = legacy_path(root, &origin, JOB);
    let body = Bytes::from(serde_json::to_vec(&legacy()).unwrap());
    root.store
        .create_strict_with_etag(&path, body.clone())
        .await
        .unwrap();
    (
        Query {
            origin,
            jobs: vec![JOB],
        },
        body,
        path,
    )
}

fn root() -> StorageRoot {
    StorageRoot::memory(
        crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new())),
        "retained-imports",
    )
}

fn origin() -> Origin {
    Origin::Account {
        identity: IdentityKey {
            issuer: "https://legacy.example".into(),
            subject: "alice-id".into(),
        },
    }
}

#[test]
fn retained_scope_and_destination_match_the_frozen_v1_recipe() {
    let origin = origin();
    assert_eq!(
        (origin.legacy_scope(), origin.destination(JOB)),
        (
            "008abc6b70bfd1de99690ce25e4977489ba0143b4a2dc90111e5f50c66e711c1".into(),
            Uuid::parse_str("377534f1-c151-8d75-9874-5580154dadf3").unwrap(),
        )
    );
}

#[tokio::test]
async fn an_interrupted_copy_is_unusable_until_its_exact_frame_finishes() {
    let root = root();
    let (query, _, _) = seed(&root, origin()).await;
    let frame = inspect(&root, query.clone(), SOURCE, Some(ACCOUNT))
        .await
        .unwrap();
    let digest = frame.digest.clone();
    let destination = frame.entries[0].destination;
    let target = frame.target.unwrap();
    let intent = Intent {
        receipt: Receipt {
            schema_version: 1,
            digest: digest.clone(),
            source: SOURCE.into(),
            query: query.clone(),
            actor: OPERATOR,
            reason: "Preserve retained imports".into(),
            occurred_at_ms: 1,
            entries: frame.entries.clone(),
            complete: false,
        },
        target,
        targets: frame.targets.clone(),
    };
    root.store
        .create_strict_with_etag(
            &receipt_path(&root, &digest).unwrap(),
            Bytes::from(serde_json::to_vec(&intent).unwrap()),
        )
        .await
        .unwrap();
    let jobs = Jobs::new(&root, AccountAuthority::Account { account: ACCOUNT });
    root.store
        .create_strict_with_etag(
            &jobs.path(JOB),
            Bytes::from(serde_json::to_vec(&intent.targets[0]).unwrap()),
        )
        .await
        .unwrap();
    assert!(matches!(
        jobs.status(JOB).await,
        Err(ImportError::Unavailable)
    ));
    let pending = inventory::scan(
        &root,
        SOURCE,
        inventory::Query::default(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(
        matches!(&pending.entries[0].preparation, inventory::Coverage::Pending { frame } if frame == &digest)
    );
    let recovered = inspect(&root, query, SOURCE, Some(ACCOUNT))
        .await
        .unwrap()
        .prepare(
            &root,
            OPERATOR,
            "Preserve retained imports".into(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let document = jobs.document(JOB).await.unwrap().unwrap().0;
    assert_eq!(
        (recovered.complete, document.destination),
        (true, destination)
    );
}

#[tokio::test]
async fn changed_source_is_refused_before_creating_a_preparation_intent() {
    let root = root();
    let (query, _, path) = seed(&root, origin()).await;
    let frame = inspect(&root, query, SOURCE, Some(ACCOUNT)).await.unwrap();
    let digest = frame.digest.clone();
    let mut changed = legacy();
    changed["description"] = "Changed source".into();
    root.store
        .put_overwrite(&path, Bytes::from(serde_json::to_vec(&changed).unwrap()))
        .await
        .unwrap();
    let result = frame
        .prepare(
            &root,
            OPERATOR,
            "Preserve retained imports".into(),
            &CancellationToken::new(),
        )
        .await;
    assert!(matches!(result, Err(Error::Conflict)));
    assert!(status(&root, &digest).await.unwrap().is_none());
}

#[tokio::test]
async fn an_active_original_worker_prevents_preparation() {
    let root = root();
    let (query, _, path) = seed(&root, origin()).await;
    let mut active = legacy();
    active["status"]["state"] = "running".into();
    let expires = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        + 60_000;
    active["expires_at_ms"] = serde_json::to_value(expires).unwrap();
    root.store
        .put_overwrite(&path, Bytes::from(serde_json::to_vec(&active).unwrap()))
        .await
        .unwrap();
    let frame = inspect(&root, query, SOURCE, Some(ACCOUNT)).await.unwrap();
    let digest = frame.digest.clone();
    assert!(matches!(frame.issues.as_slice(), [Issue::ActiveJob { job }] if *job == JOB));
    let result = frame
        .prepare(
            &root,
            OPERATOR,
            "Preserve retained imports".into(),
            &CancellationToken::new(),
        )
        .await;
    assert!(matches!(result, Err(Error::Invalid(_))));
    assert!(status(&root, &digest).await.unwrap().is_none());
}

#[tokio::test]
async fn original_local_jobs_keep_local_authority_without_an_account_mapping() {
    let root = root();
    let (query, original, path) = seed(&root, Origin::Local).await;
    let frame = inspect(&root, query, SOURCE, None).await.unwrap();
    let destination = frame.entries[0].destination;
    frame
        .prepare(
            &root,
            OPERATOR,
            "Prepare local import".into(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let jobs = Jobs::new(&root, AccountAuthority::Local);
    let (document, _) = jobs.document(JOB).await.unwrap().unwrap();
    let untouched = root
        .store
        .get_with_etag_bounded(&path, MAX_JOB_BYTES)
        .await
        .unwrap()
        .0;
    assert_eq!(
        (document.scope, document.destination, untouched),
        (Scope::Local, destination, original)
    );
}
