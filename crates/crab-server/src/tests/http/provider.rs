use axum::{
    Json, Router,
    extract::State,
    http::header,
    response::Redirect,
    routing::{get, post},
};
use openidconnect::{
    AccessToken, JsonWebKeyId, PkceCodeChallenge, PkceCodeVerifier, PrivateSigningKey,
    core::{
        CoreEdDsaPrivateSigningKey, CoreGenderClaim, CoreJweContentEncryptionAlgorithm,
        CoreJwsSigningAlgorithm,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Deserialize, Serialize)]
struct ExtraClaims {
    #[serde(flatten)]
    values: std::collections::BTreeMap<String, Value>,
}
impl openidconnect::AdditionalClaims for ExtraClaims {}
type ProviderClaims = openidconnect::IdTokenClaims<ExtraClaims, CoreGenderClaim>;
type ProviderToken = openidconnect::IdToken<
    ExtraClaims,
    CoreGenderClaim,
    CoreJweContentEncryptionAlgorithm,
    CoreJwsSigningAlgorithm,
>;
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;
use url::Url;

// Public deterministic keys used only by the local test identity provider.
pub(crate) const KEY_ONE: &str = "-----BEGIN PRIVATE KEY-----\nMC4CAQAwBQYDK2VwBCIEIBERERERERERERERERERERERERERERERERERERERERER\n-----END PRIVATE KEY-----";
pub(crate) const KEY_TWO: &str = "-----BEGIN PRIVATE KEY-----\nMC4CAQAwBQYDK2VwBCIEICIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIi\n-----END PRIVATE KEY-----";

pub(crate) struct Provider {
    pub(crate) issuer: String,
    pub(crate) rotated: AtomicBool,
    pub(crate) confidential: AtomicBool,
    pub(crate) exchanges: AtomicUsize,
    pub(crate) metadata_requests: AtomicUsize,
    pub(crate) jwks_requests: AtomicUsize,
    pub(crate) token_auth: Mutex<Vec<&'static str>>,
    pub(crate) mode: Mutex<String>,
    pub(crate) claims: Mutex<serde_json::Map<String, Value>>,
    pub(crate) metadata: Mutex<serde_json::Map<String, Value>>,
    codes: Mutex<HashMap<String, HashMap<String, String>>>,
    github_tokens: Mutex<HashMap<String, String>>,
}

impl Provider {
    pub(crate) fn signing_key(&self) -> CoreEdDsaPrivateSigningKey {
        let rotated = self.rotated.load(Ordering::SeqCst);
        CoreEdDsaPrivateSigningKey::from_ed25519_pem(
            if rotated { KEY_TWO } else { KEY_ONE },
            Some(JsonWebKeyId::new(
                if rotated { "two" } else { "one" }.into(),
            )),
        )
        .unwrap()
    }
}

async fn metadata(State(provider): State<Arc<Provider>>) -> Json<Value> {
    provider.metadata_requests.fetch_add(1, Ordering::SeqCst);
    let mut document = json!({"issuer":provider.issuer,"authorization_endpoint":format!("{}/authorize",provider.issuer),"token_endpoint":format!("{}/token",provider.issuer),"jwks_uri":format!("{}/jwks",provider.issuer),"response_types_supported":["code"],"subject_types_supported":["public"],"id_token_signing_alg_values_supported":["EdDSA"]});
    document
        .as_object_mut()
        .unwrap()
        .extend(provider.metadata.lock().await.clone());
    Json(document)
}

async fn keys(State(provider): State<Arc<Provider>>) -> Json<Value> {
    provider.jwks_requests.fetch_add(1, Ordering::SeqCst);
    if provider.mode.lock().await.as_str() == "wrong-logout-key-operation" {
        let mut key = serde_json::to_value(provider.signing_key().as_verification_key()).unwrap();
        key["key_ops"] = json!(["encrypt"]);
        return Json(json!({"keys":[key]}));
    }
    if provider.mode.lock().await.as_str() == "ambiguous-logout-key" {
        return Json(
            json!({"keys":[provider.signing_key().as_verification_key(),provider.signing_key().as_verification_key()]}),
        );
    }
    Json(json!({"keys":[provider.signing_key().as_verification_key()]}))
}

fn callback(params: &HashMap<String, String>) -> Url {
    let target = Url::parse(&params["redirect_uri"]).unwrap();
    let parts: Vec<_> = target.path_segments().unwrap().collect();
    assert_eq!(parts.len(), 4);
    assert_eq!(
        (parts[0], parts[1], parts[3]),
        ("auth", "connections", "callback")
    );
    assert!(!uuid::Uuid::parse_str(parts[2]).unwrap().is_nil());
    assert!(target.query().is_none());
    assert!(!params["client_id"].is_empty());
    target
}

