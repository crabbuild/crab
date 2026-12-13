use super::*;

#[test]
fn invalid_origin_leaves_no_cache_state_or_background_tasks() {
    use crate::config::{AuthConfig, DedupScope, MutablePathMode};

    for start_evictor in [true, false] {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let cache_root = temp.path().join("cache");
        let config = CacheServerConfig {
            listen_addr: "127.0.0.1:0".parse().unwrap(),
            tls: None,
            auth: AuthConfig::Psk { key_hash: [0; 32] },
            origin_url: "not a url".into(),
            cache_root: cache_root.clone(),
            max_cache_bytes: 1024,
            dedup_scope: DedupScope::All,
            drain_timeout: Duration::from_secs(1),
            mutable_path_mode: MutablePathMode::Strict,
            high_water_ratio: 0.95,
            low_water_ratio: 0.90,
            policy_path: None,
        };
        runtime.block_on(async {
            let before = runtime.metrics().num_alive_tasks();
            let result = prepare_server(
                config,
                ServerStartupOptions {
                    metrics: CacheMetrics::stub(),
                    start_evictor,
                    run_startup_eviction: start_evictor,
                },
            );
            assert!(matches!(result, Err(CacheServiceError::ConfigError(_))));
            // This dedicated runtime contains only preparation's tasks.
            // Rejection must precede both disk mutation and task ownership.
            assert_eq!(
                (runtime.metrics().num_alive_tasks(), cache_root.exists()),
                (before, false),
                "failed preparation retained state (evictor enabled: {start_evictor})"
            );
        });
    }
}

#[cfg(unix)]
#[test]
fn tls_startup_owns_signal_lifetime() {
    let temp = tempfile::tempdir().unwrap();
    let cert_path = temp.path().join("cert.pem");
    let key_path = temp.path().join("key.pem");
    let generated = std::process::Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=localhost",
            "-keyout",
        ])
        .arg(&key_path)
        .arg("-out")
        .arg(&cert_path)
        .output()
        .unwrap();
    assert!(
        generated.status.success(),
        "openssl certificate generation failed"
    );
    for client_ca_path in [None, Some(cert_path.clone())] {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let tls = TlsConfig {
            cert_path: cert_path.clone(),
            key_path: key_path.clone(),
            client_ca_path,
        };
        runtime.block_on(async {
            let before = runtime.metrics().num_alive_tasks();
            let result = serve_tls(
                Router::new(),
                listener.local_addr().unwrap(),
                tls.clone(),
                Duration::from_secs(1),
                std::future::pending(),
            )
            .await;
            let error = result.err().unwrap();
            let source = std::error::Error::source(&error).unwrap();
            assert_eq!(
                source.downcast_ref::<io::Error>().unwrap().kind(),
                io::ErrorKind::AddrInUse
            );
            assert_eq!(
                runtime.metrics().num_alive_tasks(),
                before,
                "failed TLS bind detached a signal waiter"
            );
            // A signal ready before the first serve poll must still reach
            // the dependency's listener, whose notification is not sticky.
            tokio::time::timeout(
                Duration::from_secs(1),
                serve_tls(
                    Router::new(),
                    "127.0.0.1:0".parse().unwrap(),
                    tls,
                    Duration::from_millis(100),
                    std::future::ready(()),
                ),
            )
            .await
            .unwrap()
            .unwrap();
        });
    }
}

#[test]
fn tls_client_identity_uses_leaf_sha256_fingerprint() {
    let leaf = vec![1_u8, 2, 3];
    let certs = vec![CertificateDer::from(leaf.clone())];
    let identity = tls_client_identity(Some(&certs)).unwrap();
    let expected = format!("mtls-sha256:{:x}", Sha256::digest(&leaf));

    assert_eq!(identity.principal, expected);
}

#[test]
fn tls_client_identity_rejects_missing_leaf() {
    let err = tls_client_identity(None).unwrap_err();

    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
}
