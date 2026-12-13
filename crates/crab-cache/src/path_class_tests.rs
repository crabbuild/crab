use super::*;

const ARCHITECTURE_DOC: &str =
    include_str!("../../../packages/web/content/docs/cli/cache-service/architecture.mdx");

struct RouteContractCase {
    name: &'static str,
    path: String,
    class: PathClass,
    parsed: Option<ParsedRouteContract>,
    docs_token: &'static str,
}

struct ParsedRouteContract {
    repo_path: &'static str,
    kind: CacheObjectKind,
    identity: String,
}

fn hex_hash(byte: char) -> String {
    byte.to_string().repeat(64)
}

fn route_contract_cases() -> Vec<RouteContractCase> {
    let xorb_hash = hex_hash('a');
    let shard_hash = hex_hash('b');
    let generated_hash = hex_hash('c');
    let transaction_hash = hex_hash('d');
    vec![
        RouteContractCase {
            name: "global xorb",
            path: format!("/v1/.crab/xorbs/aa/{xorb_hash}"),
            class: PathClass::Immutable,
            parsed: Some(ParsedRouteContract {
                repo_path: ".crab",
                kind: CacheObjectKind::Xorb,
                identity: xorb_hash,
            }),
            docs_token: ".crab/xorbs/{first-two-hex}/{hash}",
        },
        RouteContractCase {
            name: "global shard",
            path: format!("/v1/.crab/shards/bb/{shard_hash}"),
            class: PathClass::Immutable,
            parsed: Some(ParsedRouteContract {
                repo_path: ".crab",
                kind: CacheObjectKind::Shard,
                identity: shard_hash,
            }),
            docs_token: ".crab/shards/{first-two-hex}/{hash}",
        },
        RouteContractCase {
            name: "git pack",
            path: "/v1/org/repo/packs/pack-abc.pack".to_string(),
            class: PathClass::Immutable,
            parsed: Some(ParsedRouteContract {
                repo_path: "org/repo",
                kind: CacheObjectKind::Pack,
                identity: "pack-abc".to_string(),
            }),
            docs_token: "{repo}/packs/pack-{id}.pack",
        },
        RouteContractCase {
            name: "git pack index",
            path: "/v1/org/repo/packs/pack-abc.idx".to_string(),
            class: PathClass::Immutable,
            parsed: Some(ParsedRouteContract {
                repo_path: "org/repo",
                kind: CacheObjectKind::PackIndex,
                identity: "pack-abc".to_string(),
            }),
            docs_token: "{repo}/packs/pack-{id}.idx",
        },
        RouteContractCase {
            name: "generated pack artifact",
            path: format!("/v1/org/repo/generated-packs/v1/artifacts/cc/{generated_hash}.pack"),
            class: PathClass::Immutable,
            parsed: Some(ParsedRouteContract {
                repo_path: "org/repo",
                kind: CacheObjectKind::GeneratedPack,
                identity: blake3::hash(
                    format!("org/repo/generated-packs/v1/artifacts/cc/{generated_hash}.pack")
                        .as_bytes(),
                )
                .to_hex()
                .to_string(),
            }),
            docs_token: "{repo}/generated-packs/v1/artifacts/{first-two-hex}/{hash}.pack",
        },
        RouteContractCase {
            name: "generated pack request",
            path: format!("/v1/org/repo/generated-packs/v1/requests/cc/{generated_hash}.json"),
            class: PathClass::Immutable,
            parsed: Some(ParsedRouteContract {
                repo_path: "org/repo",
                kind: CacheObjectKind::GeneratedPack,
                identity: blake3::hash(
                    format!("org/repo/generated-packs/v1/requests/cc/{generated_hash}.json")
                        .as_bytes(),
                )
                .to_hex()
                .to_string(),
            }),
            docs_token: "{repo}/generated-packs/v1/requests/{first-two-hex}/{hash}.json",
        },
        RouteContractCase {
            name: "ref journal transaction",
            path: format!("/v1/org/repo/refs/journal/transactions/{transaction_hash}.json"),
            class: PathClass::Immutable,
            parsed: Some(ParsedRouteContract {
                repo_path: "org/repo",
                kind: CacheObjectKind::RefTransaction,
                identity: transaction_hash,
            }),
            docs_token: "{repo}/refs/journal/transactions/{hash}.json",
        },
        RouteContractCase {
            name: "file index db sst",
            path: "/v1/org/repo/file_index_db/compacted/01KVK1S7EDDF30QW005R4TY0R4.sst".to_string(),
            class: PathClass::Immutable,
            parsed: Some(ParsedRouteContract {
                repo_path: "org/repo",
                kind: CacheObjectKind::Metadata,
                identity: blake3::hash(
                    b"org/repo/file_index_db/compacted/01KVK1S7EDDF30QW005R4TY0R4.sst",
                )
                .to_hex()
                .to_string(),
            }),
            docs_token: "{repo}/file_index_db/compacted/*.sst",
        },
        RouteContractCase {
            name: "chunk index db manifest",
            path: "/v1/.crab/chunk_index_db/manifest/00000000000000000008.manifest".to_string(),
            class: PathClass::Immutable,
            parsed: Some(ParsedRouteContract {
                repo_path: ".crab",
                kind: CacheObjectKind::Metadata,
                identity: blake3::hash(
                    b".crab/chunk_index_db/manifest/00000000000000000008.manifest",
                )
                .to_hex()
                .to_string(),
            }),
            docs_token: ".crab/chunk_index_db/manifest/*.manifest",
        },
        RouteContractCase {
            name: "git ref",
            path: "/v1/org/repo/refs/heads/main".to_string(),
            class: PathClass::Mutable,
            parsed: None,
            docs_token: "{repo}/refs/heads/*",
        },
        RouteContractCase {
            name: "head",
            path: "/v1/org/repo/HEAD".to_string(),
            class: PathClass::Mutable,
            parsed: None,
            docs_token: "{repo}/HEAD",
        },
        RouteContractCase {
            name: "lock",
            path: "/v1/org/repo/locks/push-main".to_string(),
            class: PathClass::Mutable,
            parsed: None,
            docs_token: "{repo}/locks/*",
        },
        RouteContractCase {
            name: "pack metadata",
            path: "/v1/org/repo/packs/pack-abc.meta".to_string(),
            class: PathClass::Mutable,
            parsed: None,
            docs_token: "{repo}/packs/pack-{id}.meta",
        },
        RouteContractCase {
            name: "metadata current pointer",
            path: "/v1/.crab/chunk_index_db/manifest/current".to_string(),
            class: PathClass::Mutable,
            parsed: None,
            docs_token: ".crab/chunk_index_db/manifest/current",
        },
    ]
}

