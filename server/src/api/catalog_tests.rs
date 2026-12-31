use super::*;
use crate::tests::{git, http::Harness};
use reqwest::Method;
use serde_json::Value;

#[tokio::test]
async fn browser_creation_recovers_a_reserved_name_and_accepts_the_first_git_push() {
    crate::tests::server::init_test_tracing();
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let h = Harness::new_with_store_and_prefix(false, false, store, "repository-onboarding").await;
    h.initialize_directory().await;
    let catalog = h.server.catalog().unwrap();
    let existing = h.server.repositories.values()[0].id;
    catalog.mark_cell_ready(existing).await.unwrap();
    let alice = h.login().await;
    let route = "/api/repos/creation";
    let destination = h.json(route, &alice).await;
    let owner = destination["owner"].as_str().unwrap();
    let request_id = Uuid::now_v7();
    let request = json!({"request_id":request_id,"name":"first-repo","description":"Start here"});
    let without_csrf = h
        .http
        .post(format!("{}{route}", h.origin))
        .header(reqwest::header::COOKIE, &alice)
        .json(&request)
        .send()
        .await
        .unwrap();
    assert_eq!(without_csrf.status(), StatusCode::FORBIDDEN);
    let actor = MembershipActor {
        issuer: h.server.auth.as_ref().unwrap().issuer().into(),
        subject: "alice-id".into(),
    };
    let pending = catalog
        .reserve_browser_repository(
            BrowserNamespace::ManagedPersonal {
                owner: owner.into(),
                actor: actor.clone(),
            },
            BrowserCreation {
                request_id,
                name: "first-repo".into(),
                description: "Start here".into(),
                visibility: Visibility::Private,
                properties: Default::default(),
                add_readme: false,
                gitignore_template: None,
                license_template: None,
            },
            actor,
            vec![RepositoryMember {
                subject: "alice-id".into(),
                name: "Alice".into(),
                access: RepositoryAccess::Admin,
            }],
            false,
        )
        .await
        .unwrap();
    assert_eq!(
        pending.application,
        RepositoryApplicationState::EmptyCellPending
    );
    let created: Value = h
        .write(Method::POST, route, &alice, request.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        created,
        json!({"id":pending.id,"owner":owner,"name":"first-repo"})
    );
    h.write(
        Method::PUT,
        &format!("/api/repositories/{}/description", pending.id),
        &alice,
        json!({"version":0,"description":"An edited description"}),
    )
    .await
    .error_for_status()
    .unwrap();
    let recovered: Value = h
        .write(Method::POST, route, &alice, request.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(recovered, created);
    for collision in [
        json!({"request_id":Uuid::now_v7(),"name":"FIRST-REPO","description":""}),
        json!({"request_id":request_id,"name":"different","description":"Start here"}),
    ] {
        assert_eq!(
            h.write(Method::POST, route, &alice, collision)
                .await
                .status(),
            StatusCode::CONFLICT
        );
    }
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    assert_ne!(h.json(route, &bob).await["owner"], owner);
    let lookup = format!("/api/repos?owner={owner}&name=first-repo");
    assert_eq!(h.json(&lookup, &bob).await["repositories"], json!([]));
    assert_eq!(
        h.json(&lookup, &alice).await["repositories"][0]["can_admin"],
        true
    );

    let token: Value = h
        .write(
            Method::POST,
            "/api/git-token",
            &alice,
            json!({"owner":owner,"repository":"first-repo","access":"write"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut url = url::Url::parse(&format!("{}/git/{owner}/first-repo.git", h.origin)).unwrap();
    url.set_username("crab").unwrap();
    let secret = token["token"].as_str().unwrap();
    url.set_password(Some(secret)).unwrap();
    let source = tempfile::tempdir().unwrap();
    let path = source.path();
    git::success(
        path,
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    std::fs::write(path.join("README.md"), "# First repository\n").unwrap();
    git::success(path, &["add", "README.md"]).await;
    git::success(path, &["commit", "-m", "Initial commit"]).await;
    let pushed = git::git(path, &["push", url.as_str(), "main"]).await;
    assert!(
        pushed.status.success(),
        "{}",
        String::from_utf8_lossy(&pushed.stderr).replace(secret, "[redacted]")
    );
    let browse = format!("/api/repos/{owner}/first-repo/tree?rev=refs%2Fheads%2Fmain");
    let tree = h.json(&browse, &alice).await;
    assert!(
        tree["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["path"] == "README.md")
    );
    h.close().await;
}

#[tokio::test]
async fn enrolled_user_creates_personal_repository_under_username_and_keeps_ownership_after_rename()
{
    let h = Harness::new(false).await;
    h.initialize_directory().await;
    let catalog = h.server.catalog().unwrap();
    let existing = h.server.repositories.values()[0].id;
    catalog.mark_cell_ready(existing).await.unwrap();
    let alice = h.login().await;

    let profile: Value = h
        .write(
            Method::POST,
            "/api/profile",
            &alice,
            json!({"request_id": Uuid::now_v7(), "handle": "forhappy", "name": "Forhappy"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();

    let destination = h.json("/api/repos/creation", &alice).await;
    assert_eq!(destination["owner"], "forhappy");

    let created: Value = h
        .write(
            Method::POST,
            "/api/repos/creation",
            &alice,
            json!({"request_id": Uuid::now_v7(), "name": "demo", "description": "Hello"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created["owner"], "forhappy");
    assert_eq!(created["name"], "demo");

    let detail = h.json("/api/repos?owner=forhappy&name=demo", &alice).await;
    assert_eq!(detail["repositories"][0]["owner"], "forhappy");
    assert_eq!(detail["repositories"][0]["can_configure_visibility"], true);

    let personal = h.json("/api/repos/personal", &alice).await;
    assert_eq!(personal["repositories"][0]["owner"], "forhappy");
    assert_eq!(personal["repositories"][0]["name"], "demo");

    // Renaming handle preserves personal ownership and prevents another user
    // who later claims the old handle from seeing or taking over the repo.
    h.write(
        Method::PATCH,
        "/api/profile",
        &alice,
        json!({"version": profile["version"], "handle": "forhappy-next", "name": "Forhappy"}),
    )
    .await
    .error_for_status()
    .unwrap();

    assert_eq!(
        h.json("/api/repos/creation", &alice).await["owner"],
        "forhappy-next"
    );
    assert_eq!(
        h.json("/api/repos/personal", &alice).await["repositories"][0]["name"],
        "demo"
    );

    // The former username still addresses Alice's repository, so another
    // account cannot claim it. Route names never become usernames.
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    for (handle, status) in [
        ("forhappy", StatusCode::CONFLICT),
        ("api", StatusCode::BAD_REQUEST),
    ] {
        let claimed = h
            .write(
                Method::POST,
                "/api/profile",
                &bob,
                json!({"request_id": Uuid::now_v7(), "handle": handle, "name": "Bob"}),
            )
            .await;
        assert_eq!(claimed.status(), status, "{handle}");
    }
    assert_eq!(
        h.json("/api/repos/personal", &bob).await["repositories"],
        json!([])
    );
    h.close().await;
}

#[tokio::test]
async fn browser_creation_initializes_readme_gitignore_and_license_commit() {
    crate::tests::server::init_test_tracing();
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let h = Harness::new_with_store_and_prefix(false, false, store, "browser-init").await;
    h.initialize_directory().await;
    let catalog = h.server.catalog().unwrap();
    let existing = h.server.repositories.values()[0].id;
    catalog.mark_cell_ready(existing).await.unwrap();
    let alice = h.login().await;

    h.write(
        Method::POST,
        "/api/profile",
        &alice,
        json!({"request_id": Uuid::now_v7(), "handle": "forhappy", "name": "Alice"}),
    )
    .await
    .error_for_status()
    .unwrap();

    for invalid in [
        json!({"request_id": Uuid::now_v7(), "name": "bad-ignore", "description": "", "gitignore_template": "UnknownLang"}),
        json!({"request_id": Uuid::now_v7(), "name": "bad-license", "description": "", "license_template": "Fake-License"}),
    ] {
        let response = h
            .write(Method::POST, "/api/repos/creation", &alice, invalid)
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    let request_id = Uuid::now_v7();
    let payload = json!({
        "request_id": request_id,
        "name": "starter-kit",
        "description": "Initial template showcase",
        "visibility": "private",
        "add_readme": true,
        "gitignore_template": "Rust",
        "license_template": "MIT"
    });
    let created: Value = h
        .write(Method::POST, "/api/repos/creation", &alice, payload.clone())
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created["owner"], "forhappy");
    assert_eq!(created["name"], "starter-kit");

    let tree = h
        .json(
            "/api/repos/forhappy/starter-kit/tree?rev=refs%2Fheads%2Fmain",
            &alice,
        )
        .await;
    let paths: Vec<&str> = tree["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, vec![".gitignore", "LICENSE", "README.md"]);
    let initial_commit = tree["commit"].as_str().unwrap().to_owned();

    let read_blob = |file_name: &str| {
        let path_hex: String = file_name
            .as_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let url = format!(
            "{}/api/repos/forhappy/starter-kit/blob?rev=refs%2Fheads%2Fmain&path_hex={path_hex}",
            h.origin
        );
        let client = h.http.clone();
        let cookie = alice.clone();
        async move {
            client
                .get(url)
                .header(reqwest::header::COOKIE, cookie)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .text()
                .await
                .unwrap()
        }
    };

    let readme = read_blob("README.md").await;
    assert_eq!(readme, "# starter-kit\n\nInitial template showcase\n");

    let gitignore = read_blob(".gitignore").await;
    assert!(gitignore.contains("/target/"));

    let license_text = read_blob("LICENSE").await;
    assert!(license_text.contains("MIT License"));
    assert!(license_text.contains("Alice"));

    let detail = h
        .json("/api/repos?owner=forhappy&name=starter-kit", &alice)
        .await;
    assert_eq!(detail["repositories"][0]["license"], "MIT");

    let replay = h
        .write(Method::POST, "/api/repos/creation", &alice, payload)
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(replay["id"], created["id"]);
    let replay_tree = h
        .json(
            "/api/repos/forhappy/starter-kit/tree?rev=refs%2Fheads%2Fmain",
            &alice,
        )
        .await;
    assert_eq!(replay_tree["commit"], initial_commit);

    h.close().await;
}
