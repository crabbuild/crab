use super::{Bucket, Host, ShutdownMode, rustfs_buckets};
use crate::{
    CellDurabilityMode,
    cells::{
        Address,
        package_registry::{
            RegistryVisibility, UpdateRegistryPolicyInput,
            tokens::{ListTokens, ListTokensInput, RevokeToken, RevokeTokenInput, TokenScope},
        },
    },
    packages,
    storage_root::StorageRoot,
    tests::tls::IdentityFiles,
};
use crab_storage::Store;
use reqwest::{Client, StatusCode};
use std::{path::Path, sync::Arc, time::Instant};
use uuid::Uuid;

fn memory() -> Store {
    Store::new(Arc::new(object_store::memory::InMemory::new()))
}

async fn start(
    local: &Path,
    name: &str,
    files: &IdentityFiles,
    bucket: (Bucket, Bucket),
    store: Store,
) -> Host {
    Host::start_with_catalog(
        local,
        name,
        files,
        bucket,
        CellDurabilityMode::Object,
        Some(StorageRoot::memory(store, "registry-recovery")),
    )
    .await
}

const ASSET: &str = "/pkg/acme/releases/generic/tool/1/file.bin";

async fn publish(client: &Client, host: &Host, token: &str, version: u8) -> Uuid {
    let url = format!(
        "{}/pkg/acme/releases/generic/tool/{version}/file.bin?tag=stable",
        host.origin
    );
    let response = client
        .put(url)
        .bearer_auth(token)
        .body(vec![version; 8192])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let result: serde_json::Value = response.json().await.unwrap();
    serde_json::from_value(result["publication_id"].clone()).unwrap()
}

struct Proof {
    registry: Uuid,
    reader: String,
    revoked: String,
    request: crate::cells::MutationIdentity,
    revocation: RevokeTokenInput,
    revision: u64,
}

impl Proof {
    async fn verify(&self, host: &Host) {
        let client = Client::new();
        let url = format!("{}{ASSET}", host.origin);
        let bytes = client
            .get(&url)
            .bearer_auth(&self.reader)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert_eq!(bytes.as_ref(), &[1; 8192]);
        let denied = client
            .get(&url)
            .bearer_auth(&self.revoked)
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
        let registry = packages::get_registry_by_id(host.server.as_ref().unwrap(), self.registry)
            .await
            .unwrap()
            .unwrap();
        assert!(registry.writes_paused);
        assert!(registry.short_lived_writers);
        assert_eq!(
            (registry.stored_bytes, registry.quota_bytes),
            (16384, 16384)
        );
        let tags = packages::package_tags(host.server.as_ref().unwrap(), self.registry, "tool")
            .await
            .unwrap();
        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0].version, "2");
        let target = Address::PackageRegistry(self.registry);
        let replay = host
            .cells
            .client
            .command::<RevokeToken>(target, self.request, self.revocation.clone())
            .await
            .unwrap();
        assert!(replay.output);
        assert_eq!(replay.receipt.revision, self.revision);
        let page = host
            .cells
            .client
            .query::<ListTokens>(
                target,
                Some(replay.receipt),
                ListTokensInput {
                    before: None,
                    limit: 10,
                },
            )
            .await
            .unwrap()
            .output;
        assert_eq!(page.tokens.len(), 2);
        assert_eq!(
            page.tokens
                .iter()
                .filter(|t| t.revoked_at_ms.is_some())
                .count(),
            1
        );
    }
}