#[test]
fn route_contract_matrix_matches_classifier_and_parser() {
    for case in route_contract_cases() {
        assert_eq!(classify_path(&case.path), case.class, "{}", case.name);
        match case.parsed {
            Some(expected) => {
                let parsed = parse_cache_object_path(&case.path)
                    .unwrap_or_else(|| panic!("{} should parse as cache object", case.name));
                assert_eq!(parsed.repo_path, expected.repo_path, "{}", case.name);
                assert_eq!(parsed.kind, expected.kind, "{}", case.name);
                assert_eq!(parsed.identity.as_ref(), expected.identity, "{}", case.name);
            }
            None => {
                assert!(
                    parse_cache_object_path(&case.path).is_none(),
                    "{} should not parse as cache object",
                    case.name
                );
            }
        }
    }
}

#[test]
fn route_contract_matrix_is_documented() {
    for case in route_contract_cases() {
        assert!(
            ARCHITECTURE_DOC.contains(case.docs_token),
            "architecture docs should mention {} token `{}`",
            case.name,
            case.docs_token
        );
    }
}

#[test]
fn route_contract_advertises_current_taxonomy() {
    let contract = cache_route_contract();

    assert_eq!(contract.schema, CACHE_ROUTE_CONTRACT_SCHEMA);
    assert_eq!(contract.transport_prefix, "/v1/");
    for pattern in [
        ".crab/xorbs/{first-two-hex}/{hash}",
        ".crab/shards/{first-two-hex}/{hash}",
        "{repo}/packs/pack-{id}.pack",
        "{repo}/packs/pack-{id}.idx",
        "{repo}/generated-packs/v1/artifacts/{first-two-hex}/{hash}.pack",
        "{repo}/generated-packs/v1/requests/{first-two-hex}/{hash}.json",
        "{repo}/refs/journal/transactions/{hash}.json",
        "{repo}/file_index_db/manifest/*.manifest",
        ".crab/chunk_index_db/manifest/*.manifest",
    ] {
        assert!(
            contract
                .immutable
                .iter()
                .any(|route| route.pattern == pattern),
            "immutable route contract should contain {pattern}"
        );
    }
    for pattern in [
        "{repo}/refs/heads/*",
        "{repo}/HEAD",
        ".crab/chunk_index_db/manifest/current",
    ] {
        assert!(
            contract
                .mutable
                .iter()
                .any(|route| route.pattern == pattern),
            "mutable route contract should contain {pattern}"
        );
    }
    assert!(
        contract.mutable.iter().all(|route| route.kind != "retired"),
        "route contract should not advertise retired routes"
    );
    assert!(cache_route_contract_matches_current(&contract));
}

#[test]
fn route_contract_matching_is_strict() {
    let mut contract = cache_route_contract();
    contract.immutable.pop();

    assert!(!cache_route_contract_matches_current(&contract));
}

