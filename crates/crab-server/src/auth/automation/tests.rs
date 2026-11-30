use crate::{
    auth::AuthError,
    tests::http::{Harness, organizations::bootstrap},
};
use axum::http::{HeaderMap, header};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread")]
async fn automation_native_outage_retains_authority_error_instead_of_anonymous_credentials() {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let h =
        Harness::new_with_store_and_prefix(false, false, store, "automation-source-error").await;
    // Shared setup registers the existing roster before original-source
    // preparation. All service issuance below uses real public administration.
    h.initialize_directory().await;
    let (organization, _, _) = bootstrap(&h).await;
    let alice = h.login().await;
    let response = h
        .write(
            Method::POST,
            &format!("/api/organizations/{organization}/repositories/creation"),
            &alice,
            json!({"request_id":Uuid::now_v7(),"name":"checkout","description":""}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let repository: Value = response.json().await.unwrap();
    let path = format!("/api/organizations/{organization}/automation");
    let response=h.write(Method::POST,&path,&alice,json!({"expected_version":0,"edit":{
        "kind":"create","name":"Outage service","grants":[{"repository":repository["id"],"access":"read"}]}})).await;
    assert_eq!(response.status(), StatusCode::OK);
    let identity: Value = response.json().await.unwrap();
    let response = h
        .write(
            Method::POST,
            &path,
            &alice,
            json!({"expected_version":1,"edit":{
        "kind":"issue","identity":identity["identity"],"hours":1}}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let issued: Value = response.json().await.unwrap();
    let token = issued["token"].as_str().unwrap();
    let encoded = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        format!("crab:{token}"),
    );
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("Basic {encoded}").parse().unwrap(),
    );
    let auth = h.server.auth.as_ref().unwrap();
    let verified = auth.git_principal(&h.server, &headers, true).await.unwrap();
    let owner = repository["owner"].as_str().unwrap();
    let repo = h
        .server
        .repositories
        .get(&(owner.into(), "checkout".into()))
        .unwrap();
    let admitted = crate::app::membership(&h.server, &verified, &repo)
        .await
        .unwrap()
        .principal;
    assert!(admitted.can_read(repo.id));
    assert!(!admitted.can_write(repo.id));
    h.server.cells().unwrap().close_admission();
    let error = match auth.git_principal(&h.server, &headers, true).await {
        Err(error) => error,
        Ok(_) => panic!("closed native admission became a credential decision"),
    };
    assert!(
        matches!(error,AuthError::Authority(ref source) if matches!(source.as_ref(),crate::app::Error::Cell(crate::cells::Error::Unavailable)))
    );
    assert!(matches!(
        crate::app::membership(&h.server, &admitted, &repo).await,
        Err(crate::app::Error::Cell(crate::cells::Error::Unavailable))
    ));
    let response = h
        .http
        .get(format!(
            "{}/git/{owner}/checkout.git/info/refs?service=git-upload-pack",
            h.origin
        ))
        .header("Git-Protocol", "version=2")
        .basic_auth("crab", Some(token))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(response.headers().get(header::WWW_AUTHENTICATE).is_none());
    let body: Value = response.json().await.unwrap();
    assert_eq!(
        body,
        json!({"error":{"code":"membership_unavailable","message":"Repository permissions are temporarily unavailable."}})
    );
    assert!(!body.to_string().contains(token));
    h.close().await;
}
