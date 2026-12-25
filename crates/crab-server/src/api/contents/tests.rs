use super::*;
use crate::repository::Repository;
use std::collections::BTreeSet;

const EDIT_REF: &str = "refs/heads/file-recovery";

async fn plan_locations(repo: &Repository) -> BTreeSet<object_store::path::Path> {
    repo.store
        .list_prefix(&repo.layout.repo_path("v2/plans"))
        .await
        .unwrap()
        .into_iter()
        .map(|object| object.location)
        .collect()
}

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
        content_base64: Some("YQ==".to_owned()),
        lfs: None,
        content: None,
        expected_blob: None,
    }];
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let Err(error) = validate_upload(&files, &store) else {
        panic!("non-ASCII upload path was accepted");
    };
    assert_eq!(error.into_response().status(), StatusCode::BAD_REQUEST);
}

#[test]
fn one_thousand_files_fit_a_single_upload_and_one_more_is_rejected() {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let mut files: Vec<_> = (0..=1_000)
        .map(|index| UploadFileInput {
            path_hex: format!("a/{index}")
                .bytes()
                .map(|b| format!("{b:02x}"))
                .collect(),
            content_base64: None,
            lfs: None,
            content: Some(index.to_string()),
            expected_blob: None,
        })
        .collect();
    assert!(validate_upload(&files, &store).is_err());
    files.pop();
    assert_eq!(validate_upload(&files, &store).unwrap().edits.len(), 1_000);
}

