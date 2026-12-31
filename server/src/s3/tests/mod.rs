//! The S3 surface through a real listener, with SigV4-signed requests.

use axum::http::StatusCode;
use reqwest::Method;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::tests::{
    http::Harness,
    s3::{Key, create_key, serve, signed, signed_with, text, xml_value},
};

#[cfg(unix)]
mod aws;

mod lancedb;

#[tokio::test(flavor = "multi_thread")]
async fn access_requires_the_signing_secret_to_still_match_the_live_key() {
    use s3s::auth::{Credentials, S3Auth};

    let h = Harness::with_ci_key("s3-request-key").await;
    let cookie = h.login().await;
    let key = create_key(&h, &cookie, "read").await;
    let keys = super::SharedKeys(h.server.clone());
    let signed = Credentials {
        secret_key: keys.get_secret_key(&key.id).await.unwrap(),
        access_key: key.id.clone(),
    };
    assert!(keys.account_principal(&signed).await.is_ok());
    let other = create_key(&h, &cookie, "write").await;
    let mismatched = Credentials {
        secret_key: signed.secret_key.clone(),
        access_key: other.id,
    };
    assert!(matches!(keys.account_principal(&mismatched).await,
        Err(error) if error.code() == &s3s::S3ErrorCode::AccessDenied));

    h.write(
        Method::DELETE,
        &format!("/api/s3-access-keys/{}", key.id),
        &cookie,
        json!({}),
    )
    .await
    .error_for_status()
    .unwrap();
    assert!(matches!(keys.account_principal(&signed).await,
        Err(error) if error.code() == &s3s::S3ErrorCode::InvalidAccessKeyId));
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn access_keys_sign_for_their_account_until_revoked() {
    let h = Harness::with_ci_key("s3").await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "read").await;
    assert!(key.id.starts_with("CRAB") && key.id.len() == 36);
    assert_eq!(key.secret.len(), 40);

    // Listings name each key once and never its secret.
    let listed = h.json("/api/s3-access-keys", &alice).await;
    assert_eq!(listed["keys"][0]["access_key_id"], key.id.as_str());
    assert_eq!(listed["region"], "us-east-1");
    assert!(!listed.to_string().contains(&key.secret));

    let s3 = serve(&h).await;
    let root = format!("{}/", s3.endpoint);
    let (status, body) = text(signed(&h, Method::GET, &root, b"", &key)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("<Name>team</Name>"), "{body}");

    let forged = Key {
        id: key.id.clone(),
        secret: "0".repeat(40),
    };
    let (status, body) = text(signed(&h, Method::GET, &root, b"", &forged)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.contains("SignatureDoesNotMatch"), "{body}");

    let (status, body) = text(h.http.get(&root)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.contains("AccessDenied"), "{body}");

    let revoked = h
        .write(
            Method::DELETE,
            &format!("/api/s3-access-keys/{}", key.id),
            &alice,
            json!({}),
        )
        .await;
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    let (status, body) = text(signed(&h, Method::GET, &root, b"", &key)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.contains("InvalidAccessKeyId"), "{body}");
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn writes_publish_commits_that_reads_and_listings_follow() {
    let h = Harness::with_ci_key("s3").await;
    let alice = h.login().await;
    let writer = create_key(&h, &alice, "write").await;
    let reader = create_key(&h, &alice, "read").await;
    let s3 = serve(&h).await;
    let object = format!("{}/team/private/data/docs/hello.txt", s3.endpoint);
    let content = b"hello from s3\n";
    let oid = crab_remote::objects::object_id(gix_object::Kind::Blob, content).unwrap();

    // The first write creates the branch with a root commit.
    let response = signed(&h, Method::PUT, &object, content, &writer)
        .send()
        .await
        .unwrap();
    let etag = response.headers().get("etag").cloned();
    let status = response.status();
    let body = response.text().await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(etag.unwrap(), format!("\"{oid}\"").as_str());

    let response = signed(&h, Method::GET, &object, b"", &reader)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["etag"], format!("\"{oid}\"").as_str());
    assert!(response.headers().contains_key("last-modified"));
    assert_eq!(response.bytes().await.unwrap().as_ref(), content);

    let response = signed(&h, Method::GET, &object, b"", &reader)
        .header("range", "bytes=0-4")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()["content-range"], "bytes 0-4/14");
    assert_eq!(response.bytes().await.unwrap().as_ref(), b"hello");

    for (query, expected) in [
        ("", "<Prefix>private/</Prefix>"),
        ("prefix=private/", "<Prefix>private/data/</Prefix>"),
        (
            "prefix=private/data/&delimiter=/",
            "<Prefix>private/data/docs/</Prefix>",
        ),
        (
            "prefix=private/data/",
            "<Key>private/data/docs/hello.txt</Key>",
        ),
        ("prefix=private/data/", "<Size>14</Size>"),
    ] {
        let url = format!("{}/team?list-type=2&{query}", s3.endpoint);
        let (status, body) = text(signed(&h, Method::GET, &url, b"", &reader)).await;
        assert_eq!(status, StatusCode::OK, "{query}: {body}");
        assert!(body.contains(expected), "{query}: {body}");
    }

    // Conditional creates fail on an existing key; read keys never write.
    let (status, _) =
        text(signed(&h, Method::PUT, &object, b"replaced", &writer).header("if-none-match", "*"))
            .await;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED);
    let (status, body) = text(signed(&h, Method::PUT, &object, b"replaced", &reader)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, body) = text(signed(&h, Method::DELETE, &object, b"", &writer)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = text(signed(&h, Method::GET, &object, b"", &reader)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.contains("NoSuchKey"), "{body}");
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_create_only_writes_preserve_the_winning_object() {
    let h = Harness::with_ci_key("s3-conditional-create").await;
    let alice = h.login().await;
    let writer = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let object = format!("{}/team/private/data/winner", s3.endpoint);
    let create = |body: &[u8]| {
        text(signed(&h, Method::PUT, &object, body, &writer).header("if-none-match", "*"))
    };
    let ((first, _), (second, _)) = tokio::join!(create(b"first"), create(b"second"));
    let winner = match (first, second) {
        (StatusCode::OK, StatusCode::PRECONDITION_FAILED) => "first",
        (StatusCode::PRECONDITION_FAILED, StatusCode::OK) => "second",
        other => {
            panic!("expected one successful create and one failed precondition, got {other:?}")
        }
    };
    let (status, body) = text(signed(&h, Method::GET, &object, b"", &writer)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, winner);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn protected_branches_refuse_direct_s3_writes() {
    let h = Harness::with_ci_key("s3").await;
    let alice = h.login().await;
    let writer = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let readme = format!("{}/team/private/main/README.md", s3.endpoint);
    // The fixture protects main with required reviews. Creating the branch
    // is a push like any other; changing it afterwards needs a pull request.
    let (status, body) = text(signed(&h, Method::PUT, &readme, b"first\n", &writer)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = text(signed(&h, Method::PUT, &readme, b"second\n", &writer)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("protected"), "{body}");
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn members_without_write_access_cannot_publish() {
    let h = Harness::with_ci_key("s3").await;
    let _alice = h.login().await;
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let key = create_key(&h, &bob, "write").await;
    let s3 = serve(&h).await;
    let object = format!("{}/team/private/main/notes.txt", s3.endpoint);
    let (status, body) = text(signed(&h, Method::PUT, &object, b"notes", &key)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("AccessDenied"), "{body}");
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn large_and_pointer_shaped_puts_become_lfs_objects() {
    let h = Harness::with_ci_key("s3").await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let object = format!("{}/team/private/data/models/big.bin", s3.endpoint);
    let content: Vec<u8> = (0..2 * 1024 * 1024 + 7)
        .map(|index| (index % 251) as u8)
        .collect();
    let response = signed(&h, Method::PUT, &object, &content, &key)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let etag = response.headers()["etag"].to_str().unwrap().to_owned();
    // The ETag names the LFS pointer blob that reads and listings report too.
    let pointer = crab_git::LfsPointer {
        oid: Sha256::digest(&content).into(),
        size: content.len() as u64,
        extensions: Vec::new(),
    }
    .serialize();
    let pointer_oid = crab_remote::objects::object_id(gix_object::Kind::Blob, &pointer).unwrap();
    assert_eq!(etag, format!("\"{pointer_oid}\""));
    let response = signed(&h, Method::GET, &object, b"", &key)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["etag"], etag.as_str());
    assert_eq!(response.bytes().await.unwrap().as_ref(), content.as_slice());
    let response = signed(&h, Method::GET, &object, b"", &key)
        .header("range", "bytes=1048576-1048580")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        response.bytes().await.unwrap().as_ref(),
        &content[1_048_576..=1_048_580]
    );
    // Git clients smudge the file because its folder's attributes track it.
    let attributes = format!("{}/team/private/data/models/.gitattributes", s3.endpoint);
    let (status, rules) = text(signed(&h, Method::GET, &attributes, b"", &key)).await;
    assert_eq!(status, StatusCode::OK, "{rules}");
    assert!(
        rules.contains("\"/big.bin\" filter=lfs diff=lfs merge=lfs -text"),
        "{rules}"
    );

    // Replacing an LFS file keeps it in LFS, even with small content.
    let response = signed(&h, Method::PUT, &object, b"small", &key)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let blob = crab_remote::objects::object_id(gix_object::Kind::Blob, b"small").unwrap();
    assert_ne!(response.headers()["etag"], format!("\"{blob}\"").as_str());
    let response = signed(&h, Method::GET, &object, b"", &key)
        .send()
        .await
        .unwrap();
    assert_eq!(response.bytes().await.unwrap().as_ref(), b"small");

    // Bytes shaped like a pointer read back as themselves.
    let shaped = format!(
        "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize 3\n",
        "a".repeat(64)
    );
    let notes = format!("{}/team/private/data/notes.txt", s3.endpoint);
    let (status, body) = text(signed(&h, Method::PUT, &notes, shaped.as_bytes(), &key)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let response = signed(&h, Method::GET, &notes, b"", &key)
        .send()
        .await
        .unwrap();
    assert_eq!(response.bytes().await.unwrap().as_ref(), shaped.as_bytes());
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn multipart_uploads_publish_one_object_and_complete_idempotently() {
    let h = Harness::with_ci_key("s3").await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let object = format!("{}/team/private/data/upload.bin", s3.endpoint);
    let (status, body) = text(signed(
        &h,
        Method::POST,
        &format!("{object}?uploads"),
        b"",
        &key,
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let upload = xml_value(&body, "UploadId");
    let first = vec![b'a'; 5 * 1024 * 1024];
    let second = b"tail".to_vec();
    let mut etags = Vec::new();
    for (number, part) in [(1, &first), (2, &second)] {
        let response = signed(
            &h,
            Method::PUT,
            &format!("{object}?partNumber={number}&uploadId={upload}"),
            part,
            &key,
        )
        .send()
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        etags.push(response.headers()["etag"].to_str().unwrap().to_owned());
    }
    let (status, body) = text(signed(
        &h,
        Method::GET,
        &format!("{object}?uploadId={upload}"),
        b"",
        &key,
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("<PartNumber>2</PartNumber>"), "{body}");
    let (status, body) = text(signed(
        &h,
        Method::GET,
        &format!("{}/team?uploads", s3.endpoint),
        b"",
        &key,
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains(&upload), "{body}");

    let complete = format!(
        "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>{}</ETag></Part><Part><PartNumber>2</PartNumber><ETag>{}</ETag></Part></CompleteMultipartUpload>",
        etags[0], etags[1]
    );
    let url = format!("{object}?uploadId={upload}");
    let (status, body) = text(signed(&h, Method::POST, &url, complete.as_bytes(), &key)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let etag = xml_value(&body, "ETag");
    // A client retrying after a timeout gets the same object.
    let (status, again) = text(signed(&h, Method::POST, &url, complete.as_bytes(), &key)).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(xml_value(&again, "ETag"), etag);
    let response = signed(&h, Method::GET, &object, b"", &key)
        .send()
        .await
        .unwrap();
    assert_eq!(response.headers()["etag"], etag.as_str());
    let original = [first, second].concat();
    assert_eq!(
        response.bytes().await.unwrap().as_ref(),
        original.as_slice()
    );

    // UploadPartCopy assembles ranges of a stored object into a new one.
    let copied = format!("{}/team/private/data/copied.bin", s3.endpoint);
    let (status, body) = text(signed(
        &h,
        Method::POST,
        &format!("{copied}?uploads"),
        b"",
        &key,
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let copy_upload = xml_value(&body, "UploadId");
    let mut copy_etags = Vec::new();
    for (number, range) in [(1, "bytes=0-5242879"), (2, "bytes=5242880-5242883")] {
        let (status, body) = text(signed_with(
            &h,
            Method::PUT,
            &format!("{copied}?partNumber={number}&uploadId={copy_upload}"),
            b"",
            &key,
            &[
                ("x-amz-copy-source", "team/private/data/upload.bin"),
                ("x-amz-copy-source-range", range),
            ],
        ))
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        copy_etags.push(xml_value(&body, "ETag"));
    }
    assert_eq!(copy_etags, etags);
    let (status, body) = text(signed(
        &h,
        Method::POST,
        &format!("{copied}?uploadId={copy_upload}"),
        complete.as_bytes(),
        &key,
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(xml_value(&body, "ETag"), etag);

    // An aborted upload is gone.
    let (_, body) = text(signed(
        &h,
        Method::POST,
        &format!("{object}?uploads"),
        b"",
        &key,
    ))
    .await;
    let aborted = xml_value(&body, "UploadId");
    let url = format!("{object}?uploadId={aborted}");
    let (status, body) = text(signed(&h, Method::DELETE, &url, b"", &key)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = text(signed(&h, Method::GET, &url, b"", &key)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.contains("NoSuchUpload"), "{body}");
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn copies_within_a_repository_reuse_the_stored_object() {
    let h = Harness::with_ci_key("s3").await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let source = format!("{}/team/private/data/a.txt", s3.endpoint);
    let response = signed(&h, Method::PUT, &source, b"copied\n", &key)
        .send()
        .await
        .unwrap();
    let etag = response.headers()["etag"].to_str().unwrap().to_owned();
    // SDK copies read the source's tags first; objects carry none.
    let (status, body) = text(signed(
        &h,
        Method::GET,
        &format!("{source}?tagging"),
        b"",
        &key,
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("TagSet") && !body.contains("<Tag>"), "{body}");
    let copy = format!("{}/team/private/data/nested/b.txt", s3.endpoint);
    let (status, body) = text(signed_with(
        &h,
        Method::PUT,
        &copy,
        b"",
        &key,
        &[("x-amz-copy-source", "team/private/data/a.txt")],
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(xml_value(&body, "ETag"), etag);
    let response = signed(&h, Method::GET, &copy, b"", &key)
        .send()
        .await
        .unwrap();
    assert_eq!(response.bytes().await.unwrap().as_ref(), b"copied\n");
    h.close().await;
}

async fn organization_repository(h: &Harness) -> uuid::Uuid {
    use crate::catalog::{MembershipActor, OrganizationAccess};

    let (organization, _, _) = crate::tests::http::organizations::bootstrap(h).await;
    let repository = h.server.repositories.values()[0].clone();
    let catalog = h.server.catalog().unwrap();
    let revision = catalog
        .membership("team", "private")
        .await
        .unwrap()
        .revision;
    catalog
        .set_organization_access(
            "team",
            "private",
            repository.id,
            revision,
            OrganizationAccess {
                id: organization,
                teams: Vec::new(),
            },
            MembershipActor {
                issuer: h.provider.issuer.clone(),
                subject: "test-operator".into(),
            },
        )
        .await
        .unwrap();
    catalog.mark_cell_ready(repository.id).await.unwrap();
    let (document, _) = catalog.load().await.unwrap();
    h.server.install_catalog(document).await.unwrap();
    organization
}

#[tokio::test(flavor = "multi_thread")]
async fn organizations_can_turn_s3_access_off() {
    let h = Harness::with_ci_key("s3").await;
    let organization = organization_repository(&h).await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let object = format!("{}/team/private/data/a.txt", s3.endpoint);
    let (status, body) = text(signed(&h, Method::PUT, &object, b"allowed", &key)).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let path = format!("/api/organizations/{organization}/repository-policy");
    let mut policy = h.json(&path, &alice).await;
    assert_eq!(policy["s3_access"], true);
    policy["s3_access"] = json!(false);
    h.write(Method::PUT, &path, &alice, policy)
        .await
        .error_for_status()
        .unwrap();
    for method in [Method::PUT, Method::GET] {
        let (status, body) = text(signed(&h, method.clone(), &object, b"", &key)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method}: {body}");
        assert!(body.contains("turned off S3"), "{method}: {body}");
    }
    let (status, body) = text(signed(
        &h,
        Method::GET,
        &format!("{}/", s3.endpoint),
        b"",
        &key,
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("<Name>team</Name>"), "{body}");
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn puts_over_crab_files_store_new_crab_content() {
    use crate::tests::xet::{SOURCE_FILE, publish_history};

    let h = Harness::with_ci_key("s3").await;
    let repository = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let mut catalog = crab_metadata::capsule_protocol::PointerCatalog::new();
    SOURCE_FILE.stage(&repository.layout, &mut catalog).await;
    let pointer = SOURCE_FILE.pointer(SOURCE_FILE.content.len(), SOURCE_FILE.shard_hash);
    let history =
        crate::tests::git::history_with_entries(&[("model.bin", 0o100644, pointer.as_bytes())]);
    publish_history(&repository.layout, "refs/heads/crab", history, catalog).await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let object = format!("{}/team/private/crab/model.bin", s3.endpoint);
    let response = signed(&h, Method::GET, &object, b"", &key)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.bytes().await.unwrap().as_ref(),
        SOURCE_FILE.content
    );

    // A spooled body and an in-memory one both stay Crab files.
    let large: Vec<u8> = (0..3 * 1024 * 1024 + 11)
        .map(|index| (index % 239) as u8)
        .collect();
    for content in [large, b"small replacement".to_vec()] {
        let response = signed(&h, Method::PUT, &object, &content, &key)
            .send()
            .await
            .unwrap();
        let etag = response
            .headers()
            .get("etag")
            .map(|value| value.to_str().unwrap().to_owned());
        let (status, body) = (response.status(), response.text().await.unwrap());
        assert_eq!(status, StatusCode::OK, "{body}");
        let response = h
            .http
            .get(format!(
                "{}/api/repos/team/private/file-preview?rev=refs%2Fheads%2Fcrab&path=model.bin",
                h.origin
            ))
            .header(reqwest::header::COOKIE, &alice)
            .send()
            .await
            .unwrap();
        let (status, preview) = (response.status(), response.text().await.unwrap());
        assert_eq!(status, StatusCode::OK, "{preview}");
        let preview: serde_json::Value = serde_json::from_str(&preview).unwrap();
        assert_eq!(preview["classification"], "CrabPointer", "{preview}");
        assert_eq!(
            etag.as_deref(),
            Some(format!("\"{}\"", preview["oid"].as_str().unwrap()).as_str())
        );
        let response = signed(&h, Method::GET, &object, b"", &key)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.bytes().await.unwrap().as_ref(), content.as_slice());
        let response = signed(&h, Method::GET, &object, b"", &key)
            .header("range", "bytes=2-6")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(response.bytes().await.unwrap().as_ref(), &content[2..=6]);
    }
    h.close().await;
}
