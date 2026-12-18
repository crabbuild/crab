use super::*;

#[tokio::test]
async fn releases_guard_the_repository_and_preserve_native_asset_bytes() {
    let h = rooted().await;
    let (cookie, key) = alice(&h).await;
    let limited = token(&h, &cookie, &["read:org"]).await;
    let path = "/crab/repos/alice/project/releases";
    rest(
        &h,
        &key,
        Method::POST,
        "/user/repos",
        Some(json!({"name":"project","private":true,"auto_init":true})),
    )
    .await
    .error_for_status()
    .unwrap();
    assert_eq!(
        rest(&h, &limited, Method::GET, path, None).await.status(),
        StatusCode::FORBIDDEN
    );
    let target: Value = rest(&h, &key, Method::GET, &format!("{path}/target"), None)
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = target["repository_id"].as_str().unwrap();
    let input = json!({"request_id":uuid::Uuid::now_v7(),"tag_name":"beta/v1","target_oid":target["commit"],"title":"Preview","body":"","prerelease":true,"draft":true});
    let stale = format!("{path}?repository_id={}", uuid::Uuid::now_v7());
    assert_eq!(
        rest(&h, &key, Method::POST, &stale, Some(input.clone()))
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let created: Value = rest(
        &h,
        &key,
        Method::POST,
        &format!("{path}?repository_id={id}"),
        Some(input),
    )
    .await
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap();
    let detail: Value = rest(
        &h,
        &key,
        Method::GET,
        &format!("{path}?tag=beta%2Fv1"),
        None,
    )
    .await
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(detail["number"], created["number"]);
    let assets = format!("{path}/{}/assets", created["number"]);
    let receipt = uuid::Uuid::now_v7();
    let digest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    let upload = format!(
        "{}/api/v3{assets}?repository_id={id}&request_id={receipt}&name=test.bin&version={}&size=3&sha256={digest}",
        h.origin, detail["version"]
    );
    let result = h
        .http
        .post(upload)
        .bearer_auth(&key)
        .header(header::CONTENT_TYPE, "application/x-test")
        .body("abc")
        .send()
        .await
        .unwrap();
    assert_eq!(result.status(), StatusCode::CREATED);
    let download = format!("{assets}/{receipt}?repository_id={id}");
    let response = rest(&h, &key, Method::GET, &download, None)
        .await
        .error_for_status()
        .unwrap();
    assert_eq!(response.headers()[header::CONTENT_LENGTH], "3");
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/x-test"
    );
    assert_eq!(&response.bytes().await.unwrap()[..], b"abc");
    h.close().await;
}