#[test]
fn local_cache_key_mapping_covers_hash_addressed_objects_only() {
    let xorb_hash = MerkleHash::from([9u64, 10, 11, 12]);
    let shard_hash = MerkleHash::from([1u64, 2, 3, 4]);
    let transaction_hash = blake3::hash(b"transaction");

    let xorb_key = cache_key_for_path(&format!(
        ".crab/xorbs/{}/{}",
        &xorb_hash.hex()[..2],
        xorb_hash.hex()
    ))
    .expect("xorb path should map to local cache key");
    assert!(matches!(xorb_key, CacheKey::Xorb(hash) if hash == xorb_hash));

    let shard_key = cache_key_for_path(&format!(
        "/v1/.crab/shards/{}/{}",
        &shard_hash.hex()[..2],
        shard_hash.hex()
    ))
    .expect("shard path should map to local cache key");
    assert!(matches!(shard_key, CacheKey::Shard(hash) if hash == shard_hash));

    let transaction_key = cache_key_for_path(&format!(
        "org/repo/refs/journal/transactions/{}.json",
        transaction_hash.to_hex()
    ))
    .expect("ref transaction should map to local cache key");
    assert!(matches!(transaction_key, CacheKey::RefTransaction(hash) if hash == transaction_hash));

    assert!(cache_key_for_path("org/repo/packs/pack-abc.pack").is_none());
    assert!(
        cache_key_for_path("org/repo/file_index_db/manifest/00000000000000000009.manifest")
            .is_none()
    );
    assert!(cache_key_for_path("org/repo/refs/heads/main").is_none());
    assert!(cache_key_for_path(".crab/shards/not-a-valid-hex").is_none());
    assert!(cache_key_for_path("repo/xet/xorbs/aaaaaaaa").is_none());
}

#[test]
fn mutable_repo_paths_cover_control_plane_shapes() {
    for (path, expected) in [
        ("/v1/org/team/repo/refs/heads/main", "org/team/repo"),
        ("org/team/repo/locks/refs/heads/main/lock", "org/team/repo"),
        ("org/team/repo/locks/internal/repack/lock", "org/team/repo"),
        ("org/team/repo/packs/pack-abc.meta", "org/team/repo"),
        (
            "org/team/repo/manifests/pack-list-cafebabe",
            "org/team/repo",
        ),
        (
            "org/team/repo/file_index_db/manifest/current",
            "org/team/repo",
        ),
        (".crab/chunk_index_db/manifest/current", ".crab"),
        ("org/team/repo/HEAD", "org/team/repo"),
        ("org/team/repo/manifest", "org/team/repo"),
        ("org/team/repo/pack-list", "org/team/repo"),
        ("org/team/repo/shard-list", "org/team/repo"),
        (".crab/ref-registry", ".crab"),
        (".crab/ref-registry/records/ab/repo.json", ".crab"),
        (".crab/ref-registry/shard-roots/repo/0123.json", ".crab"),
    ] {
        assert_eq!(parse_mutable_repo_path(path), Some(expected), "{path}");
    }
}

#[test]
fn mutable_repo_paths_reject_unscoped_and_immutable_objects() {
    let hash = hex_hash('9');
    assert_eq!(parse_mutable_repo_path("opaque-control-object"), None);
    assert_eq!(
        parse_mutable_repo_path(&format!("org/repo/packs/{hash}.pack")),
        None,
    );
    assert_eq!(
        parse_mutable_repo_path(&format!(".crab/xorbs/{}/{hash}", &hash[..2])),
        None,
    );
}

#[test]
fn pack_path_is_immutable() {
    assert_eq!(
        classify_path("/v1/bucket/repo/packs/deadbeef.pack"),
        PathClass::Immutable,
    );
}

#[test]
fn ref_path_is_mutable() {
    assert_eq!(
        classify_path("/v1/bucket/repo/refs/heads/main"),
        PathClass::Mutable,
    );
}

#[test]
fn head_is_mutable() {
    assert_eq!(classify_path("/v1/bucket/repo/HEAD"), PathClass::Mutable,);
}

#[test]
fn manifest_path_is_mutable() {
    assert_eq!(
        classify_path("/v1/bucket/repo/pack-list"),
        PathClass::Mutable,
    );
}

#[test]
fn lock_path_is_mutable() {
    assert_eq!(
        classify_path("/v1/bucket/repo/locks/my-lock"),
        PathClass::Mutable,
    );
}

#[test]
fn config_path_is_mutable() {
    assert_eq!(classify_path("/v1/bucket/repo/config"), PathClass::Mutable,);
}

