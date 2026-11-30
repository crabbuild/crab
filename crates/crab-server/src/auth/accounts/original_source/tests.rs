use super::*;
use crate::{
    app::mutation_identity,
    auth::accounts::Managed,
    cells::directory::{
        connections::platform::lifecycle::{
            Disable, DisableInput, GetLifecycle, GetRuntime, Outcome,
        },
        identities::LookupIdentity,
    },
    tests::http::{Harness, credential_authority::independent_connection, management::request},
};
use axum::http::{HeaderMap, StatusCode, header};
use serde_json::{Value, json};

const ROUTE: &str = "/internal/accounts/original-source";

async fn inspect(h: &Harness) -> Value {
    let (status, frame) = request(&h.server, "GET", ROUTE, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{frame}");
    frame
}

fn qualification(frame: &Value, actor: Uuid) -> Value {
    json!({
        "expected_source":frame["source"],
        "expected_preparation_digest":frame["preparation_digest"],
        "connection":frame["preparation"]["connection"],
        "actor":actor,
        "reason":"Qualify the exact original lifecycle namespace",
        "writers_drained":true,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn private_qualification_closes_both_source_variants_until_exact_operator_proof_is_persisted()
{
    let h = Harness::with_ci_key("original-lifecycle").await;
    let auth = h.server.auth.as_ref().unwrap();
    let cookie = h.login().await;
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    let original = auth.principal(&headers).await.unwrap();
    let account = original.account_id().unwrap();
    let second = independent_connection(&h, account, &original.identity().unwrap()).await;
    let independent_cookie = h.login_connection(second).await;
    headers.insert(header::COOKIE, independent_cookie.parse().unwrap());
    let independent = auth.principal(&headers).await.unwrap();
    let initial = inspect(&h).await;
    assert_eq!(initial["qualified"], true);
    let path = auth.state.original_source_path();
    auth.state.store.delete(&path).await.unwrap();
    assert!(matches!(
        auth.original_identity("new-subject").await,
        Err(AuthError::PreparationRequired)
    ));
    assert!(!auth.account_state(account).await.unwrap().suspended);
    for principal in [&original, &independent] {
        let parent = principal.user_session().unwrap();
        let key = crate::cells::directory::IdentityKey {
            issuer: parent.identity.issuer.clone(),
            subject: parent.identity.subject.clone(),
        };
        assert!(matches!(
            auth.state
                .validate_identity_context(&parent.context.identity, account, &key)
                .await,
            Err(AuthError::PreparationRequired)
        ));
    }
    let unavailable = h
        .http
        .get(format!("{}/api/session", h.origin))
        .header(header::COOKIE, &independent_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(unavailable.status(), StatusCode::SERVICE_UNAVAILABLE);
    let frame = inspect(&h).await;
    assert_eq!(frame["qualified"], false);
    assert!(frame["qualification"].is_null());
    let input = qualification(&frame, account);
    for changed in ["actor", "source", "connection", "preparation", "drained"] {
        let mut invalid = input.clone();
        match changed {
            "actor" => invalid["actor"] = json!(Uuid::now_v7()),
            "source" => invalid["expected_source"] = json!("00".repeat(32)),
            "connection" => invalid["connection"] = json!(second),
            "preparation" => invalid["expected_preparation_digest"] = json!(vec![0u8; 32]),
            "drained" => invalid["writers_drained"] = json!(false),
            _ => {}
        }
        let (status, body) = request(&h.server, "PUT", ROUTE, invalid).await;
        let expected = match changed {
            "actor" => StatusCode::UNAUTHORIZED,
            "drained" => StatusCode::BAD_REQUEST,
            _ => StatusCode::SERVICE_UNAVAILABLE,
        };
        assert_eq!(status, expected, "{changed}: {body}");
        assert!(auth.state.load_original_source().await.unwrap().is_none());
    }
    let first = request(&h.server, "PUT", ROUTE, input.clone()).await;
    assert_eq!(first.0, StatusCode::OK, "{}", first.1);
    let bytes = auth
        .state
        .store
        .get_with_etag_bounded(&path, MAX_BYTES)
        .await
        .unwrap()
        .0;
    assert_eq!(request(&h.server, "PUT", ROUTE, input.clone()).await, first);
    assert_eq!(
        auth.state
            .store
            .get_with_etag_bounded(&path, MAX_BYTES)
            .await
            .unwrap()
            .0,
        bytes
    );
    let mut different = input;
    different["reason"] = json!("A different intent cannot replace the source receipt");
    assert_eq!(
        request(&h.server, "PUT", ROUTE, different).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        auth.state
            .store
            .get_with_etag_bounded(&path, MAX_BYTES)
            .await
            .unwrap()
            .0,
        bytes
    );
    assert_eq!(inspect(&h).await["qualified"], true);
    assert_eq!(
        h.json("/api/session", &cookie).await["account"],
        json!(account)
    );
    assert_eq!(
        h.json("/api/session", &independent_cookie).await["account"],
        json!(account)
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn original_provisioning_remains_available_while_login_is_stopped_and_before_first_binding() {
    let h = Harness::with_ci_key("stopped-original-lifecycle").await;
    let auth = h.server.auth.as_ref().unwrap();
    let initial = h.initial_connection().await;
    let actor = h.account_id("alice-id").await;
    let identity = auth.original_identity("not-yet-enrolled").await.unwrap();
    let cells = h.server.cells.as_ref().unwrap();
    assert!(
        cells
            .query::<LookupIdentity>(Address::Directory, None, identity.clone())
            .await
            .unwrap()
            .output
            .is_none()
    );
    let current = cells
        .query::<GetLifecycle>(Address::Directory, None, initial.connection)
        .await
        .unwrap()
        .output
        .unwrap();
    let stopped = cells
        .command::<Disable>(
            Address::Directory,
            mutation_identity().unwrap(),
            DisableInput {
                actor,
                connection: initial.connection,
                expected_version: current.version,
                reason: "Stop sign-in while preserving deprovisioning".into(),
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(stopped, Outcome::Applied(_)));
    assert!(
        cells
            .query::<GetRuntime>(Address::Directory, None, initial.connection)
            .await
            .unwrap()
            .output
            .is_none()
    );
    assert_eq!(
        auth.original_identity("not-yet-enrolled").await.unwrap(),
        identity
    );
    let managed = Managed {
        id: Uuid::now_v7(),
        version: 1,
        active: false,
    };
    auth.apply_managed(&identity, managed).await.unwrap();
    assert!(
        auth.provisioning_state(&identity)
            .await
            .unwrap()
            .suspended(true)
    );
    let path = auth
        .state
        .provisioning_path(&identity.identity.issuer, &identity.identity.subject);
    let bytes = auth
        .state
        .store
        .get_with_etag_bounded(&path, 1024)
        .await
        .unwrap()
        .0;
    let mut foreign = identity.clone();
    foreign.connection = Uuid::now_v7();
    assert!(matches!(
        auth.apply_managed(
            &foreign,
            Managed {
                version: 2,
                active: true,
                ..managed
            }
        )
        .await,
        Err(AuthError::Invalid)
    ));
    assert!(matches!(
        auth.provisioning_state(&foreign).await,
        Err(AuthError::Invalid)
    ));
    assert_eq!(
        auth.state
            .store
            .get_with_etag_bounded(&path, 1024)
            .await
            .unwrap()
            .0,
        bytes
    );
    assert!(
        cells
            .query::<LookupIdentity>(Address::Directory, None, identity)
            .await
            .unwrap()
            .output
            .is_none()
    );
    let current = auth.account_state(actor).await.unwrap();
    let held = auth
        .set_account_suspended(actor, current.revision, true)
        .await
        .unwrap();
    assert!(held.suspended);
    assert!(
        !auth
            .set_account_suspended(actor, held.revision, false)
            .await
            .unwrap()
            .suspended
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn copied_namespace_proofs_refuse_foreign_transport_or_root_without_overwriting_evidence() {
    let h = Harness::with_ci_key("source-restore-fence").await;
    let auth = h.server.auth.as_ref().unwrap();
    let progress = auth.state.prepared_original().await.unwrap();
    auth.state.original_namespace(&progress).await.unwrap();
    let original = auth
        .state
        .store
        .get_with_etag_bounded(&auth.state.original_source_path(), MAX_BYTES)
        .await
        .unwrap()
        .0;
    let mut policy_change = auth.state.clone();
    policy_change.require_provisioning = !policy_change.require_provisioning;
    policy_change.original_namespace(&progress).await.unwrap();
    let mut foreign = auth.state.clone();
    foreign.store = foreign.store.clone().with_target_identity([0x55; 32]);
    assert!(matches!(
        foreign.original_namespace(&progress).await,
        Err(AuthError::OriginalSourceMismatch)
    ));
    let mut logout_moved = auth.state.clone();
    logout_moved.logout_prefix = "copied/.crab/http-server/v1/logout-replays".into();
    assert!(matches!(
        logout_moved.original_namespace(&progress).await,
        Err(AuthError::OriginalSourceMismatch)
    ));
    let mut copied = auth.state.clone();
    copied.prefix = "copied/.crab/http-server/v2/auth".into();
    copied.account_prefix = "copied/.crab/http-server/v2/accounts".into();
    copied.retained_account_prefix = "copied/.crab/http-server/v1/accounts".into();
    copied.scim_prefix = "copied/.crab/http-server/v1/auth".into();
    copied.logout_prefix = "copied/.crab/http-server/v1/logout-replays".into();
    let copied_path = copied.original_source_path();
    copied
        .store
        .create_strict(&copied_path, original.clone())
        .await
        .unwrap();
    assert!(matches!(
        copied.original_namespace(&progress).await,
        Err(AuthError::OriginalSourceMismatch)
    ));
    assert_eq!(
        copied
            .store
            .get_with_etag_bounded(&copied_path, MAX_BYTES)
            .await
            .unwrap()
            .0,
        original
    );
    // Reconstructing the in-memory owner over the same physical target keeps
    // the immutable association; restarting never adopts a new connection.
    auth.state
        .clone()
        .original_namespace(&progress)
        .await
        .unwrap();
    assert_eq!(
        auth.state
            .store
            .get_with_etag_bounded(&auth.state.original_source_path(), MAX_BYTES)
            .await
            .unwrap()
            .0,
        original
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn valid_maximum_github_metadata_receipts_remain_inspectable_with_the_bounded_reader() {
    let h = Harness::with_ci_key("large-original-source").await;
    let auth = h.server.auth.as_ref().unwrap();
    let path = auth.state.original_source_path();
    let original = auth
        .state
        .store
        .get_with_etag_bounded(&path, MAX_BYTES)
        .await
        .unwrap()
        .0;
    let long_url = |suffix: &str| {
        let base = "https://identity.example/";
        format!(
            "{base}{}{suffix}",
            "🦀".repeat(4096 - base.len() - suffix.len())
        )
    };
    let record = Qualification {
        format: FORMAT,
        source: auth.state.lifecycle_source().unwrap(),
        connection: Uuid::now_v7(),
        connection_version: 1,
        client: ClientConfig::GitHub {
            issuer: long_url(""),
            client_id: "🦀".repeat(1024),
            client_secret_file: std::path::PathBuf::from(format!("/{}", "🦀".repeat(4095))),
            endpoints: crate::GitHubConfig {
                authorize_url: long_url(""),
                token_url: long_url(""),
                api_url: long_url("/"),
            },
        },
        preparation_digest: [7; 32],
        actor: h.account_id("alice-id").await,
        reason: "Preserve a complete valid descriptor for inspection".into(),
        created_at: 1,
    };
    record.client.validate().unwrap();
    let bytes = Bytes::from(serde_json::to_vec(&record).unwrap());
    assert!(bytes.len() > 64 * 1024);
    assert!(bytes.len() as u64 <= MAX_BYTES);
    auth.state
        .store
        .put_overwrite(&path, bytes.clone())
        .await
        .unwrap();
    assert_eq!(
        auth.state.load_original_source().await.unwrap(),
        Some(record)
    );
    assert_eq!(
        auth.state
            .store
            .get_with_etag_bounded(&path, MAX_BYTES)
            .await
            .unwrap()
            .0,
        bytes
    );
    // Supporting the maximum valid envelope does not assign its different
    // connection to this installation's original namespace.
    assert!(matches!(
        auth.state
            .original_namespace(&auth.state.prepared_original().await.unwrap())
            .await,
        Err(AuthError::OriginalSourceMismatch)
    ));
    auth.state
        .store
        .put_overwrite(&path, original)
        .await
        .unwrap();
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn qualification_binds_shipped_logout_namespace_and_never_retargets_a_retained_old_certificate()
 {
    let h = Harness::new(false).await;
    let auth = h.server.auth.as_ref().unwrap();
    let frame = inspect(&h).await;
    assert_eq!(frame["qualified"], true);
    let actor = h.account_id("alice-id").await;
    let path = auth.state.original_source_path();
    let (bytes, version) = auth
        .state
        .store
        .get_with_etag_bounded(&path, MAX_BYTES)
        .await
        .unwrap();
    let mut retained: Qualification = serde_json::from_slice(&bytes).unwrap();
    // Exact predecessor source commitment omitted the logout authority prefix.
    // It is unshipped, but an unknown existing certificate must remain intact.
    let namespaces = [
        &auth.state.prefix,
        &auth.state.account_prefix,
        &auth.state.retained_account_prefix,
        &auth.state.scim_prefix,
    ];
    let target = auth
        .state
        .store
        .read_prefix_target_identity(&Path::from(auth.state.prefix.as_str()));
    let identity = auth.state.store.bucket_identity();
    let previous = blake3::Hash::from_bytes(blake3::derive_key(
        "crab original lifecycle namespace source v1",
        &serde_json::to_vec(&(
            target,
            identity.cloud,
            &identity.host,
            &identity.container,
            namespaces,
            &auth.state.original_client,
        ))
        .unwrap(),
    ))
    .to_hex()
    .to_string();
    assert_ne!(retained.source, previous);
    retained.source = previous;
    auth.state
        .store
        .update(
            &path,
            Bytes::from(serde_json::to_vec(&retained).unwrap()),
            version,
        )
        .await
        .unwrap();
    let before = auth
        .state
        .store
        .get_with_etag_bounded(&path, MAX_BYTES)
        .await
        .unwrap();
    let current = inspect(&h).await;
    assert_eq!(current["qualified"], false);
    assert_eq!(current["qualification"]["source"], json!(retained.source));
    assert!(matches!(
        auth.state
            .original_namespace(&auth.state.prepared_original().await.unwrap())
            .await,
        Err(AuthError::OriginalSourceMismatch)
    ));
    let (status, _) = request(&h.server, "PUT", ROUTE, qualification(&current, actor)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let after = auth
        .state
        .store
        .get_with_etag_bounded(&path, MAX_BYTES)
        .await
        .unwrap();
    assert_eq!(after.0, before.0);
    assert_eq!(after.1.e_tag, before.1.e_tag);
    assert_eq!(after.1.version, before.1.version);
    h.close().await;
}
