use super::*;

#[cfg(target_os = "macos")]
#[test]
fn keychain_hex_accepts_both_cases() {
    for value in ["ab".repeat(32), "AB".repeat(32)] {
        assert_eq!(hex_to_key(&value).unwrap(), [0xab; 32]);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn keychain_hex_rejects_multibyte_input() {
    for value in [
        format!("€{}", "0".repeat(61)),
        format!("0é{}", "0".repeat(61)),
    ] {
        assert!(matches!(hex_to_key(&value), Err(AuthError::KeyStore(_))));
    }
}

#[cfg(target_os = "macos")]
#[test]
fn keychain_creation_preserves_a_concurrent_winners_key() {
    use std::os::unix::process::ExitStatusExt;
    use std::process::{ExitStatus, Output};

    let winner = [42; 32];
    let mut stored: Option<[u8; 32]> = None;
    let key = keychain_load_key_with(|args| {
        let (success, stdout) = match args[0] {
            "list-keychains" => (true, b"login.keychain-db".to_vec()),
            "find-generic-password" => match stored {
                Some(key) => (
                    true,
                    key.iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<String>()
                        .into_bytes(),
                ),
                None => (false, Vec::new()),
            },
            "add-generic-password" => {
                // The competing process publishes after our initial miss.
                stored = Some(winner);
                if args.contains(&"-U") {
                    stored = Some(hex_to_key(args[6]).unwrap());
                    (true, Vec::new())
                } else {
                    (false, Vec::new())
                }
            }
            _ => panic!("unexpected Keychain operation"),
        };
        Ok(Output {
            status: ExitStatus::from_raw(if success { 0 } else { 256 }),
            stdout,
            stderr: Vec::new(),
        })
    })
    .unwrap();
    assert_eq!((key, stored), (winner, Some(winner)));
}

#[cfg(target_os = "macos")]
#[test]
fn keychain_creation_never_returns_an_unstored_candidate() {
    use std::os::unix::process::ExitStatusExt;
    use std::process::{ExitStatus, Output};

    let result = keychain_load_key_with(|args| {
        let listing = args[0] == "list-keychains";
        Ok(Output {
            status: ExitStatus::from_raw(if listing { 0 } else { 256 }),
            stdout: if listing {
                b"login.keychain-db".to_vec()
            } else {
                Vec::new()
            },
            stderr: Vec::new(),
        })
    });
    assert!(matches!(result, Err(AuthError::KeyStore(_))));
}

#[test]
fn key_file_publication_preserves_the_existing_key() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".token-key");
    write_key_file(&path, &[42; 32]).unwrap();
    let conflict = write_key_file(&path, &[24; 32]);
    assert!(
        matches!(conflict, Err(AuthError::Io(ref error)) if error.kind() == std::io::ErrorKind::AlreadyExists)
    );
    assert_eq!(read_key_file(&path).unwrap(), [42; 32]);
}

#[cfg(unix)]
#[test]
fn key_file_publication_keeps_private_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".token-key");
    write_key_file(&path, &[42; 32]).unwrap();
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[cfg(unix)]
#[test]
fn key_file_write_failure_does_not_publish_an_incomplete_key() {
    const CHILD_DIR: &str = "CRAB_TEST_KEY_WRITE_FAILURE_DIR";
    if let Some(dir) = std::env::var_os(CHILD_DIR) {
        fs::write(PathBuf::from(&dir).join("child-ran"), b"").unwrap();
        let limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: Only this subprocess changes its signal disposition and
        // file-size limit. The limit pointer is valid for the FFI call.
        unsafe {
            assert_ne!(libc::signal(libc::SIGXFSZ, libc::SIG_IGN), libc::SIG_ERR);
            assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &limit), 0);
        }
        let path = PathBuf::from(dir).join(".token-key");
        assert!(matches!(
            write_key_file(&path, &[42; 32]),
            Err(AuthError::Io(_))
        ));
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "token_cache::tests::key_file_write_failure_does_not_publish_an_incomplete_key",
            "--test-threads=1",
        ])
        .env(CHILD_DIR, dir.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(dir.path().join("child-ran").exists());
    assert!(!dir.path().join(".token-key").exists());
}

/// Build a minimal JWT with the given claims JSON as the payload.
fn make_jwt(claims_json: &str) -> String {
    let header = URL_SAFE_NO_PAD.encode(b"{\"alg\":\"RS256\"}");
    let payload = URL_SAFE_NO_PAD.encode(claims_json.as_bytes());
    format!("{header}.{payload}.fake-signature")
}