async fn authorize(
    State(provider): State<Arc<Provider>>,
    axum::extract::Query(params): axum::extract::Query<HashMap<String, String>>,
) -> Redirect {
    assert_eq!(params["response_type"], "code");
    assert_eq!(params["code_challenge_method"], "S256");
    assert!(params["scope"].split(' ').any(|scope| scope == "openid"));
    let code = openidconnect::CsrfToken::new_random().secret().clone();
    let mut target = callback(&params);
    target
        .query_pairs_mut()
        .append_pair("code", &code)
        .append_pair("state", &params["state"]);
    if provider
        .metadata
        .lock()
        .await
        .get("authorization_response_iss_parameter_supported")
        .and_then(Value::as_bool)
        == Some(true)
    {
        target
            .query_pairs_mut()
            .append_pair("iss", &provider.issuer);
    }
    provider.codes.lock().await.insert(code, params);
    Redirect::to(target.as_str())
}

async fn token(
    State(provider): State<Arc<Provider>>,
    headers: axum::http::HeaderMap,
    body: String,
) -> Json<Value> {
    provider.exchanges.fetch_add(1, Ordering::SeqCst);
    let params: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect();
    let flow = provider.codes.lock().await.remove(&params["code"]).unwrap();
    assert_eq!(params["grant_type"], "authorization_code");
    assert_eq!(params["redirect_uri"], flow["redirect_uri"]);
    let method = if provider.confidential.load(Ordering::SeqCst) {
        let metadata = provider.metadata.lock().await;
        let methods = metadata.get("token_endpoint_auth_methods_supported");
        if headers.contains_key(header::AUTHORIZATION) {
            assert!(methods.is_none_or(|methods| {
                methods
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|method| method == "client_secret_basic")
            }));
            assert_eq!(
                headers[header::AUTHORIZATION],
                format!(
                    "Basic {}",
                    base64::Engine::encode(
                        &base64::engine::general_purpose::STANDARD,
                        format!(
                            "{}:fixture-only-secret",
                            url::form_urlencoded::byte_serialize(flow["client_id"].as_bytes())
                                .collect::<String>()
                        )
                    )
                )
            );
            assert!(!params.contains_key("client_id"));
            assert!(!params.contains_key("client_secret"));
            "client_secret_basic"
        } else {
            assert!(methods.is_some_and(|methods| {
                methods
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|method| method == "client_secret_post")
            }));
            assert_eq!(params["client_id"], flow["client_id"]);
            assert_eq!(params["client_secret"], "fixture-only-secret");
            "client_secret_post"
        }
    } else {
        assert!(!headers.contains_key(header::AUTHORIZATION));
        assert!(!params.contains_key("client_secret"));
        assert_eq!(params["client_id"], flow["client_id"]);
        "none"
    };
    provider.token_auth.lock().await.push(method);
    let challenge = PkceCodeChallenge::from_code_verifier_sha256(&PkceCodeVerifier::new(
        params["code_verifier"].clone(),
    ));
    assert_eq!(challenge.as_str(), flow["code_challenge"]);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mode = provider.mode.lock().await.clone();
    let mut claims = json!({"iss":provider.issuer,"aud":flow["client_id"],"exp":now+3600,"iat":now,"sub":"alice-id","preferred_username":"Alice","nonce":flow["nonce"]});
    if flow.get("max_age").map(String::as_str) == Some("0") {
        claims["auth_time"] = json!(now);
    }
    match mode.as_str() {
        "member" => {
            claims["sub"] = json!("bob-id");
            claims["preferred_username"] = json!("Bob");
        }
        "nonce" => claims["nonce"] = json!("another-nonce"),
        "issuer" => claims["iss"] = json!("https://other.invalid"),
        "audience" => claims["aud"] = json!("other-client"),
        "authorized_party" => claims["azp"] = json!("other-client"),
        "expired" => claims["exp"] = json!(now - 1),
        "future" => claims["iat"] = json!(now + 600),
        "outsider" => claims["sub"] = json!("outsider-id"),
        _ => {}
    }
    claims
        .as_object_mut()
        .unwrap()
        .extend(provider.claims.lock().await.clone());
    let claims: ProviderClaims = serde_json::from_value(claims).unwrap();
    let key = if mode == "signature" {
        CoreEdDsaPrivateSigningKey::from_ed25519_pem(KEY_TWO, Some(JsonWebKeyId::new("one".into())))
            .unwrap()
    } else {
        provider.signing_key()
    };
    let signed = ProviderToken::new(
        claims,
        &key,
        CoreJwsSigningAlgorithm::EdDsa,
        Some(&AccessToken::new("test-access".into())),
        None,
    )
    .unwrap();
    Json(
        json!({"access_token":if mode == "access_hash" {"substituted"} else {"test-access"},"token_type":"Bearer","id_token":signed}),
    )
}

