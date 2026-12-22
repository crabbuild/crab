use super::*;

fn list_request(input: ListObjectsV2Input) -> S3Request<ListObjectsV2Input> {
    S3Request {
        input,
        method: http::Method::GET,
        uri: http::Uri::from_static("/repository"),
        headers: http::HeaderMap::new(),
        extensions: http::Extensions::new(),
        credentials: Some(s3s::auth::Credentials {
            access_key: "listing-key".to_owned(),
            secret_key: "listing-secret".into(),
        }),
        region: None,
        service: None,
        trailing_headers: None,
    }
}

#[test]
fn projected_pointer_etags_are_content_bound_without_hydration() {
    let file_hash = "01".repeat(32);
    let crab_pointer = ReadContent::CrabPointer(Bytes::from(format!(
        "version https://crab.build/spec/v1\nfile-hash {file_hash}\nsize 1\n"
    )));
    let lfs_pointer = ReadContent::LfsPointer(crab_git::LfsPointer {
        oid: [2; 32],
        size: 1,
        extensions: Vec::new(),
    });

    assert_eq!(
        (
            ReadContent::Ordinary(Bytes::from_static(b"a"))
                .projected_etag()
                .unwrap(),
            crab_pointer.projected_etag().unwrap(),
            lfs_pointer.projected_etag().unwrap(),
        ),
        (
            "0cc175b9c0f1b6a831c399e269772661".to_owned(),
            file_hash,
            "02".repeat(32),
        )
    );
}