#[test]
fn canonical_crab_xorb_path_is_immutable() {
    let hash = hex_hash('a');
    assert_eq!(
        classify_path(&format!("/v1/.crab/xorbs/{}/{hash}", &hash[..2])),
        PathClass::Immutable,
    );
}

#[test]
fn canonical_crab_shard_path_is_immutable() {
    let hash = hex_hash('b');
    assert_eq!(
        classify_path(&format!("/v1/.crab/shards/{}/{hash}", &hash[..2])),
        PathClass::Immutable,
    );
}

#[test]
fn embedded_crab_content_paths_are_mutable() {
    let xorb_hash = hex_hash('c');
    let shard_hash = hex_hash('d');
    assert_eq!(
        classify_path(&format!(
            "/v1/bucket/.crab/xorbs/{}/{xorb_hash}",
            &xorb_hash[..2]
        )),
        PathClass::Mutable,
    );
    assert_eq!(
        classify_path(&format!(
            "/v1/bucket/.crab/shards/{}/{shard_hash}",
            &shard_hash[..2]
        )),
        PathClass::Mutable,
    );
}

#[test]
fn malformed_crab_content_paths_are_mutable() {
    assert_eq!(
        classify_path("/v1/.crab/xorbs/not-a-valid-hash"),
        PathClass::Mutable,
    );
    assert_eq!(classify_path("/v1/.crab/shards/abc123"), PathClass::Mutable,);
    let hash = hex_hash('a');
    assert_eq!(
        classify_path(&format!("/v1/.crab/xorbs/{hash}")),
        PathClass::Mutable,
    );
    assert_eq!(
        classify_path(&format!("/v1/.crab/xorbs/ff/{hash}")),
        PathClass::Mutable,
    );
}

#[test]
fn slatedb_file_index_sst_is_immutable() {
    assert_eq!(
        classify_path("/v1/org/repo/file_index_db/compacted/01KVK1S7EDDF30QW005R4TY0R4.sst"),
        PathClass::Immutable,
    );
}

#[test]
fn slatedb_file_index_manifest_version_is_immutable() {
    assert_eq!(
        classify_path("/v1/org/repo/file_index_db/manifest/00000000000000000008.manifest"),
        PathClass::Immutable,
    );
}

#[test]
fn slatedb_file_index_wal_sst_is_immutable() {
    assert_eq!(
        classify_path("/v1/org/repo/file_index_db/wal/00000000000000000001.sst"),
        PathClass::Immutable,
    );
}

#[test]
fn slatedb_file_index_compactions_version_is_immutable() {
    assert_eq!(
        classify_path("/v1/org/repo/file_index_db/compactions/00000000000000000001.compactions"),
        PathClass::Immutable,
    );
}

#[test]
fn slatedb_chunk_index_objects_are_immutable() {
    assert_eq!(
        classify_path("/v1/.crab/chunk_index_db/compacted/01KVK1S7EDDF30QW005R4TY0R4.sst"),
        PathClass::Immutable,
    );
    assert_eq!(
        classify_path("/v1/.crab/chunk_index_db/wal/00000000000000000001.sst"),
        PathClass::Immutable,
    );
    assert_eq!(
        classify_path("/v1/.crab/chunk_index_db/manifest/00000000000000000008.manifest"),
        PathClass::Immutable,
    );
    assert_eq!(
        classify_path("/v1/.crab/chunk_index_db/compactions/00000000000000000001.compactions"),
        PathClass::Immutable,
    );
}

#[test]
fn slatedb_metadata_directories_are_mutable() {
    assert_eq!(
        classify_path("/v1/org/repo/file_index_db/manifest/"),
        PathClass::Mutable,
    );
    assert_eq!(
        classify_path("/v1/.crab/chunk_index_db/wal/"),
        PathClass::Mutable,
    );
    assert_eq!(
        classify_path("/v1/.crab/chunk_index_db/manifest/current"),
        PathClass::Mutable,
    );
}

#[test]
fn bare_crab_paths_are_immutable() {
    let xorb_hash = hex_hash('e');
    let shard_hash = hex_hash('f');
    assert_eq!(
        classify_path(&format!(".crab/xorbs/{}/{xorb_hash}", &xorb_hash[..2])),
        PathClass::Immutable,
    );
    assert_eq!(
        classify_path(&format!(".crab/shards/{}/{shard_hash}", &shard_hash[..2])),
        PathClass::Immutable,
    );
}

#[test]
fn bare_v1_prefix_is_not_a_cache_service_route() {
    let hash = hex_hash('1');
    assert_eq!(
        classify_path(&format!("v1/.crab/xorbs/{hash}")),
        PathClass::Mutable,
    );
}

#[test]
fn crab_ref_registry_is_mutable() {
    assert_eq!(
        classify_path("/v1/bucket/.crab/ref-registry"),
        PathClass::Mutable,
    );
}