async fn handoff(first: Host, second: Host) -> Proof {
    let server = first.server.as_ref().unwrap();
    let reg = packages::create_registry(
        server,
        "acme",
        "releases",
        "generic",
        "Releases".into(),
        String::new(),
        RegistryVisibility::Private,
        "local",
        Uuid::now_v7(),
    )
    .await
    .unwrap();
    let writer = packages::create_registry_token(
        server,
        reg.id,
        "publisher".into(),
        TokenScope::Write,
        Some(crate::cells::unix_now_ms().unwrap() as u64 + 900_000),
        "local",
    )
    .await
    .unwrap();
    let reader = packages::create_registry_token(
        server,
        reg.id,
        "reader".into(),
        TokenScope::Read,
        None,
        "local",
    )
    .await
    .unwrap();
    let client = Client::new();
    let publication = publish(&client, &second, &writer.secret, 1).await;
    publish(&client, &first, &writer.secret, 2).await;
    let policy = |expected_policy_revision, writes_paused| UpdateRegistryPolicyInput {
        expected_policy_revision,
        writes_paused: Some(writes_paused),
        quota_bytes: Some(16384),
        publisher_teams: None,
        short_lived_writers: Some(true),
        display_name: None,
        description: None,
        visibility: None,
        actor: "local".into(),
    };
    let paused =
        packages::update_registry_policy(server, reg.id, policy(reg.policy_revision, true))
            .await
            .unwrap();
    let started = Instant::now();
    first.stop(ShutdownMode::Handoff).await;
    let blocked = client
        .put(format!(
            "{}/pkg/acme/releases/generic/tool/3/file.bin",
            second.origin
        ))
        .bearer_auth(&writer.secret)
        .body("paused")
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status(), StatusCode::FORBIDDEN);
    let server = second.server.as_ref().unwrap();
    let resumed =
        packages::update_registry_policy(server, reg.id, policy(paused.policy_revision, false))
            .await
            .unwrap();
    // Replay the original PUT after ownership changes, as after a lost response.
    assert_eq!(
        publish(&client, &second, &writer.secret, 1).await,
        publication
    );
    eprintln!(
        "registry owner handoff through successful retry {:?}",
        started.elapsed()
    );
    packages::update_registry_policy(server, reg.id, policy(resumed.policy_revision, true))
        .await
        .unwrap();
    let request = crate::app::mutation_identity().unwrap();
    let revocation = RevokeTokenInput {
        token_id: writer.summary.token_id,
        actor: "local".into(),
    };
    let revoked = second
        .cells
        .client
        .command::<RevokeToken>(
            Address::PackageRegistry(reg.id),
            request,
            revocation.clone(),
        )
        .await
        .unwrap();
    let proof = Proof {
        registry: reg.id,
        reader: reader.secret,
        revoked: writer.secret,
        request,
        revocation,
        revision: revoked.receipt.revision,
    };
    proof.verify(&second).await;
    second.stop(ShutdownMode::Preserve).await;
    proof
}