#[test]
fn browser_lfs_declarations_follow_the_repository_object_limit() {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let limit =
        crab_storage::multipart::upload_limits(store.bucket_identity().cloud).max_object_size;
    for (size, accepted) in [
        (0, false),
        (5 * 1024_u64.pow(3), true),
        (limit, true),
        (limit + 1, false),
    ] {
        let input = LfsInput {
            sha256: "a".repeat(64),
            size,
        };
        assert_eq!(input.pointer(&store).is_ok(), accepted, "size {size}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn mixed_file_edits_publish_together_and_replay_the_same_commit() {
    use crate::tests::http::Harness;
    use reqwest::Method;
    use serde_json::{Value, json};
    let h = Harness::new(false).await;
    let (cookie, head, _directory) = seed_files(&h).await;
    let path = "/api/repos/team/private/uploads";
    let existing = "6578697374696e672e747874";
    let module = "776f726b62656e63682f707974686f6e2f616e616c797369732e7079";
    let blob = object_id(Kind::Blob, b"old\n").unwrap().to_string();
    let mut request = json!({
        "request_id": uuid::Uuid::new_v4(),
        "branch": EDIT_REF,
        "expected_head": head,
        "message": "Commit Python project",
        "files": [
            {"path_hex": module, "content": "print(1)\n"},
            {"path_hex": existing, "expected_blob": "1".repeat(40)}
        ]
    });
    assert_eq!(
        h.write(Method::POST, path, &cookie, request.clone())
            .await
            .status(),
        StatusCode::CONFLICT
    );
    request["request_id"] = json!(uuid::Uuid::new_v4());
    request["files"][1]["expected_blob"] = json!(blob);
    let saved: Value = h
        .write(Method::POST, path, &cookie, request.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved["paths_hex"], json!([module, existing]));
    let replay: Value = h
        .write(Method::POST, path, &cookie, request)
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay, saved);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn original_file_commands_recover_after_tips_advance_and_paths_disappear() {
    use crate::tests::http::Harness;
    use reqwest::Method;
    use serde_json::{Value, json};
    let h = Harness::new(false).await;
    let (cookie, mut head, _directory) = seed_files(&h).await;
    let root = "/api/repos/team/private";
    let existing = "6578697374696e672e747874";
    let mut blob = object_id(Kind::Blob, b"old\n").unwrap().to_string();
    for (index, method) in [Method::POST, Method::PATCH, Method::DELETE, Method::POST]
        .into_iter()
        .enumerate()
    {
        let mut body = json!({"request_id":uuid::Uuid::new_v4(), "branch":EDIT_REF, "expected_head":head, "message":"Original file command"});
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
            "request_id":uuid::Uuid::new_v4(),"branch":EDIT_REF,"expected_head":original["commit"],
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
    let proposal = json!({"request_id":uuid::Uuid::new_v4(),"branch":EDIT_REF,"expected_head":head,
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

async fn seed_files(h: &crate::tests::http::Harness) -> (String, String, tempfile::TempDir) {
    use crate::tests::git;
    use reqwest::Method;
    use serde_json::{Value, json};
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
    std::fs::write(
        directory.path().join(".gitattributes"),
        "*.native filter=crab\n",
    )
    .unwrap();
    git::success(directory.path(), &["add", "."]).await;
    git::success(directory.path(), &["commit", "-m", "Seed file recovery"]).await;
    let head = git::success(directory.path(), &["rev-parse", "HEAD"]).await;
    let remote = format!("{}/git/team/private.git", h.origin);
    let edit = format!("HEAD:{EDIT_REF}");
    assert!(
        git::with_http_token(
            directory.path(),
            issued["token"].as_str().unwrap(),
            &["push", &remote, "HEAD:refs/heads/main", &edit]
        )
        .await
    );
    // Tests that disturb the bucket next must not hit the write that this push left.
    let repo = &h.server.repositories.values()[0];
    repo.push_log.flushed().await;
    (cookie, head, directory)
}

#[tokio::test(flavor = "multi_thread")]
async fn original_receipt_repairs_a_missing_terminal_and_unreadable_proof_never_rejects() {
    use crate::tests::http::Harness;
    use reqwest::Method;
    use serde_json::{Value, json};
    let (store, fail_receipt) = crate::git::receive::fault_plan_receipt();
    let h = Harness::new_with_store(false, false, store).await;
    let (cookie, head, _directory) = seed_files(&h).await;
    let repo = &h.server.repositories.values()[0];
    let before = plan_locations(repo).await;
    let body = json!({"request_id":uuid::Uuid::new_v4(),"branch":EDIT_REF,"expected_head":head,"path_hex":"726563656970742e747874","content":"Committed once\n","message":"Original receipt"});
    let path = "/api/repos/team/private/contents";
    fail_receipt(true);
    let first = h.write(Method::POST, path, &cookie, body.clone()).await;
    assert!(first.status().is_success() || first.status().is_server_error());
    assert!(!first.headers().contains_key("x-crab-write-outcome"));
    let published = repo.ref_oid(EDIT_REF).await.unwrap().unwrap();
    assert_ne!(published, head);
    let unreadable = h.write(Method::POST, path, &cookie, body.clone()).await;
    assert!(unreadable.status().is_server_error());
    assert!(!unreadable.headers().contains_key("x-crab-write-outcome"));
    fail_receipt(false);
    let original: Value = h
        .write(Method::POST, path, &cookie, body.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(original["commit"], published);
    let plans = plan_locations(repo).await;
    let terminals = plans
        .difference(&before)
        .filter(|path| path.as_ref().ends_with("/terminal.json"))
        .collect::<Vec<_>>();
    // Reconstruct the browser command's terminal from the canonical marker.
    assert_eq!(terminals.len(), 1);
    let terminal = terminals[0];
    let bytes = repo
        .store
        .get_with_etag_bounded(terminal, 64 * 1024)
        .await
        .unwrap()
        .0;
    repo.store.delete(terminal).await.unwrap();
    let replay: Value = h
        .write(Method::POST, path, &cookie, body)
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay, original);
    assert_eq!(
        repo.store
            .get_with_etag_bounded(terminal, 64 * 1024)
            .await
            .unwrap()
            .0,
        bytes
    );
    assert_eq!(
        repo.ref_oid(EDIT_REF).await.unwrap().as_deref(),
        original["commit"].as_str()
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ordinary_pointer_text_is_literal_but_managed_attribute_intent_is_refused() {
    use crate::tests::http::Harness;
    use reqwest::Method;
    use serde_json::{Value, json};
    let h = Harness::new(false).await;
    let (cookie, head, _directory) = seed_files(&h).await;
    let wire = format!(
        "version https://crab.build/spec/v1\nfile-hash {}\nsize 4096\n",
        "07".repeat(32)
    );
    let crab_git::PointerKind::Crab(pointer) = crab_git::classify(wire.as_bytes()) else {
        panic!("fixture is not a canonical Crab pointer");
    };
    let pointer = String::from_utf8(pointer.serialize()).unwrap();
    let path = "/api/repos/team/private/contents";
    let body = json!({"request_id":uuid::Uuid::new_v4(),"branch":EDIT_REF,"expected_head":head,"path_hex":"7265706f72742e747874","content":pointer,"message":"Store ordinary pointer text"});
    let published: Value = h
        .write(Method::POST, path, &cookie, body)
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let preview = h
        .http
        .get(format!(
            "{}/api/repos/team/private/file-preview?rev={}&path_hex=7265706f72742e747874",
            h.origin,
            published["commit"].as_str().unwrap()
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(
        preview.headers()[reqwest::header::CACHE_CONTROL],
        "private, no-cache"
    );
    let preview: Value = preview.json().await.unwrap();
    assert_eq!(preview["preview"]["text"], pointer);
    let refused = h.write(Method::POST,path,&cookie,json!({"request_id":uuid::Uuid::new_v4(),"branch":EDIT_REF,"expected_head":published["commit"],"path_hex":"646174612e6e6174697665","content":pointer,"message":"Cannot claim native authority from ordinary text"})).await;
    assert!(!refused.status().is_success());
    let repo = &h.server.repositories.values()[0];
    assert_eq!(
        repo.ref_oid(EDIT_REF).await.unwrap().as_deref(),
        published["commit"].as_str()
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn attempted_file_plan_without_commit_completes_after_storage_recovers() {
    use crate::tests::http::Harness;
    use reqwest::Method;
    use serde_json::json;
    let (store, reject_commit) = crate::git::receive::reject_plan_commit();
    let h = Harness::new_with_store(false, false, store).await;
    let (cookie, head, _directory) = seed_files(&h).await;
    let repo = &h.server.repositories.values()[0];
    let before = plan_locations(repo).await;
    let body = json!({"request_id":uuid::Uuid::new_v4(),"branch":EDIT_REF,"expected_head":head,"path_hex":"756e6365727461696e2e747874","content":"Never ACK\n","message":"Uncertain original"});
    reject_commit(true);
    let path = "/api/repos/team/private/contents";
    let first = h.write(Method::POST, path, &cookie, body.clone()).await;
    assert!(!first.status().is_success());
    assert!(!first.headers().contains_key("x-crab-write-outcome"));
    reject_commit(false);
    let plans = plan_locations(repo).await;
    assert_eq!(
        plans
            .difference(&before)
            .filter(|path| path.as_ref().ends_with("/intent.json"))
            .count(),
        1
    );
    assert!(
        !plans
            .difference(&before)
            .any(|path| path.as_ref().ends_with("/terminal.json"))
    );
    // The Repository Cell decided to commit the first attempt. The retry installs that
    // decision and must not plan a second commit.
    let retry = h.write(Method::POST, path, &cookie, body).await;
    assert_eq!(retry.status(), StatusCode::CREATED);
    let published: serde_json::Value = retry.json().await.unwrap();
    let tip = repo.ref_oid(EDIT_REF).await.unwrap();
    assert_ne!(tip.as_deref(), Some(head.as_str()));
    assert_eq!(tip.as_deref(), published["commit"].as_str());
    let intents = |plans: &std::collections::BTreeSet<object_store::path::Path>| {
        let plans = plans.iter();
        plans
            .filter(|path| path.as_ref().ends_with("/intent.json"))
            .count()
    };
    assert_eq!(intents(&plan_locations(repo).await), intents(&plans));
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn browser_lfs_upload_and_nested_files_publish_once_with_tracking() {
    use crate::tests::http::Harness;
    use reqwest::{Method, header};
    use serde_json::Value;
    use sha2::{Digest, Sha256};

    let h = Harness::new(false).await;
    let (cookie, head, _directory) = seed_files(&h).await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let root = "/api/repos/team/private";
    let upload = format!("{root}/uploads");
    let bytes = vec![0x9d; MAX_UPLOAD_BYTES + 1];
    let sha = format!("{:x}", Sha256::digest(&bytes));
    let session = h.json("/api/session", &cookie).await;
    let put = |oid: &str| {
        h.http
            .put(format!(
                "{}{upload}/lfs?sha256={oid}&size={}",
                h.origin,
                bytes.len()
            ))
            .header(header::ORIGIN, &h.origin)
            .header(header::COOKIE, &cookie)
            .header("x-csrf-token", session["csrf"].as_str().unwrap())
            .header("x-crab-repository-id", repo.id.to_string())
            .body(bytes.clone())
    };
    assert!(
        !put(&"0".repeat(64))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    put(&sha).send().await.unwrap().error_for_status().unwrap();
    assert_eq!(
        repo.ref_oid(EDIT_REF).await.unwrap().as_deref(),
        Some(head.as_str())
    );
    let hex = |path: &str| path.bytes().map(|b| format!("{b:02x}")).collect::<String>();
    let large = hex("data/raw/model [1].bin");
    let small = hex("data/notes/model [1].bin");
    let attributes = hex("data/raw/.gitattributes");
    let lfs = json!({"sha256":sha,"size":bytes.len()});
    let body = json!({
        "request_id": uuid::Uuid::new_v4(), "branch": EDIT_REF, "expected_head": head,
        "message": "Upload a folder", "files": [
            {"path_hex":large,"lfs":lfs},
            {"path_hex":small,"content":"notes"},
            {"path_hex":hex("data/raw/second.bin"),"lfs":lfs},
            {"path_hex":attributes,"content":"*.txt text"},
            {"path_hex":hex("top.bin"),"lfs":lfs}
        ]
    });
    let response = h.write(Method::POST, &upload, &cookie, body.clone()).await;
    assert_eq!(
        response.status(),
        StatusCode::CREATED,
        "{}",
        response.text().await.unwrap()
    );
    let saved: Value = response.json().await.unwrap();
    let commit = saved["commit"].as_str().unwrap();
    let get = |action: &str, path: &str| {
        h.http
            .get(format!(
                "{}{root}/{action}?rev={commit}&path_hex={path}",
                h.origin
            ))
            .header(header::COOKIE, &cookie)
    };
    let downloaded = get("lfs-content", &large)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(downloaded.bytes().await.unwrap().as_ref() == bytes);
    for (path, text) in [
        (small, "notes".to_owned()),
        (
            attributes,
            format!(
                "*.txt text\n{}\n{}\n",
                crab_s3_gateway::protocol::lfs_attributes_line(b"model [1].bin"),
                crab_s3_gateway::protocol::lfs_attributes_line(b"second.bin")
            ),
        ),
        (
            hex(".gitattributes"),
            "*.native filter=crab\n\"/top.bin\" filter=lfs diff=lfs merge=lfs -text\n".to_owned(),
        ),
    ] {
        let preview: Value = get("file-preview", &path)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(preview["preview"]["text"], text);
    }
    let replay: Value = h
        .write(Method::POST, &upload, &cookie, body.clone())
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(replay, saved);
    let mut changed = body;
    changed["files"][0]["lfs"]["size"] = json!(bytes.len() + 1);
    assert_eq!(
        h.write(Method::POST, &upload, &cookie, changed)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires agent-browser and the built embedded UI"]
async fn browser_commits_a_folder_and_downloads_its_large_file() {
    use crate::tests::http::{Harness, browser::Browser};
    let h = Harness::new(false).await;
    use std::{
        io::{Seek, SeekFrom, Write},
        time::Duration,
    };
    const SIZE: u64 = 512 * 1024 * 1024 + 17;
    const BUDGET: Duration = Duration::from_secs(600);
    let (cookie, head, workspace) = seed_files(&h).await;
    let folder = workspace.path().join("dataset");
    let downloads = workspace.path().join("downloads");
    std::fs::create_dir(&downloads).unwrap();
    std::fs::create_dir_all(folder.join("raw")).unwrap();
    let original = folder.join("raw/sample.bin");
    let mut large = std::fs::File::create(&original).unwrap();
    large.write_all(b"start").unwrap();
    large.seek(SeekFrom::Start(SIZE - 3)).unwrap();
    large.write_all(b"end").unwrap();
    drop(large);
    std::fs::write(folder.join("sample.bin"), b"small").unwrap();
    for index in 0..998 {
        std::fs::write(folder.join(format!("note-{index}.txt")), index.to_string()).unwrap();
    }
    let browser = Browser::new("uploads");
    browser
        .run(&[
            "--download-path",
            downloads.to_str().unwrap(),
            "open",
            &format!("{}/team/private/upload/file-recovery", h.origin),
        ])
        .await;
    browser.sign_in().await;
    browser.run(&["wait", "--text", "Choose folder"]).await;
    browser
        .run(&["upload", "input[webkitdirectory]", folder.to_str().unwrap()])
        .await;
    browser
        .run(&["wait", "--text", "dataset/raw/sample.bin"])
        .await;
    browser.run(&["wait", "--text", "dataset/sample.bin"]).await;
    assert_eq!(
        browser
            .run(&["get", "count", ".upload-file-list li"])
            .await
            .trim(),
        "1000"
    );
    browser
        .run(&["fill", "#commit-message", "Import dataset folder"])
        .await;
    browser
        .run(&["click", ".upload-files button[type=submit]"])
        .await;
    // Upload and origin verification can exceed a single browser command's timeout.
    tokio::time::timeout(BUDGET, async {
        while !browser
            .run(&["get", "url"])
            .await
            .trim()
            .ends_with("/tree/file-recovery")
        {
            let error = browser
                .run(&["get", "count", ".upload-files [role=alert]"])
                .await;
            if error.trim() != "0" {
                panic!(
                    "{}",
                    browser
                        .run(&["get", "text", ".upload-files [role=alert]"])
                        .await
                );
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .unwrap();
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let commit = repo.ref_oid(EDIT_REF).await.unwrap().unwrap();
    let history: serde_json::Value = h
        .http
        .get(format!(
            "{}/api/repos/team/private/commits?rev={commit}&limit=1",
            h.origin
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(history["items"][0]["parents"], json!([head]));
    browser
        .run(&[
            "open",
            &format!(
                "{}/team/private/blob/file-recovery/dataset/raw/sample.bin",
                h.origin
            ),
        ])
        .await;
    let link = "a[aria-label='Download Git LFS file']";
    browser.run(&["wait", link]).await;
    browser.run(&["click", link]).await;
    let saved = downloads.join("sample.bin");
    tokio::time::timeout(BUDGET, async {
        while !std::fs::metadata(&saved).is_ok_and(|meta| meta.len() == SIZE)
            || downloads.join("sample.bin.crdownload").exists()
        {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .unwrap();
    let digest = |path| {
        blake3::Hasher::new()
            .update_reader(std::fs::File::open(path).unwrap())
            .unwrap()
            .finalize()
    };
    assert_eq!(digest(saved), digest(original));
    drop(browser);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_lfs_content_prevents_the_entire_folder_commit() {
    let h = crate::tests::http::Harness::new(false).await;
    let (cookie, head, _directory) = seed_files(&h).await;
    let body = json!({
        "request_id": uuid::Uuid::new_v4(), "branch": EDIT_REF, "expected_head": head,
        "message": "Incomplete upload", "files": [
            {"path_hex":"612f62","content":"ordinary"},
            {"path_hex":"612f63","lfs":{"sha256":"1".repeat(64),"size":1024}}
        ]
    });
    let response = h
        .write(
            reqwest::Method::POST,
            "/api/repos/team/private/uploads",
            &cookie,
            body,
        )
        .await;
    assert_eq!(
        response.status(),
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        response.text().await.unwrap()
    );
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    assert_eq!(repo.ref_oid(EDIT_REF).await.unwrap().unwrap(), head);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn first_browser_commit_requires_unborn_default_branch_and_replays_after_publication() {
    use crate::tests::http::Harness;
    use reqwest::Method;
    use serde_json::{Value, json};
    let h = Harness::new(false).await;
    let cookie = h.login().await;
    let path = "/api/repos/team/private/contents";
    let mut body = json!({
        "request_id": uuid::Uuid::new_v4(),
        "branch": "refs/heads/other",
        "expected_head": "0".repeat(40),
        "path_hex": "524541444d452e6d64",
        "content": "# First commit",
        "message": "Initialize repository",
    });
    assert_eq!(
        h.write(Method::POST, path, &cookie, body.clone())
            .await
            .status(),
        StatusCode::CONFLICT
    );
    body["branch"] = json!("refs/heads/main");
    body["request_id"] = json!(uuid::Uuid::new_v4());
    let saved: Value = h
        .write(Method::POST, path, &cookie, body.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let replay: Value = h
        .write(Method::POST, path, &cookie, body.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved, replay);
    body["request_id"] = json!(uuid::Uuid::new_v4());
    assert_eq!(
        h.write(Method::POST, path, &cookie, body).await.status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        h.json("/api/repos/team/private/refs", &cookie).await["head"]["oid"],
        saved["commit"]
    );
    h.close().await;
}