async fn github_authorize(
    State(provider): State<Arc<Provider>>,
    axum::extract::Query(params): axum::extract::Query<HashMap<String, String>>,
) -> Redirect {
    assert_eq!(params["response_type"], "code");
    assert!(matches!(
        params["scope"].as_str(),
        "read:user" | "read:user user:email"
    ));
    assert_eq!(params["code_challenge_method"], "S256");
    let code = openidconnect::CsrfToken::new_random().secret().clone();
    let mut target = callback(&params);
    target
        .query_pairs_mut()
        .append_pair("code", &code)
        .append_pair("state", &params["state"]);
    provider.codes.lock().await.insert(code, params);
    Redirect::to(target.as_str())
}

async fn github_token(
    State(provider): State<Arc<Provider>>,
    headers: axum::http::HeaderMap,
    body: String,
) -> Result<Json<Value>, axum::http::StatusCode> {
    assert_eq!(headers.get_all(header::ACCEPT).iter().count(), 1);
    assert_eq!(headers[header::ACCEPT], "application/json");
    provider.exchanges.fetch_add(1, Ordering::SeqCst);
    let params: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect();
    if provider.confidential.load(Ordering::SeqCst)
        && params.get("client_secret").map(String::as_str) != Some("fixture-only-secret")
    {
        return Err(axum::http::StatusCode::UNAUTHORIZED);
    }
    let flow = provider.codes.lock().await.remove(&params["code"]).unwrap();
    assert_eq!(params["client_id"], flow["client_id"]);
    assert_eq!(params["redirect_uri"], flow["redirect_uri"]);
    let challenge = PkceCodeChallenge::from_code_verifier_sha256(&PkceCodeVerifier::new(
        params["code_verifier"].clone(),
    ));
    assert_eq!(challenge.as_str(), flow["code_challenge"]);
    let access = openidconnect::CsrfToken::new_random().secret().clone();
    provider
        .github_tokens
        .lock()
        .await
        .insert(access.clone(), flow["scope"].clone());
    Ok(Json(json!({"access_token":access,"token_type":"bearer"})))
}

async fn github_user(
    State(provider): State<Arc<Provider>>,
    headers: axum::http::HeaderMap,
) -> Result<Json<Value>, axum::http::StatusCode> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(axum::http::StatusCode::UNAUTHORIZED)?;
    if !provider.github_tokens.lock().await.contains_key(token) {
        return Err(axum::http::StatusCode::UNAUTHORIZED);
    }
    let claims = provider.claims.lock().await;
    let id = match claims.get("sub") {
        Some(Value::String(subject)) => subject
            .parse::<u64>()
            .map_err(|_| axum::http::StatusCode::BAD_REQUEST)?,
        Some(_) => return Err(axum::http::StatusCode::BAD_REQUEST),
        None => 4242,
    };
    let name = claims
        .get("preferred_username")
        .and_then(Value::as_str)
        .unwrap_or("Octo Cat");
    Ok(Json(json!({"id":id,"login":"octocat","name":name})))
}

async fn github_emails(
    State(provider): State<Arc<Provider>>,
    headers: axum::http::HeaderMap,
) -> Result<Json<Value>, axum::http::StatusCode> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(axum::http::StatusCode::UNAUTHORIZED)?;
    let allowed = provider
        .github_tokens
        .lock()
        .await
        .get(token)
        .is_some_and(|scope| scope.split(' ').any(|part| part == "user:email"));
    if !allowed {
        return Err(axum::http::StatusCode::FORBIDDEN);
    }
    let verified = provider.mode.lock().await.as_str() != "unverified-email";
    Ok(Json(json!([
        {"email":"secondary@example.test","primary":false,"verified":true},
        {"email":"primary@example.test","primary":true,"verified":verified}
    ])))
}

pub(crate) async fn start_provider(port: u16) -> (Arc<Provider>, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();
    let provider = Arc::new(Provider {
        issuer: format!("http://{}", listener.local_addr().unwrap()),
        rotated: AtomicBool::new(false),
        confidential: AtomicBool::new(false),
        exchanges: AtomicUsize::new(0),
        metadata_requests: AtomicUsize::new(0),
        jwks_requests: AtomicUsize::new(0),
        token_auth: Mutex::new(Vec::new()),
        mode: Mutex::new(String::new()),
        claims: Mutex::new(serde_json::Map::new()),
        metadata: Mutex::new(serde_json::Map::new()),
        codes: Mutex::new(HashMap::new()),
        github_tokens: Mutex::new(HashMap::new()),
    });
    let app = Router::new()
        .route("/.well-known/openid-configuration", get(metadata))
        .route("/jwks", get(keys))
        .route("/authorize", get(authorize))
        .route("/token", post(token))
        .route("/github/authorize", get(github_authorize))
        .route("/github/token", post(github_token))
        .route("/github/user", get(github_user))
        .route("/github/user/emails", get(github_emails))
        .with_state(Arc::clone(&provider));
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (provider, task)
}