#[tokio::test(flavor = "multi_thread")]
async fn registry_handoff_and_isolated_backup_preserve_grants_receipts_tags_and_bytes() {
    let local = tempfile::tempdir().unwrap();
    let files = IdentityFiles::generate();
    let path = local.path().join("objects.sqlite");
    let bucket = Bucket::open_dev(&path).unwrap();
    let buckets = (bucket.clone(), bucket);
    let store = memory();
    let first = start(
        local.path(),
        "registry-one",
        &files,
        buckets.clone(),
        store.clone(),
    )
    .await;
    let second = start(local.path(), "registry-two", &files, buckets, store.clone()).await;
    let proof = handoff(first, second).await;

    // Both nodes have drained. Copy the metadata bucket and all payloads into
    // independent stores so a missing object cannot be read from the original.
    let restored = tempfile::tempdir().unwrap();
    let copy = restored.path().join("backup.sqlite");
    rusqlite::Connection::open(path)
        .unwrap()
        .execute("VACUUM INTO ?1", [copy.to_str().unwrap()])
        .unwrap();
    let backup = memory();
    for object in store
        .list_prefix(&object_store::path::Path::default())
        .await
        .unwrap()
    {
        let (bytes, _) = store.get_with_etag(&object.location).await.unwrap();
        backup.put_exact(&object.location, bytes).await.unwrap();
    }
    let started = Instant::now();
    let bucket = Bucket::open_dev(&copy).unwrap();
    let host = start(
        restored.path(),
        "registry-restore",
        &files,
        (bucket.clone(), bucket),
        backup,
    )
    .await;
    proof.verify(&host).await;
    eprintln!(
        "registry backup open through verified reads {:?}",
        started.elapsed()
    );
    host.stop(ShutdownMode::Preserve).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires isolated loopback RustFS"]
async fn rustfs_registry_handoff_preserves_bytes_and_authorization() {
    let local = tempfile::tempdir().unwrap();
    let files = IdentityFiles::generate();
    let store = crate::tests::http::rustfs_store("registry");
    let buckets = rustfs_buckets();
    let first = start(
        local.path(),
        "registry-one",
        &files,
        buckets(),
        store.clone(),
    )
    .await;
    let second = start(local.path(), "registry-two", &files, buckets(), store).await;
    handoff(first, second).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires isolated RustFS, candidate and previous server executables"]
async fn rustfs_coordinated_registry_upgrade_and_rollback() {
    use super::process::{ProcessFixture, get_session, login, provision, run, stop};
    use reqwest::{Method, header};
    use serde_json::{Value, json};

    let mut fixture = ProcessFixture::new("registry-cutover").await;
    let previous =
        std::path::PathBuf::from(std::env::var_os("CRAB_HTTP_CELL_TEST_PREVIOUS_BINARY").unwrap());
    let candidate = std::mem::replace(&mut fixture.binary, previous.clone());
    assert_ne!(
        candidate.canonicalize().unwrap(),
        previous.canonicalize().unwrap()
    );
    let origin = &fixture.first.origin;
    let old = fixture.start(&fixture.first).await;
    run(fixture
        .command(&fixture.first)
        .args(["cells", "initialize-directory"]))
    .await;
    fixture.prepare_account_audit(&fixture.first).await;
    run(fixture
        .command(&fixture.first)
        .args(["accounts", "prepare-credentials"]))
    .await;
    let client = &fixture.client;
    provision(client, origin, "alice-id").await;
    let cookie = login(client, origin, "/").await;
    let session = get_session(client, origin, &cookie).await;
    let request = |method, path: &str| {
        client
            .request(method, format!("{origin}{path}"))
            .header(header::ORIGIN, origin)
            .header(header::COOKIE, &cookie)
            .header("x-csrf-token", session["csrf"].as_str().unwrap())
    };
    let create = |path: &str, data: Value| {
        let builder = request(Method::POST, path).json(&data);
        async move {
            builder
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };
    create(
        "/api/profile",
        json!({"request_id":Uuid::now_v7(),"handle":"alice","name":"Alice"}),
    )
    .await;
    create(
        "/api/organizations",
        json!({"id":Uuid::now_v7(),"handle":"acme","name":"Registry qualification"}),
    )
    .await;
    let catalog = "/api/owners/acme/package-registries";
    let record = create(catalog, json!({"slug":"releases","ecosystem":"generic"})).await;
    for i in 1..12 {
        create(
            catalog,
            json!({"slug":format!("tools-{i}"),"ecosystem":"generic"}),
        )
        .await;
    }
    let root = format!("/api/package-registries/{}", record["id"].as_str().unwrap());
    let tokens = format!("{root}/tokens");
    let writer = create(&tokens, json!({"scope":"write","name":"publisher"})).await;
    let reader = create(&tokens, json!({"scope":"read","name":"consumer"})).await;
    let write_key = writer["secret"].as_str().unwrap();
    let read_key = reader["secret"].as_str().unwrap();
    let upload = |origin: &str, version: u8| {
        let url = format!("{origin}/pkg/acme/releases/generic/tool/{version}/file.bin");
        client
            .put(url)
            .bearer_auth(write_key)
            .body(vec![version; 8192])
            .send()
    };
    assert_eq!(
        upload(origin, 1).await.unwrap().status(),
        StatusCode::CREATED
    );
    stop(old).await;

    // Quiesce both writers at each boundary. Each version must read the
    // preceding version's data on the other replica, including revocations.
    for (binary, upgrading) in [(candidate, true), (previous, false)] {
        fixture.binary = binary;
        let started = Instant::now();
        let first = fixture.start(&fixture.first).await;
        let second = fixture.start(&fixture.second).await;
        let peer = &fixture.second.origin;
        for pass in ["first", "warm"] {
            let begin = Instant::now();
            let page: Value = request(Method::GET, catalog)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(page["registries"].as_array().unwrap().len(), 12);
            assert_eq!(page["registries"][0]["id"], record["id"]);
            eprintln!("registry catalog {pass} with usage {:?}", begin.elapsed());
        }
        if upgrading {
            assert_eq!(upload(peer, 2).await.unwrap().status(), StatusCode::CREATED);
            let id = writer["summary"]["token_id"].as_str().unwrap();
            request(Method::DELETE, &format!("{tokens}/{id}"))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
        }
        let path = if upgrading {
            format!("{tokens}?limit=1")
        } else {
            tokens.clone()
        };
        let page: Value = request(Method::GET, &path)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        if upgrading {
            assert_eq!(page["more"], true);
        } else {
            assert_eq!(page["tokens"].as_array().unwrap().len(), 2);
        }
        for node in [origin, peer] {
            assert_eq!(
                upload(node, 3).await.unwrap().status(),
                StatusCode::UNAUTHORIZED
            );
            for version in [1_u8, 2] {
                let url = format!("{node}/pkg/acme/releases/generic/tool/{version}/file.bin");
                let response = client
                    .get(url)
                    .bearer_auth(read_key)
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
                assert_eq!(
                    response.bytes().await.unwrap().as_ref(),
                    vec![version; 8192]
                );
            }
        }
        eprintln!(
            "registry cutover upgrading={upgrading} through verified reads {:?}",
            started.elapsed()
        );
        fixture.handoff(&fixture.second, second).await;
        stop(first).await;
    }
}