#[tokio::test]
async fn verified_crab_stream_withholds_terminal_chunk_until_hash_verifies() {
    use futures_util::StreamExt as _;

    let source: crab_read::ReconstructionStream = Box::pin(futures_util::stream::iter([
        Ok(Bytes::from_static(b"hello")),
        Ok(Bytes::from_static(b" world")),
    ]));
    let mut stream =
        verified_crab_stream(source, 11, *blake3::hash(b"hello world").as_bytes(), true);

    assert_eq!(
        stream.next().await.unwrap().unwrap(),
        Bytes::from_static(b"hello")
    );
    assert_eq!(
        stream.next().await.unwrap().unwrap(),
        Bytes::from_static(b" world")
    );
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn verified_crab_stream_reports_hash_mismatch_before_releasing_last_chunk() {
    use futures_util::StreamExt as _;

    let source: crab_read::ReconstructionStream = Box::pin(futures_util::stream::iter([
        Ok(Bytes::from_static(b"hello")),
        Ok(Bytes::from_static(b" world")),
    ]));
    let mut stream = verified_crab_stream(source, 11, [0; 32], true);

    assert_eq!(
        stream.next().await.unwrap().unwrap(),
        Bytes::from_static(b"hello")
    );
    assert!(matches!(
        stream.next().await,
        Some(Err(crab_read::ReadError::HashMismatch { .. }))
    ));
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn verified_crab_ranges_withhold_final_bytes_until_framing_succeeds() {
    let cases = [
        (
            5,
            Some(Err(crab_read::ReadError::CorruptObject {
                path: "range".to_owned(),
                reason: "terminal reconstruction failure".to_owned(),
            })),
        ),
        (5, Some(Ok(Bytes::from_static(b"extra")))),
        (6, None),
    ];
    for (size, tail) in cases {
        let source = Box::pin(futures_util::stream::iter(
            std::iter::once(Ok(Bytes::from_static(b"hello"))).chain(tail),
        ));
        let mut stream = verified_crab_stream(source, size, [0; 32], false);

        // A Content-Length consumer must see an error before it receives
        // all declared bytes; polling once more after them is too late.
        assert!(matches!(
            stream.next().await,
            Some(Err(crab_read::ReadError::CorruptObject { .. }))
        ));
    }

    let source = Box::pin(futures_util::stream::once(async {
        Ok(Bytes::from_static(b"hello"))
    }));
    let mut stream = verified_crab_stream(source, 5, [0; 32], false);
    assert_eq!(stream.next().await.unwrap().unwrap(), b"hello".as_slice());
    assert!(stream.next().await.is_none());
}

#[test]
fn unknown_or_unborn_ref_has_an_empty_list_response() {
    let req = list_request(ListObjectsV2Input {
        bucket: "repository".to_owned(),
        prefix: Some("main/".to_owned()),
        delimiter: Some("/".to_owned()),
        max_keys: Some(100),
        ..Default::default()
    });

    let output = empty_list_objects_response(&req, false).unwrap().output;

    assert_eq!(
        (output.key_count, output.is_truncated, output.contents),
        (Some(0), Some(false), None)
    );
}

#[test]
fn empty_list_response_rejects_negative_max_keys() {
    let req = list_request(ListObjectsV2Input {
        bucket: "repository".to_owned(),
        max_keys: Some(-1),
        ..Default::default()
    });

    assert!(empty_list_objects_response(&req, false).is_err());
}

#[test]
fn root_ref_listing_bounds_selection_without_changing_order() {
    let target = gix_hash::ObjectId::from_hex(b"1111111111111111111111111111111111111111").unwrap();
    let entries = [
        "refs/heads/z",
        "refs/tags/release",
        "refs/heads/a",
        "refs/heads/m",
    ]
    .into_iter()
    .map(|name| crab_remote_git::RepositoryRef {
        name: name.to_owned(),
        target,
        peeled: None,
    })
    .collect::<Vec<_>>();

    assert_eq!(
        select_ref_keys(&entries, "", None, 2),
        (vec!["a/".to_owned(), "m/".to_owned()], true)
    );
    assert_eq!(
        select_ref_keys(&entries, "", Some("m/"), 2),
        (vec!["z/".to_owned()], false)
    );
}

#[test]
fn repository_maintenance_batches_resume_after_exclusive_name() {
    let repositories = BTreeMap::from([
        ("repo-a".to_owned(), ()),
        ("repo-b".to_owned(), ()),
        ("repo-c".to_owned(), ()),
        ("repo-d".to_owned(), ()),
        ("repo-e".to_owned(), ()),
    ]);

    assert_eq!(
        repository_batch_names(&repositories, None),
        ["repo-a", "repo-b", "repo-c", "repo-d"]
    );
    assert_eq!(
        repository_batch_names(&repositories, Some("repo-d")),
        ["repo-e"]
    );
    assert!(repository_batch_names(&repositories, Some("repo-e")).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn object_listing_pages_merge_blobs_and_prefixes_in_complete_key_order() {
    let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
    let cache = tempfile::tempdir().unwrap();
    let local_cache = Arc::new(LocalCache::with_limits(
        cache.path().join("cache"),
        128 * 1024 * 1024,
        Some(128 * 1024 * 1024),
    ));
    let repository = Repository::new_with_cache(
        RepositoryConfig {
            #[cfg(feature = "provider-cdn")]
            cdn: None,
            name: "repo".to_owned(),
            provider: StorageProviderKind::Local,
            bucket: "memory".to_owned(),
            prefix: "listing-page-test".to_owned(),
            default_branch: "main".to_owned(),
            members: vec![crate::RepositoryMember {
                principal: "user".to_owned(),
                access: RepositoryAccess::Write,
            }],
            protected_branches: Vec::new(),
            git_blob_max_bytes: 1024 * 1024,
            max_active_multipart_uploads: 16,
            multipart_staging_bytes_per_upload: 50_000_000_000_000,
            multipart_upload_ttl_seconds: 604_800,
        },
        store,
        Arc::clone(&local_cache),
    )
    .unwrap();
    let secret = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(secret.path(), "listing-secret-value").unwrap();
    let auth = GatewayAuth::load(&Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        management_listen: "127.0.0.1:1".parse().unwrap(),
        endpoint_domain: None,
        region: "us-east-1".to_owned(),
        max_in_flight_requests: 8,
        cache: crate::LocalCacheConfig {
            directory: cache.path().join("auth-cache"),
            max_bytes: 128 * 1024 * 1024,
        },
        credentials: vec![crate::CredentialConfig {
            access_key: "listing-key".to_owned(),
            secret_key_file: secret.path().to_owned(),
            session_token_file: None,
            expires_at: None,
            principal: "user".to_owned(),
        }],
        repositories: Vec::new(),
    })
    .unwrap();
    let cancellation = CancellationToken::new();
    let runtime = Arc::new(RemoteGitRuntime::default());
    let options = RepositoryOptions::default();
    let metrics = Metrics::new().unwrap();
    let gateway = Gateway {
        repositories: Arc::new(BTreeMap::from([("repo".to_owned(), repository)])),
        mutations: Arc::new(mutation::Coordinator::new(
            Arc::clone(&runtime),
            options,
            cancellation.clone(),
            metrics.clone(),
        )),
        runtime,
        options,
        auth,
        region: Arc::from("us-east-1"),
        admission: Admission::new(8, cancellation.clone(), metrics.clone()),
        metrics: metrics.clone(),
        local_cache: Arc::clone(&local_cache),
        cancellation,
    };
    let repository = &gateway.repositories["repo"];
    {
        gateway.initialize_repositories().await.unwrap();
        let root = crab_metadata::capsule_protocol::load_root(&repository.layout)
            .await
            .unwrap();
        gateway.initialize_repositories().await.unwrap();
        let adopted = crab_metadata::capsule_protocol::load_root(&repository.layout)
            .await
            .unwrap();
        assert_eq!(adopted.record().bytes(), root.record().bytes());
    }
    for path in [
        "prefix/a-1",
        "prefix/a/item",
        "prefix/a0",
        "prefix/b/item",
        "prefix/c",
    ] {
        let attributes = crate::attributes::PutAttributes {
            etag_override: (path == "prefix/a-1").then(|| "listed-etag".to_owned()),
            ..Default::default()
        };
        gateway
            .mutations
            .apply(
                repository,
                "refs/heads/main",
                &crab_remote_git::GitPath::new(path.as_bytes().to_vec()).unwrap(),
                mutation::Change::Put {
                    bytes: Bytes::from_static(b"value"),
                    track_lfs: false,
                    attributes: Box::new(attributes),
                    condition: mutation::PutCondition::None,
                },
                "user",
                &gateway.cancellation,
            )
            .await
            .unwrap();
    }
    for path in ["prefix/.git/legacy", "prefix/../legacy"] {
        gateway
            .mutations
            .apply(
                repository,
                "refs/heads/main",
                &crab_remote_git::GitPath::new(path.as_bytes().to_vec()).unwrap(),
                mutation::Change::Put {
                    bytes: Bytes::from_static(b"legacy"),
                    track_lfs: false,
                    attributes: Box::new(crate::attributes::PutAttributes::default()),
                    condition: mutation::PutCondition::None,
                },
                "user",
                &gateway.cancellation,
            )
            .await
            .unwrap();
    }
    let lfs_pointer = crab_git::LfsPointer {
        oid: [7; 32],
        size: 10 * 1024 * 1024,
        extensions: Vec::new(),
    }
    .serialize();
    gateway
        .mutations
        .apply(
            repository,
            "refs/heads/main",
            &crab_remote_git::GitPath::new(b"lfs/model.bin".to_vec()).unwrap(),
            mutation::Change::Put {
                bytes: Bytes::from(lfs_pointer),
                track_lfs: true,
                attributes: Box::new(crate::attributes::PutAttributes {
                    logical_size: Some(10 * 1024 * 1024),
                    ..Default::default()
                }),
                condition: mutation::PutCondition::None,
            },
            "user",
            &gateway.cancellation,
        )
        .await
        .unwrap();

    // A fresh gateway has no branch actor or remote-Git caches. The
    // durable attribute chain must still prove and serve the complete S3
    // namespace without opening the repository-wide object catalog.
    let listing_cancellation = CancellationToken::new();
    let listing_runtime = Arc::new(RemoteGitRuntime::default());
    let listing_gateway = Gateway {
        repositories: Arc::clone(&gateway.repositories),
        mutations: Arc::new(mutation::Coordinator::new(
            Arc::clone(&listing_runtime),
            options,
            listing_cancellation.clone(),
            metrics.clone(),
        )),
        runtime: listing_runtime,
        options,
        auth: gateway.auth.clone(),
        region: Arc::clone(&gateway.region),
        admission: Admission::new(8, listing_cancellation.clone(), metrics.clone()),
        metrics,
        local_cache: Arc::clone(&local_cache),
        cancellation: listing_cancellation,
    };

    let first = listing_gateway
        .list_objects_v2(list_request(ListObjectsV2Input {
            bucket: "repo".to_owned(),
            prefix: Some("main/prefix/".to_owned()),
            delimiter: Some("/".to_owned()),
            max_keys: Some(2),
            ..Default::default()
        }))
        .await
        .unwrap()
        .output;
    assert_eq!(
        (
            first
                .contents
                .as_ref()
                .and_then(|objects| objects.first())
                .and_then(|object| object.key.as_deref()),
            first
                .common_prefixes
                .as_ref()
                .and_then(|prefixes| prefixes.first())
                .and_then(|prefix| prefix.prefix.as_deref()),
            first
                .contents
                .as_ref()
                .and_then(|objects| objects.first())
                .and_then(|object| object.e_tag.clone()),
            first.key_count,
            first.is_truncated,
        ),
        (
            Some("main/prefix/a-1"),
            Some("main/prefix/a/"),
            Some(ETag::Strong("listed-etag".to_owned())),
            Some(2),
            Some(true),
        )
    );
    let second = listing_gateway
        .list_objects_v2(list_request(ListObjectsV2Input {
            bucket: "repo".to_owned(),
            prefix: Some("main/prefix/".to_owned()),
            delimiter: Some("/".to_owned()),
            continuation_token: first.next_continuation_token,
            max_keys: Some(2),
            ..Default::default()
        }))
        .await
        .unwrap()
        .output;
    assert_eq!(
        (
            second
                .contents
                .as_ref()
                .and_then(|objects| objects.first())
                .and_then(|object| object.key.as_deref()),
            second
                .common_prefixes
                .as_ref()
                .and_then(|prefixes| prefixes.first())
                .and_then(|prefix| prefix.prefix.as_deref()),
            second.next_continuation_token.as_deref(),
        ),
        (
            Some("main/prefix/a0"),
            Some("main/prefix/b/"),
            Some("main/prefix/b/"),
        )
    );
    let last = listing_gateway
        .list_objects_v2(list_request(ListObjectsV2Input {
            bucket: "repo".to_owned(),
            prefix: Some("main/prefix/".to_owned()),
            delimiter: Some("/".to_owned()),
            continuation_token: second.next_continuation_token,
            max_keys: Some(2),
            ..Default::default()
        }))
        .await
        .unwrap()
        .output;
    assert_eq!(
        (
            last.contents
                .and_then(|objects| objects.into_iter().next().and_then(|object| object.key)),
            last.key_count,
            last.is_truncated,
            last.next_continuation_token,
        ),
        (Some("main/prefix/c".to_owned()), Some(1), Some(false), None)
    );
    let lfs = listing_gateway
        .list_objects_v2(list_request(ListObjectsV2Input {
            bucket: "repo".to_owned(),
            prefix: Some("main/lfs/".to_owned()),
            ..Default::default()
        }))
        .await
        .unwrap()
        .output;
    assert_eq!(
        lfs.contents
            .unwrap_or_default()
            .into_iter()
            .filter_map(|object| object.key)
            .collect::<Vec<_>>(),
        ["main/lfs/.gitattributes", "main/lfs/model.bin"]
    );
    let tip = listing_gateway
        .open(repository)
        .await
        .unwrap()
        .remote()
        .refs()
        .find("refs/heads/main")
        .unwrap()
        .target;
    let immutable = listing_gateway
        .list_objects_v2(list_request(ListObjectsV2Input {
            bucket: "repo".to_owned(),
            prefix: Some(format!("{tip}/prefix/")),
            ..Default::default()
        }))
        .await
        .unwrap()
        .output;
    assert_eq!(immutable.key_count, Some(5));
    listing_gateway.shutdown().await;
    gateway.shutdown().await;
}

#[tokio::test]
async fn response_stream_holds_read_capacity_until_client_disconnects() {
    let admission = Admission::new(8, CancellationToken::new(), Metrics::new().unwrap());
    let permit = admission.acquire(RequestClass::Read).await.unwrap();
    let _second = admission.acquire(RequestClass::Read).await.unwrap();
    let _third = admission.acquire(RequestClass::Read).await.unwrap();
    let _fourth = admission.acquire(RequestClass::Read).await.unwrap();
    let source: ContentStream = Box::pin(futures_util::stream::iter([Ok(Bytes::from_static(
        b"payload",
    ))]));
    let mut response = hold_permit(source, permit);

    assert_eq!(response.next().await.unwrap().unwrap(), b"payload"[..]);
    assert!(
        tokio::time::timeout(
            Duration::from_millis(10),
            admission.acquire(RequestClass::Read),
        )
        .await
        .is_err()
    );

    drop(response);
    admission.acquire(RequestClass::Read).await.unwrap();
}

#[tokio::test]
async fn stalled_response_releases_read_capacity_with_timeout_error() {
    let admission = Admission::new(8, CancellationToken::new(), Metrics::new().unwrap());
    let permit = admission.acquire(RequestClass::Read).await.unwrap();
    let _second = admission.acquire(RequestClass::Read).await.unwrap();
    let _third = admission.acquire(RequestClass::Read).await.unwrap();
    let _fourth = admission.acquire(RequestClass::Read).await.unwrap();
    let source: ContentStream = Box::pin(futures_util::stream::pending());
    let mut response = hold_permit_with_timeout(source, permit, Duration::from_millis(1));

    let error = response.next().await.unwrap().unwrap_err();
    assert_eq!(error.to_string(), "response body was idle for too long");
    admission.acquire(RequestClass::Read).await.unwrap();
}

#[test]
fn url_encoded_list_values_round_trip_reserved_and_unicode_bytes() {
    let value = "main/special name(1)-雪.txt";
    let encoded = encode_list_value(value, true);
    assert_eq!(
        percent_encoding::percent_decode_str(&encoded)
            .decode_utf8()
            .unwrap(),
        value
    );
    assert!(encoded.contains("%2F"));
    assert!(encoded.contains("%28"));
}

#[test]
fn object_tags_decode_form_encoding_and_reject_duplicate_keys() {
    let tags = parse_tagging_header(Some("project=crab+gateway&path=main%2Ftable")).unwrap();
    assert_eq!(
        tags.get("project").map(String::as_str),
        Some("crab gateway")
    );
    assert_eq!(tags.get("path").map(String::as_str), Some("main/table"));
    assert!(parse_tagging_header(Some("duplicate=one&duplicate=two")).is_err());
    assert!(parse_tagging_header(Some("aws%3Areserved=value")).is_err());
    assert!(parse_tagging_header(Some("invalid=%26")).is_err());
}

#[test]
fn metadata_only_conversion_preserves_multipart_identity() {
    let attributes = crate::attributes::ObjectAttributes {
        blob_oid: "0123456789012345678901234567890123456789".to_owned(),
        etag: "multipart-etag".to_owned(),
        size: 7,
        modified_seconds: 1,
        completion_upload_id: Some("upload-id".to_owned()),
        checksums: crate::attributes::Checksums::default(),
        tags: BTreeMap::new(),
        parts: vec![crate::attributes::PartAttributes {
            number: 1,
            size: 7,
            checksums: crate::attributes::Checksums::default(),
        }],
        cache_control: None,
        content_disposition: None,
        content_encoding: None,
        content_language: None,
        content_type: None,
        expires: None,
        metadata: BTreeMap::new(),
    };

    let pending = stored_to_pending(&attributes);

    assert_eq!(pending.completion_upload_id.as_deref(), Some("upload-id"));
    assert_eq!(pending.parts, attributes.parts);
}

#[test]
fn part_number_and_aligned_range_select_part_checksums() {
    let first = crate::attributes::PartAttributes {
        number: 1,
        size: 5,
        checksums: crate::attributes::Checksums {
            sha256: Some("first".to_owned()),
            ..Default::default()
        },
    };
    let second = crate::attributes::PartAttributes {
        number: 2,
        size: 3,
        checksums: crate::attributes::Checksums {
            sha256: Some("second".to_owned()),
            ..Default::default()
        },
    };
    let attributes = crate::attributes::ObjectAttributes {
        blob_oid: "0123456789012345678901234567890123456789".to_owned(),
        etag: "multipart-etag".to_owned(),
        size: 8,
        modified_seconds: 1,
        completion_upload_id: Some("upload-id".to_owned()),
        checksums: crate::attributes::Checksums::default(),
        tags: BTreeMap::new(),
        parts: vec![first, second],
        cache_control: None,
        content_disposition: None,
        content_encoding: None,
        content_language: None,
        content_type: None,
        expires: None,
        metadata: BTreeMap::new(),
    };

    let selected = read_selection(8, Some(&attributes), None, Some(2)).unwrap();
    let aligned = read_selection(
        8,
        Some(&attributes),
        Some(&Range::parse("bytes=5-7").unwrap()),
        None,
    )
    .unwrap();

    assert_eq!(
        (
            selected.range,
            selected.parts_count,
            selected.checksums.and_then(|value| value.sha256),
            aligned.checksums.and_then(|value| value.sha256),
        ),
        (
            5..8,
            Some(2),
            Some("second".to_owned()),
            Some("second".to_owned())
        )
    );
}

#[test]
fn object_attribute_header_expands_the_aws_comma_delimited_list() {
    let values = vec![ObjectAttributes::from(
        "ETag,Checksum,ObjectSize,ObjectParts".to_owned(),
    )];
    assert_eq!(
        object_attribute_names(&values),
        std::collections::BTreeSet::from([
            ObjectAttributes::CHECKSUM,
            ObjectAttributes::ETAG,
            ObjectAttributes::OBJECT_PARTS,
            ObjectAttributes::OBJECT_SIZE,
        ])
    );
}

#[test]
fn multipart_checksum_profile_accepts_only_validated_full_object_algorithms() {
    let algorithm = ChecksumAlgorithm::from_static(ChecksumAlgorithm::CRC64NVME);
    let full = ChecksumType::from_static(ChecksumType::FULL_OBJECT);
    assert_eq!(
        multipart_checksum_profile(Some(&algorithm), Some(&full)).unwrap(),
        (
            Some(ChecksumAlgorithm::CRC64NVME.to_owned()),
            Some(ChecksumType::FULL_OBJECT.to_owned())
        )
    );
    let composite = ChecksumType::from_static(ChecksumType::COMPOSITE);
    assert!(multipart_checksum_profile(Some(&algorithm), Some(&composite)).is_err());
    let sha256 = ChecksumAlgorithm::from_static(ChecksumAlgorithm::SHA256);
    assert!(multipart_checksum_profile(Some(&sha256), Some(&composite)).is_ok());
}

#[test]
fn composite_sha256_hashes_ordered_binary_part_checksums() {
    use sha2::Digest as _;

    let encode = |value: &[u8]| base64::engine::general_purpose::STANDARD.encode(value);
    let first = sha2::Sha256::digest(b"first");
    let second = sha2::Sha256::digest(b"second");
    let parts = [
        crate::attributes::Checksums {
            sha256: Some(encode(&first)),
            ..Default::default()
        },
        crate::attributes::Checksums {
            sha256: Some(encode(&second)),
            ..Default::default()
        },
    ];
    let expected = sha2::Sha256::digest([first.as_slice(), second.as_slice()].concat());
    let actual = composite_checksums(parts.iter(), ChecksumAlgorithm::SHA256).unwrap();

    assert_eq!(
        actual.sha256.as_deref(),
        Some(format!("{}-2", encode(&expected)).as_str())
    );
    assert_eq!(
        actual.checksum_type.as_deref(),
        Some(ChecksumType::COMPOSITE)
    );
}

#[tokio::test]
async fn uploaded_bytes_round_trip_without_interpreting_pointer_shaped_content() {
    use futures_util::TryStreamExt as _;

    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let repository = Repository::new(
        RepositoryConfig {
            #[cfg(feature = "provider-cdn")]
            cdn: None,
            name: "repo".to_owned(),
            provider: StorageProviderKind::Local,
            bucket: "memory".to_owned(),
            prefix: "large-content-test".to_owned(),
            default_branch: "main".to_owned(),
            members: Vec::new(),
            protected_branches: Vec::new(),
            git_blob_max_bytes: 1024,
            max_active_multipart_uploads: 16,
            multipart_staging_bytes_per_upload: 50_000_000_000_000,
            multipart_upload_ttl_seconds: 604_800,
        },
        store,
    )
    .unwrap();
    let metrics = Metrics::new().unwrap();
    let hash = "01".repeat(32);
    for (content, expected_lfs) in [
        (Vec::new(), false),
        (b"ordinary Git content".to_vec(), false),
        (vec![42; 1025], true),
        (
            format!("version https://git-lfs.github.com/spec/v1\noid sha256:{hash}\nsize 512\n")
                .into_bytes(),
            true,
        ),
        (
            format!("version https://crab.build/spec/v1\nfile-hash {hash}\nsize 512\n")
                .into_bytes(),
            true,
        ),
    ] {
        let mut writer = crate::content::SpoolWriter::new(&metrics, None)
            .await
            .unwrap();
        writer.write(&content, u64::MAX).await.unwrap();
        let spool = writer.finish().await.unwrap();
        let mutation = mutation_bytes(&repository, &spool).await.unwrap();
        let source = match crab_git::classify(&mutation.bytes) {
            PointerKind::NotAPointer => ReadContent::Ordinary(mutation.bytes),
            PointerKind::Lfs(pointer) => ReadContent::LfsPointer(pointer),
            PointerKind::Crab(_) => ReadContent::CrabPointer(mutation.bytes),
        };
        let actual = source
            .stream(&repository, 0..spool.size)
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap()
            .concat();
        assert_eq!((actual, mutation.track_lfs), (content, expected_lfs));
    }
}

#[tokio::test]
async fn large_multipart_assembly_replays_durable_parts_into_lfs() {
    use futures_util::TryStreamExt as _;

    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let repository = Repository::new(
        RepositoryConfig {
            #[cfg(feature = "provider-cdn")]
            cdn: None,
            name: "repo".to_owned(),
            provider: StorageProviderKind::Local,
            bucket: "memory".to_owned(),
            prefix: "multipart-replay-test".to_owned(),
            default_branch: "main".to_owned(),
            members: Vec::new(),
            protected_branches: Vec::new(),
            git_blob_max_bytes: 1024 * 1024,
            max_active_multipart_uploads: 16,
            multipart_staging_bytes_per_upload: 50_000_000_000_000,
            multipart_upload_ttl_seconds: 604_800,
        },
        store,
    )
    .unwrap();
    let session = crate::multipart::create(
        &repository,
        crate::multipart::Initiation {
            bucket: "repo",
            key: "main/file.bin",
            branch: "refs/heads/main",
            path: "file.bin",
            principal: "user",
            attributes: crate::attributes::PutAttributes::default(),
            checksum_algorithm: None,
            checksum_type: None,
            now: 10,
        },
    )
    .await
    .unwrap();
    let body = Bytes::from_static(b"durable multipart bytes");
    let etag = md5_hex(&body);
    let metrics = Metrics::new().unwrap();
    let mut part_writer = crate::content::SpoolWriter::new(&metrics, None)
        .await
        .unwrap();
    part_writer.write(&body, u64::MAX).await.unwrap();
    let part_spool = part_writer.finish().await.unwrap();
    let loaded = crate::multipart::load(&repository, &session.id)
        .await
        .unwrap();
    crate::multipart::register_part(
        &repository,
        loaded,
        1,
        &part_spool,
        etag.clone(),
        crate::attributes::Checksums::default(),
        11,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let loaded = crate::multipart::load(&repository, &session.id)
        .await
        .unwrap();
    let (session, parts) = crate::multipart::freeze(
        &repository,
        loaded,
        &[(1, etag)],
        crate::content::MAX_MULTIPART_OBJECT_BYTES,
    )
    .await
    .unwrap();
    let receipt_etag = multipart_etag(&parts).unwrap();
    let receipt_oid =
        gix_hash::ObjectId::from_hex(b"e69de29bb2d1d6434b8b29ae775ad8c2e48c5391").unwrap();
    let receipt_attributes = crate::attributes::ObjectAttributes::new(
        receipt_oid,
        receipt_etag.clone(),
        body.len() as u64,
        12,
        crate::attributes::PutAttributes {
            etag_override: Some(receipt_etag.clone()),
            completion_upload_id: Some(session.id.clone()),
            logical_size: Some(body.len() as u64),
            parts: parts
                .iter()
                .map(|part| crate::attributes::PartAttributes {
                    number: part.number,
                    size: part.size,
                    checksums: part.checksums.clone(),
                })
                .collect(),
            ..Default::default()
        },
    );
    let receipt = completion_receipt(&session, &receipt_attributes).unwrap();
    assert_eq!(receipt.map(|value| value.0), Some(receipt_etag));
    let mut digester = crate::content::Digester::new();
    digester.write(&body, u64::MAX).unwrap();
    let (size, digests) = digester.finish().unwrap();

    let mutation = mutation_multipart_bytes(
        &repository,
        &parts,
        MultipartAssembly::Large { size, digests },
    )
    .await
    .unwrap();

    let PointerKind::Lfs(pointer) = crab_git::classify(&mutation.bytes) else {
        panic!("expected an LFS pointer");
    };
    let (_, _, stream) = repository
        .lfs
        .get_stream(&pointer.oid, pointer.size, None)
        .await
        .unwrap();
    let actual = stream.try_collect::<Vec<_>>().await.unwrap().concat();
    assert_eq!(actual, body);
}

#[tokio::test(flavor = "multi_thread")]
async fn published_frozen_multipart_recovers_without_a_client_retry() {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let repository_config = RepositoryConfig {
        #[cfg(feature = "provider-cdn")]
        cdn: None,
        name: "repo".to_owned(),
        provider: StorageProviderKind::Local,
        bucket: "memory".to_owned(),
        prefix: "multipart-recovery-test".to_owned(),
        default_branch: "main".to_owned(),
        members: Vec::new(),
        protected_branches: Vec::new(),
        git_blob_max_bytes: 1024 * 1024,
        max_active_multipart_uploads: 1,
        multipart_staging_bytes_per_upload: 50_000_000_000_000,
        multipart_upload_ttl_seconds: 604_800,
    };
    let repository = Repository::new(repository_config, store).unwrap();
    crab_write::capsule_protocol::initialize(
        &repository.layout,
        &"a".repeat(64),
        "refs/heads/main",
    )
    .await
    .unwrap();
    let secret = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(secret.path(), "multipart-recovery-secret").unwrap();
    let auth = GatewayAuth::load(&Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        management_listen: "127.0.0.1:1".parse().unwrap(),
        endpoint_domain: None,
        region: "us-east-1".to_owned(),
        max_in_flight_requests: 8,
        cache: crate::LocalCacheConfig {
            directory: std::env::temp_dir().join("crab-s3-gateway-recovery-cache"),
            max_bytes: 128 * 1024 * 1024,
        },
        credentials: vec![crate::CredentialConfig {
            access_key: "recovery-key".to_owned(),
            secret_key_file: secret.path().to_owned(),
            session_token_file: None,
            expires_at: None,
            principal: "user".to_owned(),
        }],
        repositories: Vec::new(),
    })
    .unwrap();
    let cancellation = CancellationToken::new();
    let runtime = Arc::new(RemoteGitRuntime::default());
    let options = RepositoryOptions::default();
    let metrics = Metrics::new().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let local_cache = Arc::new(LocalCache::with_limits(
        cache_dir.path().join("cache"),
        128 * 1024 * 1024,
        Some(128 * 1024 * 1024),
    ));
    let gateway = Gateway {
        repositories: Arc::new(BTreeMap::from([("repo".to_owned(), repository)])),
        mutations: Arc::new(mutation::Coordinator::new(
            Arc::clone(&runtime),
            options,
            cancellation.clone(),
            metrics.clone(),
        )),
        runtime,
        options,
        auth,
        region: Arc::from("us-east-1"),
        admission: Admission::new(8, cancellation.clone(), metrics.clone()),
        metrics,
        local_cache,
        cancellation,
    };
    let repository = &gateway.repositories["repo"];
    let session = crate::multipart::create(
        repository,
        crate::multipart::Initiation {
            bucket: "repo",
            key: "main/object.bin",
            branch: "refs/heads/main",
            path: "object.bin",
            principal: "user",
            attributes: crate::attributes::PutAttributes::default(),
            checksum_algorithm: None,
            checksum_type: None,
            now: 10,
        },
    )
    .await
    .unwrap();
    let body = Bytes::from_static(b"published before multipart state completion");
    let part_etag = md5_hex(&body);
    let mut writer = crate::content::SpoolWriter::new(&gateway.metrics, None)
        .await
        .unwrap();
    writer.write(&body, u64::MAX).await.unwrap();
    let spool = writer.finish().await.unwrap();
    crate::multipart::register_part(
        repository,
        crate::multipart::load(repository, &session.id)
            .await
            .unwrap(),
        1,
        &spool,
        part_etag.clone(),
        crate::attributes::Checksums::default(),
        11,
        &gateway.cancellation,
    )
    .await
    .unwrap();
    let (session, parts) = crate::multipart::freeze(
        repository,
        crate::multipart::load(repository, &session.id)
            .await
            .unwrap(),
        &[(1, part_etag.clone())],
        crate::content::MAX_MULTIPART_OBJECT_BYTES,
    )
    .await
    .unwrap();
    let completion_etag = multipart_etag(&parts).unwrap();
    let session = crate::multipart::record_completion_outcome(
        repository,
        &session.id,
        &completion_etag,
        &crate::attributes::Checksums::default(),
    )
    .await
    .unwrap();
    let mut attributes = session.attributes.clone();
    attributes.etag_override = Some(completion_etag.clone());
    attributes.completion_upload_id = Some(session.id.clone());
    attributes.logical_size = Some(body.len() as u64);
    attributes.parts = parts
        .iter()
        .map(|part| crate::attributes::PartAttributes {
            number: part.number,
            size: part.size,
            checksums: part.checksums.clone(),
        })
        .collect();
    gateway
        .mutations
        .apply(
            repository,
            &session.branch,
            &crab_remote_git::GitPath::new(b"object.bin".to_vec()).unwrap(),
            mutation::Change::Put {
                bytes: body.clone(),
                track_lfs: false,
                attributes: Box::new(attributes),
                condition: mutation::PutCondition::None,
            },
            "user",
            &gateway.cancellation,
        )
        .await
        .unwrap();
    let overwrite = Bytes::from_static(b"newer object version");
    gateway
        .mutations
        .apply(
            repository,
            &session.branch,
            &crab_remote_git::GitPath::new(b"object.bin".to_vec()).unwrap(),
            mutation::Change::Put {
                bytes: overwrite.clone(),
                track_lfs: false,
                attributes: Box::default(),
                condition: mutation::PutCondition::None,
            },
            "user",
            &gateway.cancellation,
        )
        .await
        .unwrap();

    let recovered = gateway
        .recover_published_multipart(
            repository,
            crate::multipart::load(repository, &session.id)
                .await
                .unwrap(),
        )
        .await
        .unwrap();
    let terminal = crate::multipart::load(repository, &session.id)
        .await
        .unwrap();
    let replacement = crate::multipart::create(
        repository,
        crate::multipart::Initiation {
            bucket: "repo",
            key: "main/replacement.bin",
            branch: "refs/heads/main",
            path: "replacement.bin",
            principal: "user",
            attributes: crate::attributes::PutAttributes::default(),
            checksum_algorithm: None,
            checksum_type: None,
            now: 13,
        },
    )
    .await;
    let current = gateway
        .read_object(repository, "main/object.bin")
        .await
        .unwrap();
    let ReadContent::Ordinary(current) = current.content else {
        panic!("expected ordinary overwrite");
    };

    assert!(
        recovered
            && crate::multipart::completed_etag(&terminal.session, &[(1, part_etag)])
                .is_ok_and(|etag| etag == Some(completion_etag.as_str()))
            && replacement.is_ok()
            && current == overwrite
    );
    gateway.shutdown().await;
}

#[tokio::test]
async fn put_checksums_accept_all_supported_algorithms_and_reject_mismatch() {
    use sha1::Digest as _;

    let body = b"123456789";
    let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    let metrics = Metrics::new().unwrap();
    let mut writer = crate::content::SpoolWriter::new(&metrics, None)
        .await
        .unwrap();
    writer.write(body, u64::MAX).await.unwrap();
    let spool = writer.finish().await.unwrap();
    for algorithm in [
        ChecksumAlgorithm::CRC32,
        ChecksumAlgorithm::CRC32C,
        ChecksumAlgorithm::CRC64NVME,
        ChecksumAlgorithm::SHA1,
        ChecksumAlgorithm::SHA256,
    ] {
        let calculated = calculated_checksums(&spool.digests, algorithm).unwrap();
        RequestChecksums {
            algorithm: Some(ChecksumAlgorithm::from_static(algorithm)),
            crc32: calculated.crc32,
            crc32c: calculated.crc32c,
            crc64nvme: calculated.crc64nvme,
            sha1: calculated.sha1,
            sha256: calculated.sha256,
        }
        .verify(&spool.digests)
        .unwrap();
    }

    let invalid = RequestChecksums {
        algorithm: Some(ChecksumAlgorithm::from_static(ChecksumAlgorithm::SHA256)),
        sha256: Some(encode(&sha2::Sha256::digest(b"different"))),
        ..Default::default()
    };
    let error = invalid.verify(&spool.digests).unwrap_err();
    assert_eq!(error.code().as_str(), "BadDigest");
}

#[test]
fn object_checksums_reject_multiple_algorithms() {
    let checksums = RequestChecksums {
        crc32: Some("AAAAAA==".to_owned()),
        sha256: Some("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_owned()),
        ..Default::default()
    };

    assert!(checksums.ensure_single_value().is_err());
}

#[test]
fn checksum_mode_accepts_case_insensitive_enabled_value() {
    let mode = ChecksumMode::from_static("enabled");
    let checksums = crate::attributes::Checksums {
        sha256: Some("checksum".to_owned()),
        ..Default::default()
    };

    assert_eq!(
        response_checksums(Some(&mode), Some(&checksums))
            .unwrap()
            .sha256,
        checksums.sha256
    );
}

#[test]
fn copy_accepts_explicit_standard_storage_class() {
    let input = CopyObjectInput::builder()
        .bucket("repo".to_owned())
        .key("main/copy.bin".to_owned())
        .copy_source(CopySource::Bucket {
            bucket: "repo".into(),
            key: "main/source.bin".into(),
            version_id: None,
        })
        .storage_class(Some(StorageClass::from_static(StorageClass::STANDARD)))
        .build()
        .unwrap();

    reject_copy_extensions(&input).unwrap();
}

#[test]
fn copy_destination_conditions_parse_official_headers() {
    let mut headers = http::HeaderMap::new();
    headers.insert(http::header::IF_MATCH, "\"current\"".parse().unwrap());

    assert_eq!(
        copy_destination_conditions(&headers).unwrap(),
        (
            Some(ETagCondition::ETag(ETag::Strong("current".to_owned()))),
            None,
        )
    );
}

#[test]
fn copy_destination_if_none_match_wildcard_is_preserved() {
    let mut headers = http::HeaderMap::new();
    headers.insert(http::header::IF_NONE_MATCH, "*".parse().unwrap());

    assert_eq!(
        copy_destination_conditions(&headers).unwrap(),
        (None, Some(ETagCondition::Any))
    );
}

#[test]
fn multi_delete_etag_maps_wildcard_and_strong_conditions() {
    assert_eq!(
        [
            multi_delete_condition(Some(ETag::Strong("*".to_owned()))),
            multi_delete_condition(Some(ETag::Strong("current".to_owned()))),
        ],
        [
            Some(ETagCondition::Any),
            Some(ETagCondition::ETag(ETag::Strong("current".to_owned()))),
        ]
    );
}

#[test]
fn copy_source_if_none_match_failure_returns_precondition_failed() {
    let condition = ETagCondition::ETag(ETag::Strong("current".to_owned()));
    let modified = timestamp(10).unwrap();

    let error = evaluate_conditions(
        None,
        Some(&condition),
        None,
        None,
        "current",
        &modified,
        ConditionContext::CopySource,
    )
    .unwrap_err();

    assert_eq!(error.code().as_str(), "PreconditionFailed");
}

#[test]
fn read_if_none_match_failure_returns_not_modified() {
    let condition = ETagCondition::ETag(ETag::Strong("current".to_owned()));
    let modified = timestamp(10).unwrap();

    let error = evaluate_conditions(
        None,
        Some(&condition),
        None,
        None,
        "current",
        &modified,
        ConditionContext::Read,
    )
    .unwrap_err();

    assert_eq!(error.code().as_str(), "NotModified");
}

#[test]
fn head_response_overrides_take_precedence_over_stored_metadata() {
    let stored = "stored-content-type".to_owned();
    assert_eq!(
        response_override(Some("requested-content-type".to_owned()), Some(&stored)),
        Some("requested-content-type".to_owned())
    );
    assert_eq!(
        response_override(None, Some(&stored)),
        Some("stored-content-type".to_owned())
    );
    assert_eq!(response_override::<String>(None, None), None);
}

#[test]
fn modeled_request_extensions_fail_closed() {
    let error = reject_get_extensions(&GetObjectInput {
        expected_bucket_owner: Some("owner".to_owned()),
        ..Default::default()
    })
    .unwrap_err();
    assert_eq!(error.code().as_str(), "NotImplemented");

    let error = reject_head_extensions(&HeadObjectInput {
        expected_bucket_owner: Some("owner".to_owned()),
        ..Default::default()
    })
    .unwrap_err();
    assert_eq!(error.code().as_str(), "NotImplemented");

    let error = reject_put_extensions(&PutObjectInput {
        write_offset_bytes: Some(0),
        ..Default::default()
    })
    .unwrap_err();
    assert_eq!(error.code().as_str(), "NotImplemented");

    let error = reject_list_extensions(&ListObjectsV2Input {
        fetch_owner: Some(true),
        ..Default::default()
    })
    .unwrap_err();
    assert_eq!(error.code().as_str(), "NotImplemented");
}

#[test]
fn empty_list_delimiter_is_treated_as_unset() {
    reject_list_extensions(&ListObjectsV2Input {
        delimiter: Some(String::new()),
        ..Default::default()
    })
    .unwrap();
}

#[test]
fn delete_if_match_is_supported_but_directory_only_conditions_are_not() {
    reject_delete_extensions(&DeleteObjectInput {
        if_match: Some(ETagCondition::Any),
        ..Default::default()
    })
    .unwrap();
    let error = reject_delete_extensions(&DeleteObjectInput {
        if_match_size: Some(1),
        ..Default::default()
    })
    .unwrap_err();
    assert_eq!(error.code().as_str(), "NotImplemented");
}

#[test]
fn xml_request_integrity_validates_md5_and_checksum_headers() {
    use md5::Digest as _;

    let body = b"tagging body";
    let digest = crate::server::RequestBodyDigest::new();
    digest.update(body);
    let mut req = S3Request {
        input: (),
        method: http::Method::PUT,
        uri: http::Uri::from_static("/repo/main/object?tagging"),
        headers: http::HeaderMap::new(),
        extensions: http::Extensions::new(),
        credentials: None,
        region: None,
        service: None,
        trailing_headers: None,
    };
    req.extensions.insert(digest);
    let md5 = base64::engine::general_purpose::STANDARD.encode(md5::Md5::digest(body));
    verify_xml_request_integrity(&req, Some(&md5), None, true).unwrap();

    let digest = crate::server::RequestBodyDigest::new();
    digest.update(body);
    let mut req = req;
    req.extensions = http::Extensions::new();
    req.extensions.insert(digest);
    let mut checksums = http::HeaderMap::new();
    let mut crc = crc_fast::Digest::new(crc_fast::CrcAlgorithm::Crc32IsoHdlc);
    crc.update(body);
    checksums.insert(
        "x-amz-checksum-crc32",
        base64::engine::general_purpose::STANDARD
            .encode(u32::try_from(crc.finalize()).unwrap().to_be_bytes())
            .parse()
            .unwrap(),
    );
    req.headers = checksums;
    verify_xml_request_integrity(
        &req,
        None,
        Some(&ChecksumAlgorithm::from_static(ChecksumAlgorithm::CRC32)),
        true,
    )
    .unwrap();

    let digest = crate::server::RequestBodyDigest::new();
    digest.update(body);
    req.extensions = http::Extensions::new();
    req.extensions.insert(digest);
    req.headers.clear();
    let error = verify_xml_request_integrity(&req, None, None, true).unwrap_err();
    assert_eq!(error.code().as_str(), "InvalidDigest");

    let digest = crate::server::RequestBodyDigest::new();
    digest.update(body);
    req.extensions = http::Extensions::new();
    req.extensions.insert(digest);
    req.headers.insert(
        "content-md5",
        base64::engine::general_purpose::STANDARD
            .encode(md5::Md5::digest(b"different"))
            .parse()
            .unwrap(),
    );
    let error = verify_xml_request_integrity(&req, None, None, false).unwrap_err();
    assert_eq!(error.code().as_str(), "BadDigest");
}

#[test]
fn multipart_page_bounds_reject_invalid_markers_and_sizes() {
    assert_eq!(
        multipart_page_bounds(Some(-1), None)
            .unwrap_err()
            .code()
            .as_str(),
        "InvalidArgument"
    );
    assert_eq!(
        multipart_page_bounds(None, Some(0))
            .unwrap_err()
            .code()
            .as_str(),
        "InvalidArgument"
    );
    assert_eq!(multipart_page_bounds(Some(7), Some(32)).unwrap(), (7, 32));
}

#[test]
fn git_trees_are_absent_from_the_object_namespace() {
    assert_eq!(
        object_entry_error(EntryKind::Tree).code().as_str(),
        "NoSuchKey"
    );
    assert_eq!(
        object_entry_error(EntryKind::Submodule).code().as_str(),
        "InvalidObjectState"
    );
}

#[test]
fn admission_and_read_limits_tell_clients_when_to_retry() {
    let limit = || crab_remote_git::Error::LimitExceeded {
        limit: "entries",
        actual: 129,
        maximum: 128,
    };
    let checkpoint = || {
        mutation::Error::Checkpoint(crab_remote::checkpoint::CheckpointError::Capacity {
            sources: 65,
            maximum: 0,
        })
    };
    for error in [
        slow_down_error(),
        remote_error(limit()),
        mutation_error(mutation::Error::Remote(limit())),
        mutation_error(mutation::Error::Batch(Arc::new(mutation::Error::Remote(
            limit(),
        )))),
        mutation_error(checkpoint()),
        mutation_error(mutation::Error::Batch(Arc::new(checkpoint()))),
    ] {
        assert_eq!(
            (
                error.code().as_str(),
                error.status_code(),
                error
                    .headers()
                    .and_then(|headers| headers.get(http::header::RETRY_AFTER)),
            ),
            (
                "SlowDown",
                Some(http::StatusCode::SERVICE_UNAVAILABLE),
                Some(&http::HeaderValue::from_static("1")),
            )
        );
    }
}

#[test]
fn scratch_capacity_pressure_is_a_retryable_s3_error() {
    let error = content_error(crate::content::Error::Capacity(
        crate::metrics::ScratchCapacityError::Exhausted,
    ));

    assert_eq!(error.code().as_str(), "SlowDown");
    assert_eq!(
        error
            .headers()
            .and_then(|headers| headers.get(http::header::RETRY_AFTER)),
        Some(&http::HeaderValue::from_static("1"))
    );
}

#[test]
fn virtual_directory_marker_supports_create_if_absent() {
    let input = PutObjectInput::builder()
        .bucket("repo".to_owned())
        .key("main/path/".to_owned())
        .if_none_match(Some(ETagCondition::Any))
        .build()
        .unwrap();

    assert!(virtual_marker_put_condition(&input).is_ok());
}

#[test]
fn streaming_transport_encoding_is_not_stored_as_object_metadata() {
    assert_eq!(stored_content_encoding(Some("aws-chunked"), true), None);
    assert_eq!(
        stored_content_encoding(Some("gzip, aws-chunked"), true).as_deref(),
        Some("gzip")
    );
    assert_eq!(
        stored_content_encoding(Some("AWS-CHUNKED, br"), true).as_deref(),
        Some("br")
    );
}

#[test]
fn ordinary_content_encoding_is_preserved_verbatim() {
    assert_eq!(
        stored_content_encoding(Some("gzip, aws-chunked"), false).as_deref(),
        Some("gzip, aws-chunked")
    );
    assert_eq!(stored_content_encoding(None, true), None);
}

#[test]
fn bounded_pages_keep_only_one_lookahead_item() {
    let (page, truncated) = bounded_page(0..10_001, MAX_BUCKETS_PER_PAGE);

    assert!(truncated);
    assert_eq!(page.len(), MAX_BUCKETS_PER_PAGE);
    assert_eq!(page[0], 0);
    assert_eq!(page[MAX_BUCKETS_PER_PAGE - 1], MAX_BUCKETS_PER_PAGE - 1);
}

#[test]
fn bounded_pages_report_complete_short_inputs() {
    let (page, truncated) = bounded_page(0..3, MAX_BUCKETS_PER_PAGE);

    assert!(!truncated);
    assert_eq!(page, [0, 1, 2]);
}
