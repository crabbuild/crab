use super::*;

#[test]
fn commit_size_limit_matches_canonical_encoding() {
    let base = ObjectId::from_hex(&"a".repeat(40)).unwrap();
    let tree = gix_hash::ObjectId::from_hex(b"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").unwrap();
    let identity = CommitIdentity::new("author", "a@example.invalid", i64::MIN, -420).unwrap();
    for options in [
        CommitOptions::new(
            base,
            "refs/heads/main",
            Some(base),
            identity.clone(),
            identity.clone(),
            b"message\n".to_vec(),
        )
        .unwrap(),
        CommitOptions::initial(
            "refs/heads/main",
            identity.clone(),
            identity.clone(),
            b"message\n".to_vec(),
        )
        .unwrap(),
    ] {
        let parents = options
            .base()
            .map(|value| vec![value.owner()])
            .unwrap_or_default();
        let encoded = crab_remote::objects::encode_commit(
            tree,
            &parents,
            options.author().owner(),
            options.committer().owner(),
            options.message(),
        )
        .unwrap();
        options.validate_size(encoded.len() as u64).unwrap();
        assert_eq!(
            options
                .validate_size(encoded.len() as u64 - 1)
                .unwrap_err()
                .kind(),
            ErrorKind::LimitExceeded
        );
    }
}

