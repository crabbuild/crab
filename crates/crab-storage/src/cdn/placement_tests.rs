use super::*;
use reqwest::header::HeaderMap;

#[test]
fn s3_native_proof_signs_expected_owner_and_requires_authenticated_region() {
    let credential = object_store::aws::AwsCredential {
        key_id: "fixture".into(),
        secret_key: "fixture-key".into(),
        token: Some("fixture-token".into()),
    };
    let request = signed_head(
        "https://s3.us-west-2.amazonaws.com/fixture",
        "us-west-2",
        "123456789012",
        &credential,
    )
    .unwrap();
    assert_eq!(request.method(), "HEAD");
    assert_eq!(
        request.headers()["x-amz-expected-bucket-owner"],
        "123456789012"
    );
    let authorization = request.headers()["authorization"].to_str().unwrap();
    assert!(authorization.contains("/us-west-2/s3/aws4_request"));
    assert!(authorization.contains("x-amz-expected-bucket-owner"));

    let mut headers = HeaderMap::new();
    headers.insert("x-amz-bucket-region", "us-west-2".parse().unwrap());
    assert!(verify_s3_response(StatusCode::OK, &headers, "us-west-2").is_ok());
    assert!(verify_s3_response(StatusCode::FORBIDDEN, &headers, "us-west-2").is_err());
    assert!(verify_s3_response(StatusCode::OK, &headers, "us-east-1").is_err());
}

#[test]
fn gcs_native_proof_matches_bucket_project_and_location() {
    let expected: Placement =
        serde_json::from_str(r#"{"resource":"projects/1234/buckets/fixture","location":"US"}"#)
            .unwrap();
    for (document, accepted) in [
        (
            r#"{"name":"fixture","projectNumber":"1234","location":"US"}"#,
            true,
        ),
        (
            r#"{"name":"other","projectNumber":"1234","location":"US"}"#,
            false,
        ),
        (
            r#"{"name":"fixture","projectNumber":"5678","location":"US"}"#,
            false,
        ),
        (
            r#"{"name":"fixture","projectNumber":"1234","location":"EU"}"#,
            false,
        ),
        (r#"{"name":"fixture","location":"US"}"#, false),
    ] {
        assert_eq!(
            verify_gcs_bucket(document.as_bytes(), "fixture", &expected).is_ok(),
            accepted
        );
    }
}

#[test]
fn azure_native_proof_binds_arm_ids_primary_location_and_blob_endpoint() {
    let account_id = "/subscriptions/11111111-2222-3333-4444-555555555555/resourcegroups/fixture/providers/microsoft.storage/storageaccounts/fixtureacct";
    let expected = Placement {
        resource: format!("{account_id}/blobservices/default/containers/repo"),
        location: "westus2".into(),
    };
    let address = "https://fixtureacct.blob.core.windows.net/repo";
    let account = serde_json::json!({
        "id": account_id.to_ascii_uppercase(),
        "properties": {
            "primaryLocation": "westus2",
            "primaryEndpoints": {"blob": "https://fixtureacct.blob.core.windows.net/"}
        }
    });
    let container = serde_json::json!({"id": expected.resource.to_ascii_uppercase()});
    let verify = |account: &serde_json::Value, container: &serde_json::Value| {
        verify_azure_resources(
            &serde_json::to_vec(account).unwrap(),
            &serde_json::to_vec(container).unwrap(),
            address,
            &expected,
        )
    };
    assert!(verify(&account, &container).is_ok());

    for (path, value) in [
        (
            "/id",
            account_id.replace("resourcegroups/fixture", "resourcegroups/other"),
        ),
        ("/properties/primaryLocation", "eastus".into()),
        (
            "/properties/primaryEndpoints/blob",
            "https://otheracct.blob.core.windows.net/".into(),
        ),
    ] {
        let mut wrong = account.clone();
        *wrong.pointer_mut(path).unwrap() = value.into();
        assert!(verify(&wrong, &container).is_err(), "{path}");
    }
    let sibling =
        serde_json::json!({"id": format!("{account_id}/blobservices/default/containers/sibling")});
    assert!(verify(&account, &sibling).is_err());
}

#[tokio::test]
async fn azure_placement_requires_the_injected_management_identity() {
    struct Denied;

    #[async_trait::async_trait]
    impl AzureManagementAuthorization for Denied {
        async fn authorization(&self) -> Result<header::HeaderValue> {
            Err(StorageError::AuthFailed {
                path: "fixture ARM authorization denied".into(),
            })
        }
    }

    let origin = NativeCdnOrigin {
        address: "https://fixtureacct.blob.core.windows.net/repo".into(),
        authority: NativeAuthority::Azure,
    };
    let placement = Placement {
        resource: "/subscriptions/11111111-2222-3333-4444-555555555555/resourcegroups/fixture/providers/microsoft.storage/storageaccounts/fixtureacct/blobservices/default/containers/repo".into(),
        location: "westus2".into(),
    };
    let deadline = Duration::from_secs(1);
    assert!(matches!(
        origin.verify(&placement, deadline, None).await,
        Err(StorageError::Forbidden { .. })
    ));
    assert!(
        matches!(origin.verify(&placement, deadline, Some(&Denied)).await,
                     Err(StorageError::AuthFailed { path }) if path == "fixture ARM authorization denied")
    );
}
