use super::*;
use crate::tests::http::tenant_credentials::TenantResource;
use crate::{RepositoryAccess, catalog::visibility::Visibility};
use uuid::Uuid;

async fn approve(h: &Harness, cookie: &str, r: &TenantResource, key: &Key) -> Value {
    let (_, principal) = h
        .server
        .auth
        .as_ref()
        .unwrap()
        .s3_credential(&key.id)
        .await
        .unwrap()
        .unwrap();
    h.approve_tenant_personal(
        r.tenant.tenant,
        cookie,
        principal.personal_credential().unwrap(),
        RepositoryAccess::Write,
    )
    .await
}
async fn revoke(h: &Harness, cookie: &str, r: &TenantResource, proof: &Value) {
    let response=h.write(Method::POST,&format!("/api/tenants/{}/credentials/authorizations/{}/revoke",r.tenant.tenant,proof["id"].as_str().unwrap()),cookie,
        json!({"request_id":proof["request"],"revocation_revision":proof["revocation_revision"],"reason":"Explicitly retire this Tenant key approval"})).await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread")]
async fn sigv4_put_copy_and_materialized_parts_require_each_tenants_current_approval() {
    let h = Harness::with_ci_key("tenant-sigv4-effects").await;
    let cookie = h.login().await;
    let a = h
        .configure_tenant_resource(&cookie, "source", Visibility::Private)
        .await;
    let b = h
        .configure_tenant_resource(&cookie, "destination", Visibility::Private)
        .await;
    let key = create_key(&h, &cookie, "write").await;
    let s3 = serve(&h).await;
    let source = format!("{}/{}/{}/data/source.txt", s3.endpoint, a.owner, a.name);
    let target = format!("{}/{}/{}/data/copied.txt", s3.endpoint, b.owner, b.name);
    let (status, _) = text(signed(
        &h,
        Method::PUT,
        &source,
        b"owned source bytes",
        &key,
    ))
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    for r in [&a, &b] {
        h.allow_tenant_personal_policy(&r.tenant).await;
        h.complete_tenant_sso(r.tenant.tenant, &cookie, r.tenant.binding, "alice-id")
            .await;
    }
    let a_proof = approve(&h, &cookie, &a, &key).await;
    let (status, body) = text(signed(
        &h,
        Method::PUT,
        &source,
        b"owned source bytes",
        &key,
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let copy_source = format!("{}/{}/data/source.txt", a.owner, a.name);
    let (status, _) = text(signed_with(
        &h,
        Method::PUT,
        &target,
        b"",
        &key,
        &[("x-amz-copy-source", &copy_source)],
    ))
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let b_proof = approve(&h, &cookie, &b, &key).await;
    let (status, body) = text(signed_with(
        &h,
        Method::PUT,
        &target,
        b"",
        &key,
        &[("x-amz-copy-source", &copy_source)],
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        text(signed(&h, Method::GET, &target, b"", &key)).await,
        (StatusCode::OK, "owned source bytes".into())
    );
    let materialized = format!(
        "{}/{}/{}/data/materialized.txt",
        s3.endpoint, b.owner, b.name
    );
    let (status, body) = text(signed(
        &h,
        Method::POST,
        &format!("{materialized}?uploads"),
        b"",
        &key,
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let upload = xml_value(&body, "UploadId");
    let (status, body) = text(signed_with(
        &h,
        Method::PUT,
        &format!("{materialized}?partNumber=1&uploadId={upload}"),
        b"",
        &key,
        &[("x-amz-copy-source", &copy_source)],
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let etag = xml_value(&body, "ETag");
    revoke(&h, &cookie, &a, &a_proof).await;
    let (status, _) = text(signed_with(
        &h,
        Method::PUT,
        &target,
        b"",
        &key,
        &[("x-amz-copy-source", &copy_source)],
    ))
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // The completed part already owns its bytes in destination upload storage;
    // finishing it consumes no lazy source URL or revived source approval.
    let complete = format!(
        "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>{etag}</ETag></Part></CompleteMultipartUpload>"
    );
    let (status, body) = text(signed(
        &h,
        Method::POST,
        &format!("{materialized}?uploadId={upload}"),
        complete.as_bytes(),
        &key,
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        text(signed(&h, Method::GET, &materialized, b"", &key)).await,
        (StatusCode::OK, "owned source bytes".into())
    );
    let (status, body) = text(signed(
        &h,
        Method::POST,
        &format!("{target}?uploads"),
        b"",
        &key,
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let pending = xml_value(&body, "UploadId");
    revoke(&h, &cookie, &b, &b_proof).await;
    assert_eq!(
        text(signed(&h, Method::PUT, &target, b"forbidden", &key))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (status, body) = text(signed(
        &h,
        Method::GET,
        &format!("{}/{}?uploads", s3.endpoint, b.owner),
        b"",
        &key,
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains(&pending));
    assert_eq!(
        text(signed(
            &h,
            Method::GET,
            &format!("{target}?uploadId={pending}"),
            b"",
            &key
        ))
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    drop(s3);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn multipart_owner_is_stable_account_uuid_across_bindings_not_equal_raw_claims() {
    let h = Harness::with_ci_key("multipart-account-owner").await;
    let cookie = h.login().await;
    let alice = h.account_id("alice-id").await;
    let bob = h.account_id("bob-id").await;
    let membership = h.json("/api/repos/team/private/members", &cookie).await;
    let response=h.write(Method::PUT,"/api/repos/team/private/members",&cookie,json!({
        "expected_revision":membership["revision"],"members":[{"account":alice,"name":"Alice","access":"admin"},{"account":bob,"name":"Bob","access":"write"}],"groups":[]})).await;
    assert_eq!(response.status(), StatusCode::OK);
    let key = create_key(&h, &cookie, "write").await;
    let alias = h
        .login_bound_account(alice, "multipart-alias", "Alice alias")
        .await;
    let alias_key = create_key(&h, &alias, "write").await;
    let other = h
        .login_bound_account(bob, "alice-id", "Other actual account")
        .await;
    let other_key = create_key(&h, &other, "write").await;
    let auth = h.server.auth.as_ref().unwrap();
    let (_, first) = auth.s3_credential(&key.id).await.unwrap().unwrap();
    let (_, different) = auth.s3_credential(&other_key.id).await.unwrap().unwrap();
    assert_ne!(first.account_id(), different.account_id());
    let first_identity = first.identity().unwrap();
    let other_identity = different.identity().unwrap();
    assert_eq!(
        (first_identity.issuer, first_identity.subject),
        (other_identity.issuer, other_identity.subject)
    );
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    assert!(
        crate::app::membership(&h.server, &different, &repo)
            .await
            .unwrap()
            .principal
            .can_write(repo.id)
    );
    let s3 = serve(&h).await;
    let object = format!("{}/team/private/data/account-owned.bin", s3.endpoint);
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
    let part = format!("{object}?partNumber=1&uploadId={upload}");
    let (status, body) = text(signed(
        &h,
        Method::PUT,
        &part,
        b"cross-account must not write",
        &other_key,
    ))
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.contains("NoSuchUpload"));
    let response = signed(
        &h,
        Method::PUT,
        &part,
        b"same account different binding",
        &alias_key,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let etag = response.headers()["etag"].to_str().unwrap().to_owned();
    let complete = format!(
        "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>{etag}</ETag></Part></CompleteMultipartUpload>"
    );
    let (status, body) = text(signed(
        &h,
        Method::POST,
        &format!("{object}?uploadId={upload}"),
        complete.as_bytes(),
        &alias_key,
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        text(signed(&h, Method::GET, &object, b"", &key)).await,
        (StatusCode::OK, "same account different binding".into())
    );
    let root = h.server.catalog().unwrap().root().clone();
    let path = root.path(&format!(
        ".crab/http-server/v2/s3-uploads/uploads/team/{upload}.json"
    ));
    let (bytes, _) = root
        .store
        .get_with_etag_bounded(&path, 16 * 1024)
        .await
        .unwrap();
    let record: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(record["format"], 2);
    assert_eq!(record["account"], json!(alice));
    assert!(record.get("issuer").is_none() && record.get("subject").is_none());
    // Seed only retired temporary data, never an authority mapping. New readers
    // neither adopt it nor rewrite/delete its original bytes.
    let old_id = Uuid::now_v7().simple().to_string();
    let mut old = record;
    old["format"] = json!(1);
    old["id"] = json!(Uuid::parse_str(&old_id).unwrap());
    old.as_object_mut().unwrap().remove("account");
    old["issuer"] = json!(h.provider.issuer);
    old["subject"] = json!("alice-id");
    let old_bytes = bytes::Bytes::from(serde_json::to_vec(&old).unwrap());
    let old_path = root.path(&format!(
        ".crab/http-server/v1/s3-uploads/uploads/team/{old_id}.json"
    ));
    root.store
        .put_exact(&old_path, old_bytes.clone())
        .await
        .unwrap();
    let (status, body) = text(signed(
        &h,
        Method::GET,
        &format!("{object}?uploadId={old_id}"),
        b"",
        &key,
    ))
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.contains("NoSuchUpload"));
    assert_eq!(
        root.store
            .get_with_etag_bounded(&old_path, 16 * 1024)
            .await
            .unwrap()
            .0,
        old_bytes
    );
    drop(s3);
    h.close().await;
}