#[test]
fn commit_identity_rejects_unbounded_header_components() {
    assert_eq!(
        CommitIdentity::new("x".repeat(1025), "a@example.invalid", 0, 0)
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
}

fn token() -> RecoveryToken {
    let oid = ObjectId::from_hex(&"a".repeat(40)).unwrap();
    RecoveryToken::new(
        [7; 32],
        &RepositoryLocator::new("repository").unwrap(),
        RefBatch::new(vec![RefUpdate::create("refs/tags/v1", oid).unwrap()]).unwrap(),
        None,
        None,
        &std::collections::BTreeMap::new(),
        None,
    )
    .unwrap()
}

#[test]
fn tagged_v6_native_recovery_fixture_keeps_exact_identity_and_encoding() {
    let json = include_str!("../tests/fixtures/recovery-v6/direct-native.json");
    let token = RecoveryToken::from_json(json).unwrap();
    assert_eq!(token.0.version, 6);
    assert_eq!(token.to_json().unwrap(), json);
}

#[cfg(feature = "service")]
#[test]
fn tagged_v6_managed_native_fixture_keeps_exact_identity_and_encoding() {
    let json = include_str!("../tests/fixtures/recovery-v6/managed-native.json");
    let token = RecoveryToken::from_json(json).unwrap();
    assert!(token.managed_finalize().is_some());
    assert_eq!(token.0.version, 6);
    assert_eq!(token.to_json().unwrap(), json);
}

#[test]
fn recovery_version_dispatch_rejects_retagging_and_null_columns() {
    let mut future: serde_json::Value = serde_json::from_str(&token().to_json().unwrap()).unwrap();
    assert_eq!(future["version"], 7);
    future["version"] = 8.into();
    assert_eq!(
        RecoveryToken::from_json(&future.to_string())
            .unwrap_err()
            .kind(),
        ErrorKind::UnsupportedCapability
    );
    let legacy: serde_json::Value = serde_json::from_str(include_str!(
        "../tests/fixtures/recovery-v6/direct-native.json"
    ))
    .unwrap();
    for (path, value) in [
        ("/request/git_literals", serde_json::json!({})),
        ("/request/git_literals", serde_json::Value::Null),
        ("/request/content/files/0/git_blobs", serde_json::json!({})),
        (
            "/request/content/files/0/git_blobs",
            serde_json::Value::Null,
        ),
    ] {
        let mut changed = legacy.clone();
        if path == "/request/git_literals" {
            changed["request"]["git_literals"] = value;
        } else {
            changed["request"]["content"]["files"][0]["git_blobs"] = value;
        }
        let digest = crab_metadata::receipts::publication_request_digest(&(
            6,
            &changed["backend"],
            &changed["request"],
        ))
        .unwrap();
        changed["request_digest"] = serde_json::json!(digest);
        let nonce: [u8; 16] = serde_json::from_value(changed["operation_nonce"].clone()).unwrap();
        changed["plan_id"] = blake3::Hash::from(crab_metadata::receipts::publication_plan_id(
            &digest, &nonce,
        ))
        .to_hex()
        .to_string()
        .into();
        assert!(
            RecoveryToken::from_json(&changed.to_string()).is_err(),
            "{path}"
        );
    }
    let mut relabeled = legacy;
    relabeled["version"] = 7.into();
    assert!(RecoveryToken::from_json(&relabeled.to_string()).is_err());
}

#[test]
fn recovery_rejects_legacy_protocol_tokens_even_after_version_relabeling() {
    let token = token();
    let mut binding: serde_json::Value = serde_json::from_str(&token.to_json().unwrap()).unwrap();
    binding["version"] = 4.into();
    assert!(RecoveryToken::from_json(&binding.to_string()).is_err());
    binding["version"] = RECOVERY_TOKEN_VERSION.into();
    let old_digest =
        crab_metadata::receipts::publication_request_digest(&(&token.0.backend, &token.0.request))
            .unwrap();
    binding["request_digest"] = serde_json::to_value(old_digest).unwrap();
    binding["plan_id"] = blake3::Hash::from(crab_metadata::receipts::publication_plan_id(
        &old_digest,
        &token.0.operation_nonce,
    ))
    .to_hex()
    .to_string()
    .into();
    assert!(RecoveryToken::from_json(&binding.to_string()).is_err());
}

#[test]
fn recovery_binding_rejects_changed_placement_request_and_identity() {
    let token = token();
    let encoded = token.to_json().unwrap();
    assert_eq!(
        RecoveryToken::from_json(&encoded).unwrap().plan_id(),
        token.plan_id()
    );
    for pointer in [
        "/request/placement/0",
        "/operation_nonce/0",
        "/request_digest/0",
    ] {
        let mut changed: serde_json::Value = serde_json::from_str(&encoded).unwrap();
        let value = changed.pointer_mut(pointer).unwrap();
        *value = ((value.as_u64().unwrap() + 1) % 256).into();
        assert!(
            RecoveryToken::from_json(&changed.to_string()).is_err(),
            "{pointer}"
        );
    }
    for (pointer, replacement) in [
        ("/request/repository", "another"),
        ("/request/refs/edits/0/name", "refs/tags/other"),
        (
            "/request/refs/edits/0/new",
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        ),
        ("/request/refs/policy", "force_with_lease"),
        (
            "/plan_id",
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        ),
    ] {
        let mut changed: serde_json::Value = serde_json::from_str(&encoded).unwrap();
        *changed.pointer_mut(pointer).unwrap() = replacement.into();
        assert!(
            RecoveryToken::from_json(&changed.to_string()).is_err(),
            "{pointer}"
        );
    }
}

#[test]
fn deserialization_cannot_bypass_ref_input_validation() {
    for value in [
        serde_json::json!({"name":"main", "old":null, "new":"a".repeat(40)}),
        serde_json::json!({"name":"refs/heads/main", "old":null, "new":"0".repeat(40)}),
        serde_json::json!({"name":"refs/heads/main", "old":"a".repeat(40), "new":"a".repeat(40)}),
        serde_json::json!({"name":"refs/tags/v1", "old":null, "new":"a".repeat(64)}),
    ] {
        assert!(serde_json::from_value::<RefUpdate>(value).is_err());
    }
    let edit = serde_json::json!({"name":"refs/tags/v1", "old":null, "new":"a".repeat(40)});
    for edits in [vec![], vec![edit.clone(), edit]] {
        assert!(
            serde_json::from_value::<RefBatch>(
                serde_json::json!({"edits":edits,"policy":"fast_forward"})
            )
            .is_err()
        );
    }
}
