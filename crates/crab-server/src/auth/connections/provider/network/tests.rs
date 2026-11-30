use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

fn tenant(public: &str) -> Network {
    Network::connection_test(
        Owner::Tenant {
            tenant: Uuid::now_v7(),
        },
        &Url::parse(public).unwrap(),
        None,
        &[19; 32],
    )
    .unwrap()
}

#[tokio::test]
async fn tenant_endpoints_deny_private_reserved_and_transition_addresses_even_in_development() {
    for public in ["https://crab.example/", "http://127.0.0.1:9000/"] {
        let network = tenant(public);
        for host in [
            "0.0.0.0",
            "10.0.0.1",
            "100.64.0.1",
            "100.100.100.200",
            "100.127.255.255",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "192.0.0.9",
            "192.0.2.1",
            "192.88.99.1",
            "198.18.0.1",
            "198.19.255.255",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "[::]",
            "[::ffff:127.0.0.1]",
            "[::ffff:169.254.169.254]",
            "[::ffff:8.8.8.8]",
            "[64:ff9b::a00:1]",
            "[64:ff9b:1::1]",
            "[100::1]",
            "[fc00::1]",
            "[fd00:ec2::254]",
            "[fe80::1]",
            "[fec0::1]",
            "[ff02::1]",
            "[2001::1]",
            "[2001:2::1]",
            "[2001:db8::1]",
            "[2002:0a00:0001::1]",
            "[3fff::1]",
            "[5f00::1]",
        ] {
            assert!(
                network
                    .validate_endpoint(&format!("https://{host}/oidc"))
                    .await
                    .is_err(),
                "{public} -> {host}"
            );
        }
    }
}

#[test]
fn public_address_checks_keep_platform_private_https_and_bound_tenant_answers() {
    let tenant = tenant("https://crab.example/");
    let platform = Network::new(false, None, &[20; 32]);
    let endpoint = Url::parse("https://identity.example/oidc").unwrap();
    for ip in [
        "8.8.8.8",
        "1.1.1.1",
        "100.128.0.1",
        "172.32.0.1",
        "2001:4860:4860::8888",
        "2606:4700:4700::1111",
    ] {
        assert!(
            tenant
                .checked_addresses(&endpoint, vec![SocketAddr::new(ip.parse().unwrap(), 443)])
                .is_ok(),
            "{ip}"
        );
    }
    for ip in ["10.23.0.4", "127.0.0.1", "fd00::1", "::1"] {
        let addresses = vec![SocketAddr::new(ip.parse().unwrap(), 443)];
        assert!(
            platform
                .checked_addresses(&endpoint, addresses.clone())
                .is_ok()
        );
        assert!(tenant.checked_addresses(&endpoint, addresses).is_err());
    }
    assert!(tenant.checked_addresses(&endpoint, Vec::new()).is_err());
    let too_many = (1..=33)
        .map(|last| SocketAddr::from(([8, 8, 8, last], 443)))
        .collect();
    assert!(tenant.checked_addresses(&endpoint, too_many).is_err());
    assert!(
        tenant
            .checked_addresses(
                &endpoint,
                vec![
                    "8.8.8.8:443".parse().unwrap(),
                    "10.0.0.1:443".parse().unwrap()
                ]
            )
            .is_err()
    );
}

#[tokio::test]
async fn only_a_canonical_loopback_http_development_origin_allows_loopback_endpoints() {
    for public in [
        "https://crab.example/",
        "https://127.0.0.1/",
        "http://crab.example/",
    ] {
        let network = tenant(public);
        for url in [
            "http://127.0.0.1:9001/",
            "https://127.0.0.1/",
            "http://[::1]:9001/",
        ] {
            assert!(
                network.validate_endpoint(url).await.is_err(),
                "{public} -> {url}"
            );
        }
    }
    for public in [
        "http://127.0.0.1:9000/",
        "http://localhost:9000/",
        "http://[::1]:9000/",
    ] {
        let network = tenant(public);
        assert!(
            network
                .validate_endpoint("http://127.0.0.1:9001/")
                .await
                .is_ok()
        );
        assert!(
            network
                .validate_endpoint("http://[::1]:9001/")
                .await
                .is_ok()
        );
        assert!(
            network
                .validate_endpoint("https://127.0.0.1:9001/")
                .await
                .is_ok()
        );
        assert!(
            network
                .validate_endpoint("https://10.0.0.1/")
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn every_send_requalifies_dns_answers_after_endpoint_inspection() {
    let network = tenant("https://crab.example/");
    *network.answers.lock().unwrap() = Some(std::collections::VecDeque::from([
        vec!["8.8.8.8:443".parse().unwrap()],
        vec!["127.0.0.1:443".parse().unwrap()],
    ]));
    let url = "https://identity.example/token";
    network.validate_endpoint(url).await.unwrap();
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(url)
        .body(Vec::new())
        .unwrap();
    assert!(matches!(
        network.call(request).await,
        Err(AuthError::Invalid)
    ));
    assert!(network.answers.lock().unwrap().as_ref().unwrap().is_empty());
}

#[tokio::test]
async fn tenant_transport_never_follows_redirects_and_keeps_body_budgets() {
    use axum::{Router, response::Redirect, routing::get};
    let hits = Arc::new(AtomicUsize::new(0));
    let target = hits.clone();
    let app = Router::new()
        .route(
            "/redirect",
            get(|| async { Redirect::temporary("/target") }),
        )
        .route(
            "/target",
            get(move || {
                let target = target.clone();
                async move {
                    target.fetch_add(1, Ordering::SeqCst);
                    "unexpected"
                }
            }),
        )
        .route("/large", get(|| async { vec![0; 1024 * 1024 + 1] }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let network = tenant("http://127.0.0.1:9000/");
    let request = |path| {
        axum::http::Request::builder()
            .uri(format!("{origin}/{path}"))
            .body(Vec::new())
            .unwrap()
    };
    assert!(
        network
            .call(request("redirect"))
            .await
            .unwrap()
            .status()
            .is_redirection()
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert!(matches!(
        network.call(request("large")).await,
        Err(AuthError::Invalid)
    ));
    task.abort();
    let _ = task.await;
}