#[test]
fn parse_identity_extracts_all_claims() {
    let jwt = make_jwt(r#"{"sub":"user-123","email":"alice@example.com","name":"Alice"}"#);
    let id = TokenCache::parse_identity(&jwt).unwrap();
    assert_eq!(id.subject, "user-123");
    assert_eq!(id.email.as_deref(), Some("alice@example.com"));
    assert_eq!(id.name.as_deref(), Some("Alice"));
}

#[test]
fn parse_identity_missing_optional_claims() {
    let jwt = make_jwt(r#"{"sub":"user-456"}"#);
    let id = TokenCache::parse_identity(&jwt).unwrap();
    assert_eq!(id.subject, "user-456");
    assert!(id.email.is_none());
    assert!(id.name.is_none());
}

#[test]
fn parse_identity_missing_sub_is_error() {
    let jwt = make_jwt(r#"{"email":"bob@example.com"}"#);
    assert!(TokenCache::parse_identity(&jwt).is_err());
}

#[test]
fn parse_identity_malformed_jwt_is_error() {
    assert!(TokenCache::parse_identity("not-a-jwt").is_err());
}

#[test]
fn encrypt_decrypt_round_trip() {
    let cache = TokenCache {
        cache_dir: PathBuf::from("/tmp"),
        key: [42u8; 32],
    };
    let plaintext = b"hello, tokens!";
    let ciphertext = cache.encrypt(plaintext).unwrap();
    let decrypted = cache.decrypt(&ciphertext).unwrap();
    assert_eq!(decrypted, plaintext);
}

#[test]
fn decrypt_wrong_key_fails() {
    let cache1 = TokenCache {
        cache_dir: PathBuf::from("/tmp"),
        key: [1u8; 32],
    };
    let cache2 = TokenCache {
        cache_dir: PathBuf::from("/tmp"),
        key: [2u8; 32],
    };
    let ciphertext = cache1.encrypt(b"secret").unwrap();
    assert!(cache2.decrypt(&ciphertext).is_err());
}

#[test]
fn decrypt_too_short_fails() {
    let cache = TokenCache {
        cache_dir: PathBuf::from("/tmp"),
        key: [0u8; 32],
    };
    assert!(cache.decrypt(&[0u8; 5]).is_err());
}

#[test]
fn store_load_delete_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let cache = TokenCache {
        cache_dir: dir.path().to_path_buf(),
        key: [99u8; 32],
    };

    let jwt = make_jwt(r#"{"sub":"u1","email":"a@b.com","name":"A"}"#);

    // Store
    cache
        .store("test-provider", &jwt, Some("refresh-tok"))
        .unwrap();

    // Load
    let loaded = cache.load("test-provider").unwrap().unwrap();
    assert_eq!(loaded.id_token, jwt);
    assert_eq!(loaded.refresh_token.as_deref(), Some("refresh-tok"));
    assert_eq!(loaded.identity.subject, "u1");
    assert_eq!(loaded.identity.email.as_deref(), Some("a@b.com"));

    // Delete
    cache.delete("test-provider").unwrap();
    assert!(cache.load("test-provider").unwrap().is_none());
}

#[test]
fn managed_oidc_tokens_preserve_access_token_and_expiry() {
    let dir = tempfile::tempdir().unwrap();
    let cache = TokenCache {
        cache_dir: dir.path().to_path_buf(),
        key: [43u8; 32],
    };
    let jwt = make_jwt(r#"{"sub":"managed-user"}"#);

    cache
        .store_oidc_tokens("managed-crab.build", &jwt, "access", Some("refresh"), 600)
        .unwrap();
    let loaded = cache.load("managed-crab.build").unwrap().unwrap();

    assert_eq!(loaded.access_token.as_deref(), Some("access"));
    assert_eq!(loaded.expires_at, Some(loaded.issued_at + 600));
}

#[cfg(feature = "oidc-client")]
#[test]
fn managed_refresh_cannot_replace_a_changed_or_removed_login() {
    let dir = tempfile::tempdir().unwrap();
    let cache = TokenCache {
        cache_dir: dir.path().to_path_buf(),
        key: [43u8; 32],
    };
    let key = "managed-crab.build";
    let issuer = "https://idp.example.com";
    let alice = make_jwt(r#"{"iss":"https://idp.example.com","sub":"alice"}"#);
    cache
        .store_oidc_tokens(key, &alice, "initial", Some("refresh"), 600)
        .unwrap();
    let previous = cache.load(key).unwrap().unwrap();
    let mut renewal = crate::OidcTokens {
        id_token: make_jwt(r#"{"iss":"https://idp.example.com","sub":"alice","iat":42}"#),
        access_token: "rotated".into(),
        refresh_token: None,
        expires_in: 900,
        token_type: "Bearer".into(),
    };
    let bob = make_jwt(r#"{"iss":"https://idp.example.com","sub":"bob"}"#);
    let other_issuer = make_jwt(r#"{"iss":"https://other.example.com","sub":"alice"}"#);
    for replacement in [&bob, &other_issuer] {
        let mut wrong_identity = renewal.clone();
        wrong_identity.id_token.clone_from(replacement);
        assert!(matches!(
            cache.store_refreshed_oidc_tokens(key, issuer, &previous, &wrong_identity),
            Err(AuthError::CredentialsExpired(_)),
        ));
    }
    cache
        .store_refreshed_oidc_tokens(key, issuer, &previous, &renewal)
        .unwrap();
    let current = cache.load(key).unwrap().unwrap();
    assert_eq!(current.access_token.as_deref(), Some("rotated"));
    assert_eq!(current.refresh_token.as_deref(), Some("refresh"));

    cache
        .store_oidc_tokens(key, &bob, "new-login", Some("new-refresh"), 600)
        .unwrap();
    renewal.access_token = "stale-renewal".into();
    assert!(matches!(
        cache.store_refreshed_oidc_tokens(key, issuer, &current, &renewal),
        Err(AuthError::CredentialsExpired(_)),
    ));
    assert_eq!(cache.load(key).unwrap().unwrap().identity.subject, "bob");

    cache.delete(key).unwrap();
    assert!(matches!(
        cache.store_refreshed_oidc_tokens(key, issuer, &current, &renewal),
        Err(AuthError::CredentialsExpired(_)),
    ));
    assert!(cache.load(key).unwrap().is_none());
}

#[cfg(feature = "crab-auth-client")]
#[test]
fn direct_oidc_refresh_keeps_id_token_only_cache_and_preserves_sign_out() {
    let dir = tempfile::tempdir().unwrap();
    let cache = TokenCache::test_cache(dir.path().to_path_buf());
    let key = "crab-auth";
    let issuer = "https://idp.example.com";
    let original = make_jwt(r#"{"iss":"https://idp.example.com","sub":"alice","iat":1}"#);
    cache
        .store(key, &original, Some("fixture-refresh"))
        .unwrap();
    let previous = cache.load(key).unwrap().unwrap();
    let renewal = crate::OidcTokens {
        id_token: make_jwt(r#"{"iss":"https://idp.example.com","sub":"alice","iat":2}"#),
        access_token: "fixture-unused-access".into(),
        refresh_token: None,
        expires_in: 600,
        token_type: "Bearer".into(),
    };
    cache
        .store_refreshed_id_token(key, issuer, &previous, &renewal)
        .unwrap();
    let current = cache.load(key).unwrap().unwrap();
    assert!(current.id_token == renewal.id_token);
    assert!(current.access_token.is_none());
    assert!(current.expires_at.is_none());
    assert!(current.refresh_token.as_deref() == Some("fixture-refresh"));

    cache.delete(key).unwrap();
    assert!(matches!(
        cache.store_refreshed_id_token(key, issuer, &current, &renewal),
        Err(AuthError::CredentialsExpired(_)),
    ));
    assert!(cache.load(key).unwrap().is_none());
}

#[cfg(unix)]
#[test]
fn load_rejects_invalid_cache_directory_instead_of_reporting_a_miss() {
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = dir.path().join("tokens");
    fs::write(&cache_dir, b"not a directory").unwrap();
    let cache = TokenCache {
        cache_dir,
        key: [0; 32],
    };
    assert!(matches!(cache.load("provider"), Err(AuthError::Io(_))));
}

#[test]
fn delete_nonexistent_is_ok() {
    let dir = tempfile::tempdir().unwrap();
    let cache = TokenCache {
        cache_dir: dir.path().to_path_buf(),
        key: [0u8; 32],
    };
    // Should not error.
    cache.delete("nonexistent").unwrap();
}

#[test]
fn delete_all_clears_all_providers() {
    let dir = tempfile::tempdir().unwrap();
    let cache = TokenCache {
        cache_dir: dir.path().to_path_buf(),
        key: [77u8; 32],
    };

    let jwt1 = make_jwt(r#"{"sub":"u1"}"#);
    let jwt2 = make_jwt(r#"{"sub":"u2"}"#);

    cache.store("provider-a", &jwt1, None).unwrap();
    cache.store("provider-b", &jwt2, None).unwrap();

    assert!(cache.load("provider-a").unwrap().is_some());
    assert!(cache.load("provider-b").unwrap().is_some());

    cache.delete_all().unwrap();

    assert!(cache.load("provider-a").unwrap().is_none());
    assert!(cache.load("provider-b").unwrap().is_none());
}

#[test]
fn load_any_uses_first_available_provider_name() {
    let dir = tempfile::tempdir().unwrap();
    let cache = TokenCache {
        cache_dir: dir.path().to_path_buf(),
        key: [44u8; 32],
    };

    let first_jwt = make_jwt(r#"{"sub":"first"}"#);
    let second_jwt = make_jwt(r#"{"sub":"second"}"#);

    cache.store("provider-b", &second_jwt, None).unwrap();
    let loaded = cache
        .load_any(&["provider-a", "provider-b"])
        .unwrap()
        .unwrap();
    assert_eq!(loaded.identity.subject, "second");

    cache.store("provider-a", &first_jwt, None).unwrap();
    let loaded = cache
        .load_any(&["provider-a", "provider-b"])
        .unwrap()
        .unwrap();
    assert_eq!(loaded.identity.subject, "first");
}

#[test]
fn delete_all_names_clears_requested_provider_names() {
    let dir = tempfile::tempdir().unwrap();
    let cache = TokenCache {
        cache_dir: dir.path().to_path_buf(),
        key: [45u8; 32],
    };

    let first_jwt = make_jwt(r#"{"sub":"first"}"#);
    let second_jwt = make_jwt(r#"{"sub":"second"}"#);
    cache.store("provider-a", &first_jwt, None).unwrap();
    cache.store("provider-b", &second_jwt, None).unwrap();

    cache
        .delete_all_names(&["provider-a", "provider-b"])
        .unwrap();

    assert!(cache.load("provider-a").unwrap().is_none());
    assert!(cache.load("provider-b").unwrap().is_none());
}

#[test]
fn expand_token_cache_path_without_tilde_is_passthrough() {
    assert_eq!(
        expand_token_cache_path("/tmp/crab/tokens"),
        PathBuf::from("/tmp/crab/tokens")
    );
}

#[test]
fn store_without_refresh_token() {
    let dir = tempfile::tempdir().unwrap();
    let cache = TokenCache {
        cache_dir: dir.path().to_path_buf(),
        key: [55u8; 32],
    };

    let jwt = make_jwt(r#"{"sub":"u1"}"#);
    cache.store("prov", &jwt, None).unwrap();

    let loaded = cache.load("prov").unwrap().unwrap();
    assert!(loaded.refresh_token.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_store_load_does_not_corrupt() {
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();
    let cache = Arc::new(TokenCache {
        cache_dir: dir.path().to_path_buf(),
        key: [88u8; 32],
    });

    let jwt_a = make_jwt(r#"{"sub":"task-a"}"#);
    let jwt_b = make_jwt(r#"{"sub":"task-b"}"#);

    let cache_a = Arc::clone(&cache);
    let jwt_a_clone = jwt_a.clone();
    let handle_a = tokio::spawn(async move {
        for _ in 0..20 {
            cache_a
                .store("concurrent-prov", &jwt_a_clone, Some("refresh-a"))
                .unwrap();
            let loaded = cache_a.load("concurrent-prov").unwrap();
            // The loaded token must be valid (from either task).
            assert!(loaded.is_some());
            let tokens = loaded.unwrap();
            assert!(tokens.identity.subject == "task-a" || tokens.identity.subject == "task-b");
        }
    });

    let cache_b = Arc::clone(&cache);
    let jwt_b_clone = jwt_b.clone();
    let handle_b = tokio::spawn(async move {
        for _ in 0..20 {
            cache_b
                .store("concurrent-prov", &jwt_b_clone, Some("refresh-b"))
                .unwrap();
            let loaded = cache_b.load("concurrent-prov").unwrap();
            assert!(loaded.is_some());
            let tokens = loaded.unwrap();
            assert!(tokens.identity.subject == "task-a" || tokens.identity.subject == "task-b");
        }
    });

    handle_a.await.unwrap();
    handle_b.await.unwrap();

    // After both tasks complete, the file should contain a valid token.
    let final_tokens = cache.load("concurrent-prov").unwrap().unwrap();
    assert!(final_tokens.identity.subject == "task-a" || final_tokens.identity.subject == "task-b");
}

fn server_login() -> ServerLogin {
    ServerLogin {
        login: "alice".into(),
        node_id: "U_alice".into(),
        token: "test-only-opaque-value".into(),
        generation: uuid::Uuid::now_v7(),
    }
}

#[test]
fn simultaneous_login_readers_exclude_replacement_until_both_finish() {
    let dir = tempfile::tempdir().unwrap();
    let first = read_lock_dir(dir.path()).unwrap();
    let second = directory_lock_file(dir.path()).unwrap();
    second.try_lock_shared().unwrap();
    let writer = directory_lock_file(dir.path()).unwrap();
    assert!(matches!(
        writer.try_lock(),
        Err(fs::TryLockError::WouldBlock)
    ));
    drop(first);
    assert!(matches!(
        writer.try_lock(),
        Err(fs::TryLockError::WouldBlock)
    ));
    drop(second);
    writer.try_lock().unwrap();
}

#[test]
fn server_logout_and_rotation_cannot_overwrite_a_newer_selection() {
    let dir = tempfile::tempdir().unwrap();
    let store = ServerLogins(TokenCache {
        cache_dir: dir.path().into(),
        key: [52; 32],
    });
    let original = server_login();
    let stale = Some(original.generation);
    store.replace("example.test", None, Some(original)).unwrap();
    let rotated = server_login();
    let generation = rotated.generation;
    store.replace("example.test", stale, Some(rotated)).unwrap();
    for replacement in [None, Some(server_login())] {
        assert!(matches!(
            store.replace("example.test", stale, replacement),
            Err(AuthError::CredentialsExpired(_))
        ));
    }
    assert_eq!(
        store.snapshot().unwrap()["example.test"].generation,
        generation
    );
    store
        .replace("example.test", Some(generation), None)
        .unwrap();
    assert!(
        store
            .replace("example.test", Some(generation), Some(server_login()))
            .is_err()
    );
    assert!(store.snapshot().unwrap().is_empty());
}

#[test]
fn server_login_survives_provider_logout_and_other_origin_logout() {
    let dir = tempfile::tempdir().unwrap();
    let store = ServerLogins(TokenCache {
        cache_dir: dir.path().into(),
        key: [52; 32],
    });
    let first = server_login();
    let generation = first.generation;
    store.replace("example.test", None, Some(first)).unwrap();
    store
        .replace("example.test:8443", None, Some(server_login()))
        .unwrap();
    store.0.delete_all().unwrap();
    store
        .replace("example.test", Some(generation), None)
        .unwrap();
    let saved = store.snapshot().unwrap();
    assert_eq!(saved.keys().collect::<Vec<_>>(), ["example.test:8443"]);
}

#[test]
fn unreadable_server_credentials_are_never_treated_as_an_empty_store() {
    let dir = tempfile::tempdir().unwrap();
    let store = ServerLogins(TokenCache {
        cache_dir: dir.path().into(),
        key: [52; 32],
    });
    let path = dir.path().join(ServerLogins::FILE);
    for bytes in [vec![0; 16], store.0.encrypt(b"[]").unwrap()] {
        fs::write(&path, &bytes).unwrap();
        assert!(store.snapshot().is_err());
        assert!(
            store
                .replace("example.test", None, Some(server_login()))
                .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn switching_is_host_bound_and_rotation_discards_the_old_credential() {
    let dir = tempfile::tempdir().unwrap();
    let store = ServerLogins(TokenCache {
        cache_dir: dir.path().into(),
        key: [52; 32],
    });
    let alice = server_login();
    let old = alice.generation;
    store.replace("one.test", None, Some(alice)).unwrap();
    let rotated = server_login();
    let fresh = rotated.generation;
    store.replace("one.test", Some(old), Some(rotated)).unwrap();
    let bob = ServerLogin {
        login: "bob".into(),
        node_id: "U_bob".into(),
        ..server_login()
    };
    let bob_id = bob.generation;
    store.replace("one.test", Some(fresh), Some(bob)).unwrap();
    let (generation, candidate) = store.candidate("one.test", "Alice").unwrap().unwrap();
    assert_eq!((generation, candidate.generation), (bob_id, fresh));
    assert!(store.candidate("two.test", "alice").unwrap().is_none());
    store.replace("one.test", Some(bob_id), None).unwrap();
    assert!(store.candidate("one.test", "alice").unwrap().is_none());
}
