use super::*;

async fn pending(auth: &Authentication, flow: Key) {
    auth.store_flow(
        flow,
        Flow {
            provider: auth.config.provider,
            nonce: Nonce::new("nonce".into()),
            verifier: PkceCodeVerifier::new("v".repeat(43)),
            return_to: "/team/private".into(),
            expires_at: now_epoch().unwrap() + 60,
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn replacement_login_configuration_cannot_consume_another_clients_flow() {
    for replacement in ["issuer", "client", "origin", "github_endpoints"] {
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        let mut original = shared_auth(store.clone());
        let mut changed = shared_auth(store);
        if replacement == "github_endpoints" {
            original.config.provider = AuthProvider::GitHub;
            changed.config.provider = AuthProvider::GitHub;
            changed.config.github = Some(crate::GitHubConfig {
                token_url: "https://other.example/token".into(),
                ..Default::default()
            });
        } else {
            match replacement {
                "issuer" => {
                    changed.config.issuer =
                        openidconnect::IssuerUrl::new("https://other.example".into()).unwrap()
                }
                "client" => changed.config.client_id = "another-client".into(),
                "origin" => {
                    changed.config.public_url = Url::parse("https://other.example").unwrap()
                }
                _ => unreachable!(),
            }
        }
        let flow = key("pending-login");
        pending(&original, flow).await;
        assert!(
            matches!(changed.take_flow(flow).await, Err(AuthError::Invalid)),
            "{replacement}"
        );
        assert_eq!(
            original.take_flow(flow).await.unwrap().return_to,
            "/team/private"
        );
    }
}

#[tokio::test]
async fn equivalent_github_defaults_share_the_same_login_client_binding() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let mut original = shared_auth(store.clone());
    let mut replica = shared_auth(store);
    original.config.provider = AuthProvider::GitHub;
    replica.config.provider = AuthProvider::GitHub;
    replica.config.github = Some(Default::default());
    let flow = key("pending-login");
    pending(&original, flow).await;
    assert!(replica.take_flow(flow).await.is_ok());
}

#[tokio::test]
async fn unbound_retained_flows_require_a_new_sign_in() {
    let auth = shared_auth(Store::new(Arc::new(object_store::memory::InMemory::new())));
    let flow = key("retained-login");
    pending(&auth, flow).await;
    let path = auth.state.path("flows", &flow);
    let (body, etag) = auth
        .state
        .store
        .get_with_etag_bounded(&path, 64 * 1024)
        .await
        .unwrap();
    let mut record: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&body).unwrap();
    record.remove("format");
    record.remove("client_binding");
    auth.state
        .store
        .update(
            &path,
            Bytes::from(serde_json::to_vec(&record).unwrap()),
            etag,
        )
        .await
        .unwrap();
    assert!(matches!(
        auth.take_flow(flow).await,
        Err(AuthError::Json(_))
    ));
}
