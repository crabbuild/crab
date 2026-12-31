use super::*;
use crate::tier::provider::{Provider, TierPlan, TierRule, Transition};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::State;
use axum::http::{Request, StatusCode};
use std::sync::{Arc, Mutex};

#[derive(Debug)]
struct TestCredential;

#[async_trait::async_trait]
impl azure_core::auth::TokenCredential for TestCredential {
    async fn get_token(
        &self,
        _scopes: &[&str],
    ) -> azure_core::Result<azure_core::auth::AccessToken> {
        let expires_on =
            azure_core::date::parse_rfc3339("2099-01-01T00:00:00Z").map_err(|error| {
                azure_core::Error::with_message(
                    azure_core::error::ErrorKind::DataConversion,
                    || format!("test token timestamp: {error}"),
                )
            })?;
        Ok(azure_core::auth::AccessToken::new("test-token", expires_on))
    }

    async fn clear_cache(&self) -> azure_core::Result<()> {
        Ok(())
    }
}

#[derive(Clone, Default)]
struct ArmRequests(Arc<Mutex<Vec<(String, String, String, String, Vec<u8>)>>>);

async fn arm_handler(
    State(requests): State<ArmRequests>,
    request: Request<Body>,
) -> (StatusCode, [(String, String); 1], Body) {
    let method = request.method().to_string();
    let uri = request.uri().to_string();
    let authorization = request
        .headers()
        .get(reqwest::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let if_match = request
        .headers()
        .get(reqwest::header::IF_MATCH)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let body = to_bytes(request.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap_or_default()
        .to_vec();
    requests
        .0
        .lock()
        .unwrap()
        .push((method.clone(), uri, authorization, if_match, body));

    match method.as_str() {
        "GET" => (
            StatusCode::OK,
            [("etag".to_owned(), "\"v1\"".to_owned())],
            Body::from(
                r#"{"properties":{"policy":{"rules":[{"enabled":true,"name":"user-cleanup","type":"Lifecycle","definition":{}}]}}}"#,
            ),
        ),
        "PUT" => (
            StatusCode::OK,
            [("etag".to_owned(), "\"v2\"".to_owned())],
            Body::from("{}"),
        ),
        "DELETE" => (
            StatusCode::NO_CONTENT,
            [("etag".to_owned(), "\"v3\"".to_owned())],
            Body::empty(),
        ),
        _ => (
            StatusCode::METHOD_NOT_ALLOWED,
            [("etag".to_owned(), "\"v1\"".to_owned())],
            Body::empty(),
        ),
    }
}

async fn test_arm_server() -> (String, ArmRequests, tokio::task::JoinHandle<()>) {
    let requests = ArmRequests::default();
    let app = Router::new()
        .fallback(arm_handler)
        .with_state(requests.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{address}"), requests, task)
}

fn authenticated_test_provider(endpoint: &str) -> AzureLifecycleProvider {
    let mut provider = AzureLifecycleProvider::with_credential(
        "account/name".into(),
        "container".into(),
        "subscription/id".into(),
        "resource group".into(),
        Arc::new(TestCredential),
    );
    provider.management_endpoint = endpoint.to_owned();
    provider
}

/// Helper to render a plan and return the JSON as a string.
fn render_json(plan: &TierPlan) -> String {
    let rendered = render(plan).expect("render should succeed");
    assert_eq!(rendered.format, Format::Json);
    String::from_utf8(rendered.body).expect("JSON should be valid UTF-8")
}

fn cool_transition(days: u32) -> Transition {
    Transition {
        days,
        to_class: StorageClass::AzureCool,
    }
}

fn archive_transition(days: u32) -> Transition {
    Transition {
        days,
        to_class: StorageClass::AzureArchive,
    }
}

// ── Snapshot: basic Cool transition ──────────────────────────────

#[test]
fn snapshot_basic_cool_transition() {
    let plan = TierPlan {
        provider: Provider::Azure,
        rules: vec![TierRule {
            id: "crab-xorbs".into(),
            prefix: ".crab/xorbs/".into(),
            transitions: vec![cool_transition(30)],
            noncurrent_expiration_days: None,
            min_object_size_bytes: None,
        }],
        versioning_enabled: false,
        object_lock_enabled: false,
    };

    let json = render_json(&plan);
    insta::assert_snapshot!("azure_basic_cool_transition", json);
}

// ── Snapshot: multiple transitions (Cool + Archive) ─────────────

#[test]
fn snapshot_multiple_transitions() {
    let plan = TierPlan {
        provider: Provider::Azure,
        rules: vec![TierRule {
            id: "crab-xorbs".into(),
            prefix: ".crab/xorbs/".into(),
            transitions: vec![cool_transition(30), archive_transition(180)],
            noncurrent_expiration_days: None,
            min_object_size_bytes: None,
        }],
        versioning_enabled: false,
        object_lock_enabled: false,
    };

    let json = render_json(&plan);
    insta::assert_snapshot!("azure_multiple_transitions", json);
}

// ── JSON validity ───────────────────────────────────────────────

#[test]
fn output_is_valid_json_with_expected_fields() {
    let plan = TierPlan {
        provider: Provider::Azure,
        rules: vec![TierRule {
            id: "crab-xorbs".into(),
            prefix: ".crab/xorbs/".into(),
            transitions: vec![cool_transition(30)],
            noncurrent_expiration_days: None,
            min_object_size_bytes: None,
        }],
        versioning_enabled: false,
        object_lock_enabled: false,
    };

    let rendered = render(&plan).expect("render should succeed");
    let parsed: serde_json::Value =
        serde_json::from_slice(&rendered.body).expect("should be valid JSON");

    // Verify top-level structure.
    let rules = parsed
        .get("rules")
        .expect("should have rules key")
        .as_array()
        .expect("rules should be an array");
    assert_eq!(rules.len(), 1);

    // Verify rule structure.
    let rule = &rules[0];
    assert_eq!(rule.get("enabled").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(rule.get("type").and_then(|v| v.as_str()), Some("Lifecycle"));
    assert!(rule.get("name").and_then(|v| v.as_str()).is_some());

    // Verify definition.
    let definition = rule.get("definition").expect("should have definition");
    let actions = definition.get("actions").expect("should have actions");
    let base_blob = actions.get("baseBlob").expect("should have baseBlob");
    let tier_to_cool = base_blob.get("tierToCool").expect("should have tierToCool");
    assert_eq!(
        tier_to_cool
            .get("daysAfterModificationGreaterThan")
            .and_then(|v| v.as_u64()),
        Some(30)
    );

    // Verify filters.
    let filters = definition.get("filters").expect("should have filters");
    let blob_types = filters
        .get("blobTypes")
        .and_then(|v| v.as_array())
        .expect("blobTypes should be an array");
    assert_eq!(blob_types.len(), 1);
    assert_eq!(blob_types[0].as_str(), Some("blockBlob"));

    let prefix_match = filters
        .get("prefixMatch")
        .and_then(|v| v.as_array())
        .expect("prefixMatch should be an array");
    assert_eq!(prefix_match.len(), 1);
    assert_eq!(prefix_match[0].as_str(), Some(".crab/xorbs/"));
}

// ── Rendered format is Json ─────────────────────────────────────

#[test]
fn rendered_format_is_json() {
    let plan = TierPlan {
        provider: Provider::Azure,
        rules: vec![TierRule {
            id: "crab-test".into(),
            prefix: ".crab/xorbs/".into(),
            transitions: vec![cool_transition(30)],
            noncurrent_expiration_days: None,
            min_object_size_bytes: None,
        }],
        versioning_enabled: false,
        object_lock_enabled: false,
    };

    let rendered = render(&plan).expect("render should succeed");
    assert_eq!(rendered.format, Format::Json);
    assert!(!rendered.body.is_empty());
}

// ── Rule IDs are sorted deterministically ───────────────────────

#[test]
fn rule_ids_sorted_deterministically() {
    let plan = TierPlan {
        provider: Provider::Azure,
        rules: vec![
            TierRule {
                id: "crab-z-rule".into(),
                prefix: ".crab/xorbs/".into(),
                transitions: vec![cool_transition(30)],
                noncurrent_expiration_days: None,
                min_object_size_bytes: None,
            },
            TierRule {
                id: "crab-a-rule".into(),
                prefix: ".crab/xorbs/".into(),
                transitions: vec![archive_transition(180)],
                noncurrent_expiration_days: None,
                min_object_size_bytes: None,
            },
        ],
        versioning_enabled: false,
        object_lock_enabled: false,
    };

    let rendered = render(&plan).expect("render should succeed");
    assert_eq!(rendered.rule_ids, vec!["crab-a-rule", "crab-z-rule"]);
}

// ── Azure tier action key mapping ───────────────────────────────

#[test]
fn azure_tier_action_key_mapping() {
    assert_eq!(azure_tier_action_key(StorageClass::AzureCool), "tierToCool");
    assert_eq!(azure_tier_action_key(StorageClass::AzureCold), "tierToCold");
    assert_eq!(
        azure_tier_action_key(StorageClass::AzureArchive),
        "tierToArchive"
    );
}

#[test]
fn azure_tier_action_key_non_azure_falls_back_to_cool() {
    assert_eq!(
        azure_tier_action_key(StorageClass::S3Standard),
        "tierToCool"
    );
    assert_eq!(
        azure_tier_action_key(StorageClass::GcsNearline),
        "tierToCool"
    );
    assert_eq!(azure_tier_action_key(StorageClass::Unknown), "tierToCool");
}

// ── AzureLifecycleProvider: kind ────────────────────────────────

#[test]
fn provider_kind_is_azure() {
    let provider =
        AzureLifecycleProvider::new_for_tests("testaccount".into(), "testcontainer".into());
    assert_eq!(provider.kind(), Provider::Azure);
}

// ── AzureLifecycleProvider: accessors ───────────────────────────

#[test]
fn provider_accessors() {
    let provider = AzureLifecycleProvider::new_for_tests("myaccount".into(), "mycontainer".into());
    assert_eq!(provider.storage_account(), "myaccount");
    assert_eq!(provider.container(), "mycontainer");
}

// ── AzureLifecycleProvider: render delegates ────────────────────

#[test]
fn provider_render_delegates_to_module_render() {
    let provider =
        AzureLifecycleProvider::new_for_tests("testaccount".into(), "testcontainer".into());

    let plan = TierPlan {
        provider: Provider::Azure,
        rules: vec![TierRule {
            id: "crab-test".into(),
            prefix: ".crab/xorbs/".into(),
            transitions: vec![cool_transition(30)],
            noncurrent_expiration_days: None,
            min_object_size_bytes: None,
        }],
        versioning_enabled: false,
        object_lock_enabled: false,
    };

    let rendered = provider.render(&plan).expect("render should succeed");
    assert_eq!(rendered.format, Format::Json);
    assert!(!rendered.body.is_empty());
    assert_eq!(rendered.rule_ids, vec!["crab-test"]);
}

#[tokio::test]
async fn authenticated_lifecycle_reads_arm_policy_and_etag() {
    let (endpoint, requests, server) = test_arm_server().await;
    let provider = authenticated_test_provider(&endpoint);

    let current = provider.get().await.unwrap().unwrap();
    assert_eq!(current.rule_ids, vec!["user-cleanup"]);
    assert_eq!(
        provider.cas_guard().await.unwrap(),
        Some(Guard::Etag("\"v1\"".into()))
    );

    let recorded = requests.0.lock().unwrap();
    assert_eq!(recorded.len(), 2);
    assert!(recorded[0].0 == "GET" && recorded[0].2 == "Bearer test-token");
    assert!(recorded[0].1.contains("managementPolicies/default"));
    assert!(recorded[0].1.contains("subscription%2Fid"));
    drop(recorded);
    server.abort();
}

#[tokio::test]
async fn authenticated_lifecycle_put_uses_if_match_and_arm_payload() {
    let (endpoint, requests, server) = test_arm_server().await;
    let provider = authenticated_test_provider(&endpoint);
    let plan = TierPlan {
        provider: Provider::Azure,
        rules: vec![TierRule {
            id: "crab-xorbs".into(),
            prefix: ".crab/xorbs/".into(),
            transitions: vec![cool_transition(30)],
            noncurrent_expiration_days: None,
            min_object_size_bytes: None,
        }],
        versioning_enabled: false,
        object_lock_enabled: false,
    };
    let rendered = provider.render(&plan).unwrap();

    let outcome = provider
        .put(&rendered, Some(Guard::Etag("\"v1\"".into())))
        .await
        .unwrap();
    assert_eq!(outcome.new_guard, Guard::Etag("\"v2\"".into()));

    let recorded = requests.0.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    let payload: serde_json::Value = serde_json::from_slice(&recorded[0].4).unwrap();
    assert_eq!(payload["properties"]["policy"]["rules"][0]["enabled"], true);
    assert_eq!(recorded[0].2, "Bearer test-token");
    assert_eq!(recorded[0].3, "\"v1\"");
    drop(recorded);
    server.abort();
}

// ── AzureLifecycleProvider: get requires a credential ───────────
//
// Previously this test asserted `get` returned `Ok(None)` because
// the stub pretended no policy existed. That behavior was a foot-
// gun: the `tier::apply` CAS loop would then perform an
// unconditional PUT. The new implementation fails loud with a
// structured `Internal` error naming the missing credential, so
// deployments surface the configuration gap immediately.
#[tokio::test]
async fn provider_get_requires_credential() {
    let provider =
        AzureLifecycleProvider::new_for_tests("testaccount".into(), "testcontainer".into());
    let err = provider.get().await.expect_err("get must fail loud");
    match err {
        CrabError::Internal(msg) => {
            assert!(msg.contains("Azure"), "message names Azure: {msg}");
            assert!(
                msg.contains("TokenCredential"),
                "message names the missing credential: {msg}"
            );
        }
        other => panic!("expected Internal, got {other:?}"),
    }
}

// ── AzureLifecycleProvider: put requires a credential ───────────
#[tokio::test]
async fn provider_put_requires_credential() {
    let provider =
        AzureLifecycleProvider::new_for_tests("testaccount".into(), "testcontainer".into());

    let plan = TierPlan {
        provider: Provider::Azure,
        rules: vec![TierRule {
            id: "crab-test".into(),
            prefix: ".crab/xorbs/".into(),
            transitions: vec![cool_transition(30)],
            noncurrent_expiration_days: None,
            min_object_size_bytes: None,
        }],
        versioning_enabled: false,
        object_lock_enabled: false,
    };

    let rendered = render(&plan).expect("render should succeed");
    let err = provider
        .put(&rendered, None)
        .await
        .expect_err("put must fail loud");
    assert!(matches!(err, CrabError::Internal(_)));
}

// ── AzureLifecycleProvider: cas_guard requires a credential ─────
#[tokio::test]
async fn provider_cas_guard_requires_credential() {
    let provider =
        AzureLifecycleProvider::new_for_tests("testaccount".into(), "testcontainer".into());
    let err = provider
        .cas_guard()
        .await
        .expect_err("cas_guard must fail loud");
    assert!(matches!(err, CrabError::Internal(_)));
}

// ── RestoreBackend: supported_tiers matrix ──────────────────────

#[test]
fn supported_tiers_azure_archive_has_standard_and_high() {
    let provider =
        AzureLifecycleProvider::new_for_tests("testaccount".into(), "testcontainer".into());
    let tiers = provider.supported_tiers(&StorageClass::AzureArchive);
    assert_eq!(tiers.len(), 2);
    assert!(tiers.contains(&RestoreTier::Standard));
    assert!(tiers.contains(&RestoreTier::High));
    // No Bulk or Expedited for Azure.
    assert!(!tiers.contains(&RestoreTier::Bulk));
    assert!(!tiers.contains(&RestoreTier::Expedited));
}

#[test]
fn supported_tiers_non_archive_azure_classes_empty() {
    let provider =
        AzureLifecycleProvider::new_for_tests("testaccount".into(), "testcontainer".into());
    assert!(provider.supported_tiers(&StorageClass::AzureHot).is_empty());
    assert!(
        provider
            .supported_tiers(&StorageClass::AzureCool)
            .is_empty()
    );
    assert!(
        provider
            .supported_tiers(&StorageClass::AzureCold)
            .is_empty()
    );
}

// ── RestoreBackend: restore requires a credential ───────────────
#[tokio::test]
async fn restore_requires_credential() {
    let provider =
        AzureLifecycleProvider::new_for_tests("testaccount".into(), "testcontainer".into());
    let err = provider
        .restore(
            &"some/blob/path".to_string(),
            RestoreTier::High,
            Duration::from_secs(86_400 * 7),
        )
        .await
        .expect_err("restore must fail loud");
    assert!(matches!(err, CrabError::Internal(_)));
}

// ── RestoreBackend: state requires a credential ─────────────────
#[tokio::test]
async fn restore_state_requires_credential() {
    let provider =
        AzureLifecycleProvider::new_for_tests("testaccount".into(), "testcontainer".into());
    let err = provider
        .state(&"some/blob/path".to_string())
        .await
        .expect_err("state must fail loud");
    assert!(matches!(err, CrabError::Internal(_)));
}
