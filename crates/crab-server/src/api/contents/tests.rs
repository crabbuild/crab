use super::*;

#[test]
fn multibyte_content_paths_return_bad_request() {
    for path_hex in ["€0", "0é0", "🦀"] {
        let input = ChangeInput::Create(CreateInput {
            request_id: uuid::Uuid::new_v4(),
            branch: "refs/heads/main".to_owned(),
            expected_head: "a".repeat(40),
            new_branch: None,
            path_hex: path_hex.to_owned(),
            content: "content".to_owned(),
            message: "Create file".to_owned(),
        });
        let Err(error) = validate_input(&input) else {
            panic!("non-ASCII hex path was accepted");
        };
        assert_eq!(error.into_response().status(), StatusCode::BAD_REQUEST);
    }
}

#[test]
fn multibyte_upload_paths_return_bad_request() {
    let files = [UploadFileInput {
        path_hex: "€0".to_owned(),
        content_base64: "YQ==".to_owned(),
    }];
    let Err(error) = validate_upload(&files) else {
        panic!("non-ASCII upload path was accepted");
    };
    assert_eq!(error.into_response().status(), StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread")]
async fn original_file_commands_recover_after_tips_advance_and_paths_disappear() {
    use crate::tests::{git, http::Harness};
    use reqwest::Method;
    use serde_json::{Value, json};
    let h = Harness::new(false).await;
    let cookie = h.login().await;
    let issued: Value = h
        .write(
            Method::POST,
            "/api/git-token",
            &cookie,
            json!({"owner":"team","repository":"private","access":"write"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    git::success(
        directory.path(),
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    std::fs::write(directory.path().join("existing.txt"), "old\n").unwrap();
    git::success(directory.path(), &["add", "."]).await;
    git::success(directory.path(), &["commit", "-m", "Seed file recovery"]).await;
    let mut head = git::success(directory.path(), &["rev-parse", "HEAD"]).await;
    let remote = format!("{}/git/team/private.git", h.origin);
    assert!(
        git::with_http_token(
            directory.path(),
            issued["token"].as_str().unwrap(),
            &["push", &remote, "HEAD:refs/heads/main"]
        )
        .await
    );
    let root = "/api/repos/team/private";
    let existing = "6578697374696e672e747874";
    let mut blob = object_id(Kind::Blob, b"old\n").unwrap().to_string();
    for (index, method) in [Method::POST, Method::PATCH, Method::DELETE, Method::POST]
        .into_iter()
        .enumerate()
    {
        let mut body = json!({"request_id":uuid::Uuid::new_v4(), "branch":"refs/heads/main", "expected_head":head, "message":"Original file command"});
        if index == 3 {
            body["files"] = json!([
                {"path_hex":"75706c6f61642e747874","content_base64":"YQ=="},
                {"path_hex":"62696e6172792e62696e","content_base64":"AAECAw=="}
            ]);
        } else {
            body["path_hex"] = json!(if index == 0 {
                "637265617465642e747874"
            } else {
                existing
            });
            if index > 0 {
                body["expected_blob"] = json!(blob);
            }
            if index < 2 {
                body["content"] = json!("new\n");
            }
        }
        let path = format!("{root}/{}", if index == 3 { "uploads" } else { "contents" });
        let response = h.write(method.clone(), &path, &cookie, body.clone()).await;
        assert!(
            response.status().is_success(),
            "{index}: {}",
            response.text().await.unwrap()
        );
        let original: Value = response.json().await.unwrap();
        assert_eq!(original["request_id"], body["request_id"]);
        assert_eq!(
            original["repository_id"],
            h.server
                .repositories
                .get(&("team".into(), "private".into()))
                .unwrap()
                .id
                .to_string()
        );
        if index == 1 {
            blob = object_id(Kind::Blob, b"new\n").unwrap().to_string();
        }
        let advance: Value = h.write(Method::POST, &format!("{root}/contents"), &cookie, json!({
            "request_id":uuid::Uuid::new_v4(),"branch":"refs/heads/main","expected_head":original["commit"],
            "path_hex": format!("616476616e63652d3{index}2e747874"),"content":"Later command\n","message":"Advance after original",
        })).await.error_for_status().unwrap().json().await.unwrap();
        head = advance["commit"].as_str().unwrap().into();
        let replay: Value = h
            .write(method.clone(), &path, &cookie, body.clone())
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(replay, original);
        body["message"] = json!("Changed original command");
        assert_eq!(
            h.write(method, &path, &cookie, body).await.status(),
            StatusCode::CONFLICT
        );
    }
    let proposal = json!({"request_id":uuid::Uuid::new_v4(),"branch":"refs/heads/main","expected_head":head,
        "new_branch":"recover-deleted-proposal","path_hex":"70726f706f73616c2e747874","content":"proposal\n","message":"Original proposal"});
    let path = format!("{root}/contents");
    let original: Value = h
        .write(Method::POST, &path, &cookie, proposal.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    h.write(
        Method::DELETE,
        &format!("{root}/branches"),
        &cookie,
        json!({"name":"recover-deleted-proposal","expected_oid":original["commit"]}),
    )
    .await
    .error_for_status()
    .unwrap();
    let recovered: Value = h
        .write(Method::POST, &path, &cookie, proposal)
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(recovered, original);
    let repository = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let refs = repository
        .open_current(&h.server, h.server.options, &h.server.cancellation)
        .await
        .unwrap();
    assert!(
        !refs
            .refs()
            .entries
            .iter()
            .any(|r| r.name == "refs/heads/recover-deleted-proposal")
    );
    h.close().await;
}

#[test]
fn old_tabs_without_command_identity_are_rejected_actionably() {
    let body = serde_json::json!({"branch":"refs/heads/main","expected_head":"1".repeat(40),"path_hex":"61","content":"a","message":"Create"});
    assert!(serde_json::from_value::<CreateInput>(body).is_err());
}
