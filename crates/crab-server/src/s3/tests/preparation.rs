use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn catalog_preparation_fences_signed_and_anonymous_s3_until_admission_resumes() {
    let h = Harness::with_ci_key("s3").await;
    let alice = h.login().await;
    let key = create_key(&h, &alice, "write").await;
    let s3 = serve(&h).await;
    let root = format!("{}/", s3.endpoint);
    let object = format!("{}/team/private/data/preparation.txt", s3.endpoint);
    let content = b"after preparation";
    h.server.preparation.set_catalog(false);
    for (status, body) in [
        text(signed(&h, Method::GET, &root, b"", &key)).await,
        text(h.http.get(&root)).await,
        text(signed(&h, Method::PUT, &object, content, &key)).await,
    ] {
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert!(body.contains("ServiceUnavailable"), "{body}");
    }
    h.server.preparation.set_catalog(true);
    let catalog = h.server.catalog().unwrap();
    catalog
        .mark_cell_ready(h.server.repositories.values()[0].id)
        .await
        .unwrap();
    let (query, _, _) = crate::git_import::identity_preparation::tests::seed(
        catalog.root(),
        crate::git_import::identity_preparation::Origin::Account {
            identity: crate::cells::directory::IdentityKey {
                issuer: h.provider.issuer.clone(),
                subject: "alice-id".into(),
            },
        },
    )
    .await;
    h.server
        .install_catalog(catalog.load().await.unwrap().0)
        .await
        .unwrap();
    for (status, body) in [
        text(signed(&h, Method::GET, &root, b"", &key)).await,
        text(h.http.get(&root)).await,
        text(signed(&h, Method::PUT, &object, content, &key)).await,
    ] {
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert!(body.contains("ServiceUnavailable"), "{body}");
    }
    let (status, report) = crate::tests::http::management::request(
        &h.server,
        "POST",
        "/internal/identities/imports",
        json!(query),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{report}");
    let actor = h.account_id("alice-id").await;
    let (status, receipt) = crate::tests::http::management::request(
        &h.server, "PUT", "/internal/identities/imports", json!({
            "query":report["frame"]["query"],"expected":report["frame"]["digest"],
            "expected_source":report["source"]["fingerprint"],"actor":actor,"reason":"Prepare S3 migration source",
        }),
    ).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{receipt}");
    for revision in 0..2 {
        let (status, certificate) = crate::tests::http::management::request(
            &h.server,
            "PUT",
            "/internal/identities/imports/certificate",
            json!({
                "expected_source":report["source"]["fingerprint"],"expected_revision":revision,
                "actor":actor,"reason":"Certify S3 migration source","writers_drained":true,
            }),
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK, "{certificate}");
        if revision == 0 {
            let (status, body) = text(signed(&h, Method::GET, &root, b"", &key)).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        }
    }
    let (status, body) = text(signed(&h, Method::GET, &object, b"", &key)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = text(signed(&h, Method::PUT, &object, content, &key)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = text(signed(&h, Method::GET, &object, b"", &key)).await;
    assert_eq!(
        (status, body.as_bytes()),
        (StatusCode::OK, content.as_slice())
    );
    h.close().await;
}
