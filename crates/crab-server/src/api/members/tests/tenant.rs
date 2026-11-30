use super::*;
use crate::{
    app,
    catalog::{
        AccountActor, BrowserNamespace, GitImportReservation, OrganizationAccess,
        RepositoryApplicationState, visibility::Visibility,
    },
    tests::http::{management::request, organizations::bootstrap},
};
use reqwest::Method;
use uuid::Uuid;

async fn tenant(h: &Harness, organization: Uuid, actor: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    let (status, created) = request(
        &h.server,
        "POST",
        &format!("/internal/tenants/{id}"),
        json!({
            "owner":{"issuer":h.provider.issuer,"subject":"alice-id"}, "name":"Tenant authority",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["administrator"], json!(actor));
    let (status, binding) = request(
        &h.server,
        "POST",
        &format!("/internal/tenants/{id}/organizations/{organization}"),
        json!({"actor":actor}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{binding}");
    id
}

async fn eligible(
    h: &Harness,
    tenant: Uuid,
    administrator: Uuid,
    account: Uuid,
    version: u64,
    active: bool,
) {
    let (status, value) = request(
        &h.server,
        "PUT",
        &format!("/internal/tenants/{tenant}/accounts/{account}"),
        json!({
            "actor":administrator,"expected_version":version,"active":active,"administrator":false,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
}

async fn attach(h: &Harness, owner: &str, name: &str, organization: Uuid) {
    let catalog = h.server.catalog().unwrap();
    let current = catalog.membership(owner, name).await.unwrap();
    catalog
        .set_organization_access(
            owner,
            name,
            current.repository_id,
            current.revision,
            OrganizationAccess {
                id: organization,
                teams: vec![],
            },
            AccountActor::local(),
        )
        .await
        .unwrap();
    h.server
        .install_catalog(catalog.load().await.unwrap().0)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn tenant_revocation_caps_direct_admin_and_old_git_credentials_without_revoking_another_tenant()
 {
    let h = Harness::new(false).await;
    let alice_cookie = h.login().await;
    let (first_org, alice, bob) = bootstrap(&h).await;
    let second_org = Uuid::now_v7();
    let (status, created) = request(
        &h.server, "POST", &format!("/internal/organizations/{second_org}"),
        json!({"owner":{"issuer":h.provider.issuer,"subject":"alice-id"},"handle":"other","name":"Other tenant organization"}),
    ).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let catalog = h.server.catalog().unwrap();
    let original = h.server.repositories.values()[0].clone();
    let mut members = original.config.members.clone();
    members
        .iter_mut()
        .find(|member| member.account == bob)
        .unwrap()
        .access = crate::RepositoryAccess::Admin;
    catalog
        .set_members("team", "private", members.clone(), true)
        .await
        .unwrap();
    catalog.mark_cell_ready(original.id).await.unwrap();
    attach(&h, "team", "private", first_org).await;

    let mut headers = axum::http::HeaderMap::new();
    headers.insert(header::COOKIE, alice_cookie.parse().unwrap());
    let principal = h
        .server
        .auth
        .as_ref()
        .unwrap()
        .principal(&headers)
        .await
        .unwrap();
    let actor: AccountActor = app::catalog_actor(&h.server, &principal).await.unwrap();
    let other_id = Uuid::now_v7();
    let other = catalog
        .reserve_git_import(
            BrowserNamespace::Unmanaged("other".into()),
            GitImportReservation {
                id: other_id,
                name: "private".into(),
                description: String::new(),
                visibility: Visibility::Private,
                forked_from: None,
                mirror: None,
            },
            actor,
            members,
        )
        .await
        .unwrap();
    catalog.initialize_git(&other, "main", true).await.unwrap();
    attach(&h, "other", "private", second_org).await;
    h.server
        .initialize_catalog_repository(other_id, RepositoryApplicationState::GitImportPending)
        .await
        .unwrap();
    h.server
        .install_catalog(catalog.load().await.unwrap().0)
        .await
        .unwrap();
    let first = tenant(&h, first_org, alice).await;
    let second = tenant(&h, second_org, alice).await;
    eligible(&h, second, alice, bob, 0, true).await;
    *h.provider.mode.lock().await = "member".into();
    let cookie = h.login().await;
    let labels = "/api/repos/team/private/labels";
    let response = h
        .http
        .get(format!("{}{labels}", h.origin))
        .header(header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    h.json("/api/repos/other/private/labels", &cookie).await;
    eligible(&h, first, alice, bob, 0, true).await;
    let response = h
        .write(
            Method::POST,
            labels,
            &cookie,
            json!({"request_id":Uuid::now_v7(),"name":"Eligible tenant write","color":"abcdef"}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let token: Value = h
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
    let deploy: Value = h.write(
        Method::POST,
        "/api/repos/team/private/settings/deploy-tokens",
        &cookie,
        json!({"expected_version":0,"edit":{"kind":"create","name":"Tenant checkout","days":1}}),
    ).await.error_for_status().unwrap().json().await.unwrap();
    let automation_path = format!("/api/organizations/{first_org}/automation");
    let identity: Value = h.write(Method::POST, &automation_path, &alice_cookie,
        json!({"expected_version":0,"edit":{"kind":"create","name":"Tenant pipeline","grants":[{"repository":original.id,"access":"write"}]}}))
        .await.error_for_status().unwrap().json().await.unwrap();
    let automation: Value = h.write(Method::POST, &automation_path, &alice_cookie,
        json!({"expected_version":1,"edit":{"kind":"issue","identity":identity["identity"],"hours":1}}))
        .await.error_for_status().unwrap().json().await.unwrap();
    let credentials = [
        token["token"].as_str().unwrap(),
        deploy["token"].as_str().unwrap(),
        automation["token"].as_str().unwrap(),
    ];
    let git_refs = format!(
        "{}/git/team/private.git/info/refs?service=git-upload-pack",
        h.origin
    );
    for secret in credentials {
        assert_eq!(
            h.http
                .get(&git_refs)
                .header("git-protocol", "version=2")
                .basic_auth("crab", Some(secret))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }
    let (status, current) = request(
        &h.server,
        "GET",
        &format!("/internal/tenants/{first}?actor={alice}"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{current}");
    let stop = json!({"actor":alice,"expected_revision":current["revision"],"enabled":false,"reason":"Investigate compromised tenant"});
    let availability_path = format!("/internal/tenants/{first}/availability");
    let (status, stopped) = request(&h.server, "PUT", &availability_path, stop.clone()).await;
    assert_eq!(status, StatusCode::OK, "{stopped}");
    for human in [&cookie, &alice_cookie] {
        assert_eq!(
            h.http
                .get(format!("{}{labels}", h.origin))
                .header(header::COOKIE, human)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    for secret in credentials {
        assert_eq!(
            h.http
                .get(&git_refs)
                .header("git-protocol", "version=2")
                .basic_auth("crab", Some(secret))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    // The stop belongs to this Tenant, not its administrator's shared account.
    let session = h.json("/api/session", &cookie).await;
    let independent = h.http.post(format!("{}/api/repos/other/private/labels", h.origin))
        .header(header::COOKIE, &cookie).header(header::ORIGIN, &h.origin)
        .header("x-csrf-token", session["csrf"].as_str().unwrap())
        .header("x-crab-repository-id", other_id.to_string())
        .json(&json!({"request_id":Uuid::now_v7(),"name":"Write while another tenant stopped","color":"abcdef"}))
        .send().await.unwrap();
    assert_eq!(independent.status(), StatusCode::CREATED);
    assert!(
        h.json("/api/repos/other/private/labels", &cookie).await["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value["name"] == "Write while another tenant stopped")
    );
    let (status, resumed) = request(&h.server, "PUT", &availability_path,
        json!({"actor":alice,"expected_revision":stopped["revision"],"enabled":true,"reason":"Investigation complete"})).await;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    let (status, recovered) = request(&h.server, "PUT", &availability_path, stop).await;
    assert_eq!((status, recovered), (StatusCode::OK, stopped));
    h.json(labels, &cookie).await;
    for secret in credentials {
        assert_eq!(
            h.http
                .get(&git_refs)
                .header("git-protocol", "version=2")
                .basic_auth("crab", Some(secret))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }
    let offer: Value = h
        .write(
            Method::PUT,
            &format!("/api/organizations/{first_org}/invitations/{bob}"),
            &alice_cookie,
            json!({"version":0,"role":"owner"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    h.write(
        Method::POST,
        &format!("/api/organizations/{first_org}/invitation"),
        &cookie,
        json!({"version":offer["version"],"accept":true}),
    )
    .await
    .error_for_status()
    .unwrap();
    let organization_root = format!("/api/organizations/{first_org}");
    let team = Uuid::now_v7();
    let team_command = json!({
        "request_id":team,
        "command":{"kind":"create","name":"Tenant guarded team","description":"","visibility":"secret"},
    });
    h.write(
        Method::POST,
        &format!("{organization_root}/teams/commands"),
        &cookie,
        team_command.clone(),
    )
    .await
    .error_for_status()
    .unwrap();
    let saved_team = h
        .json(&format!("{organization_root}/teams/{team}"), &alice_cookie)
        .await;
    let organization_before = h.json(&organization_root, &alice_cookie).await;
    let organization_surfaces = [
        "",
        "/members",
        "/invitations",
        "/invitation",
        "/invitations/candidates?q=alice",
        "/teams",
        "/teams/policy",
        "/teams/hierarchy-requests",
        "/projects",
        "/projects/context",
        "/project-policy",
        "/repository-policy",
        "/repository-properties",
        "/issue-types",
        "/rulesets",
        "/automation",
        "/audit-log",
        "/repositories/creation",
    ];
    for suffix in organization_surfaces {
        let response = h
            .http
            .get(format!("{}{organization_root}{suffix}", h.origin))
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{suffix}");
    }
    eligible(&h, first, alice, bob, 1, false).await;
    assert_eq!(
        h.http
            .get(format!("{}{labels}", h.origin))
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let before_control = catalog.load().await.unwrap().0;
    for operation in ["visibility", "deletion", "transfer"] {
        let response = h
            .http
            .get(format!(
                "{}/api/repositories/{}/{operation}",
                h.origin, original.id
            ))
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{operation}");
    }
    let response = h
        .write(
            Method::PUT,
            &format!("/api/repositories/{}/visibility", original.id),
            &cookie,
            json!({"version":0,"value":"public","confirmation":"team/private"}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(catalog.load().await.unwrap().0, before_control);
    for suffix in organization_surfaces {
        let response = h
            .http
            .get(format!("{}{organization_root}{suffix}", h.origin))
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{suffix}");
    }
    let handle = organization_before["organization"]["handle"]
        .as_str()
        .unwrap();
    assert_eq!(
        h.http
            .get(format!("{}/api/organizations/by-handle/{handle}", h.origin))
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let organizations = h.json("/api/organizations", &cookie).await;
    assert_eq!(organizations["items"], json!([]));
    assert!(organizations["next"].is_null());
    let replay = h
        .write(
            Method::POST,
            &format!("{organization_root}/teams/commands"),
            &cookie,
            team_command,
        )
        .await;
    assert_eq!(replay.status(), StatusCode::NOT_FOUND);
    let edit = h
        .write(
            Method::PATCH,
            &organization_root,
            &cookie,
            json!({"version":organization_before["organization"]["version"],"handle":handle,"name":"Blocked organization edit","description":""}),
        )
        .await;
    assert_eq!(edit.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        h.json(&organization_root, &alice_cookie).await,
        organization_before
    );
    assert_eq!(
        h.json(&format!("{organization_root}/teams/{team}"), &alice_cookie)
            .await,
        saved_team
    );
    let denied = h
        .http
        .get(format!(
            "{}/git/team/private.git/info/refs?service=git-upload-pack",
            h.origin
        ))
        .basic_auth("crab", token["token"].as_str())
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::NOT_FOUND);
    let discovered = h.json("/api/repos", &cookie).await;
    assert!(
        discovered["repositories"]
            .as_array()
            .unwrap()
            .iter()
            .all(|repository| repository["owner"] != "team")
    );
    // Eligibility for another tenant cannot retarget a captured repository UUID.
    let stale = h.write(Method::POST, "/api/repos/other/private/labels", &cookie, json!({"request_id":Uuid::now_v7(),"name":"Other tenant still writable","color":"abcdef"})).await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(
        stale.json::<Value>().await.unwrap()["error"]["code"],
        "repository_changed"
    );
    let session = h.json("/api/session", &cookie).await;
    let response = h
        .http
        .post(format!("{}/api/repos/other/private/labels", h.origin))
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, &h.origin)
        .header("x-csrf-token", session["csrf"].as_str().unwrap())
        .header("x-crab-repository-id", other_id.to_string())
        .json(&json!({"request_id":Uuid::now_v7(),"name":"Other tenant still writable","color":"abcdef"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let visible = h.json("/api/repos/other/private/labels", &cookie).await;
    assert!(
        visible["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == "Other tenant still writable")
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn local_http_authority_cannot_reuse_its_grant_after_a_tenant_binding() {
    use crate::cells::{Address, repository::ListLabels};

    let h = Harness::local().await;
    h.add_repository_in_namespace("local-control", "local-independent")
        .await;
    let repository = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let git_refs = format!(
        "{}/git/team/private.git/info/refs?service=git-upload-pack",
        h.origin
    );
    assert_eq!(
        h.http
            .get(&git_refs)
            .header("git-protocol", "version=2")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let organization = Uuid::now_v7();
    let owner = json!({"issuer":"urn:crab:local","subject":"operator"});
    let (status, created) = request(
        &h.server,
        "POST",
        &format!("/internal/organizations/{organization}"),
        json!({"owner":owner,"handle":"team","name":"Local authority"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let actor = created["owner"].as_str().unwrap();
    attach(&h, "team", "private", organization).await;
    let tenant = Uuid::now_v7();
    let (status, created) = request(
        &h.server,
        "POST",
        &format!("/internal/tenants/{tenant}"),
        json!({"owner":owner,"name":"Bound local authority"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["administrator"], actor);
    let (status, binding) = request(
        &h.server,
        "POST",
        &format!("/internal/tenants/{tenant}/organizations/{organization}"),
        json!({"actor":actor}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{binding}");
    let cells = h.server.cells().unwrap();
    let before = cells
        .query::<ListLabels>(Address::Repository(repository.id), None, ())
        .await
        .unwrap()
        .output;
    assert_eq!(
        h.http
            .get(&git_refs)
            .header("git-protocol", "version=2")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        h.http
            .get(format!("{}/api/repos/team/private/labels", h.origin))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(h.write(Method::POST, "/api/repos/team/private/labels", "", json!({"request_id":Uuid::now_v7(),"name":"Cannot borrow a tenant account","color":"abcdef"})).await.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        cells
            .query::<ListLabels>(Address::Repository(repository.id), None, ())
            .await
            .unwrap()
            .output,
        before
    );
    let independent = h
        .server
        .repositories
        .get(&("local-control".into(), "local-independent".into()))
        .unwrap();
    let written = h
        .http
        .post(format!(
            "{}/api/repos/local-control/local-independent/labels",
            h.origin
        ))
        .header("x-crab-repository-id", independent.id.to_string())
        .json(
            &json!({"request_id":Uuid::now_v7(),"name":"Independent local write","color":"abcdef"}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(written.status(), StatusCode::CREATED);
    assert!(
        h.json("/api/repos/local-control/local-independent/labels", "")
            .await["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|label| label["name"] == "Independent local write")
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ineligible_direct_admin_retains_only_anonymous_public_reads() {
    let h = Harness::new(false).await;
    let alice_cookie = h.login().await;
    let (organization, alice, bob) = bootstrap(&h).await;
    let repository = h.server.repositories.values()[0].clone();
    let catalog = h.server.catalog().unwrap();
    let mut members = repository.config.members.clone();
    members
        .iter_mut()
        .find(|member| member.account == bob)
        .unwrap()
        .access = crate::RepositoryAccess::Admin;
    catalog
        .set_members("team", "private", members, true)
        .await
        .unwrap();
    catalog.mark_cell_ready(repository.id).await.unwrap();
    h.server
        .install_catalog(catalog.load().await.unwrap().0)
        .await
        .unwrap();
    attach(&h, "team", "private", organization).await;
    let public = h
        .write(
            Method::PUT,
            &format!("/api/repositories/{}/visibility", repository.id),
            &alice_cookie,
            json!({"version":0,"value":"public","confirmation":"team/private"}),
        )
        .await;
    assert_eq!(public.status(), StatusCode::OK);
    let tenant = tenant(&h, organization, alice).await;
    *h.provider.mode.lock().await = "member".into();
    let bob_cookie = h.login().await;
    let path = "/api/repos/team/private/labels";
    let before = h.json(path, &alice_cookie).await;
    let view = h.json(path, &bob_cookie).await;
    assert_eq!(view["can_manage"], false);
    assert_eq!(h.json(path, "").await["can_manage"], false);
    let (_, current) = request(
        &h.server,
        "GET",
        &format!("/internal/tenants/{tenant}?actor={alice}"),
        Value::Null,
    )
    .await;
    let (status, stopped) = request(&h.server, "PUT", &format!("/internal/tenants/{tenant}/availability"), json!({"actor":alice,"expected_revision":current["revision"],"enabled":false,"reason":"Public reads stay available"})).await;
    assert_eq!(status, StatusCode::OK, "{stopped}");
    assert_eq!(h.json(path, "").await["can_manage"], false);
    assert_eq!(h.json(path, &alice_cookie).await["can_manage"], false);
    let denied = h
        .write(
            Method::POST,
            path,
            &bob_cookie,
            json!({"request_id":Uuid::now_v7(),"name":"Blocked tenant write","color":"abcdef"}),
        )
        .await;
    // Public projection carries read-route authority, so a mutation cannot enter the repository.
    assert_eq!(denied.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        denied.json::<Value>().await.unwrap()["error"]["code"],
        "not_found"
    );
    assert_eq!(h.json(path, &alice_cookie).await["items"], before["items"]);
    let members = h
        .http
        .get(format!("{}/api/repos/team/private/members", h.origin))
        .header(header::COOKIE, &bob_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(members.status(), StatusCode::NOT_FOUND);
    let visible = h.json("/api/repos?public=true", &bob_cookie).await;
    let repository = visible["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == json!(repository.id))
        .unwrap();
    // Browse omits false capabilities; its exact-lookup sibling includes them.
    assert!(repository.get("can_admin").is_none());
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_a_reviewers_tenant_eligibility_blocks_an_independently_authorized_merger() {
    // Catalog installation rematerializes Git's global GC domain from this root.
    // Deployed storage roots are nonempty; a bucket-root fixture yields "/.crab".
    let h = Harness::new_with_store_and_prefix(
        false,
        false,
        Store::new(Arc::new(object_store::memory::InMemory::new())),
        "tenant-reviewer",
    )
    .await;
    let alice_cookie = h.login().await;
    let (organization, alice, bob) = bootstrap(&h).await;
    let repository = h.server.repositories.values()[0].clone();
    let catalog = h.server.catalog().unwrap();
    let mut members = repository.config.members.clone();
    members
        .iter_mut()
        .find(|member| member.account == bob)
        .unwrap()
        .access = crate::RepositoryAccess::Write;
    catalog
        .set_members("team", "private", members, true)
        .await
        .unwrap();
    catalog.mark_cell_ready(repository.id).await.unwrap();
    attach(&h, "team", "private", organization).await;
    let tenant = tenant(&h, organization, alice).await;
    eligible(&h, tenant, alice, bob, 0, true).await;
    let token: Value = h
        .write(
            Method::POST,
            "/api/git-token",
            &alice_cookie,
            json!({"owner":"team","repository":"private","access":"write"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut remote = url::Url::parse(&format!("{}/git/team/private.git", h.origin)).unwrap();
    remote.set_username("crab").unwrap();
    remote.set_password(token["token"].as_str()).unwrap();
    let work = tempfile::tempdir().unwrap();
    let head = crate::tests::git::push_review_branches(work.path(), remote.as_str()).await;
    h.write(Method::POST,"/api/repos/team/private/pulls",&alice_cookie,json!({"request_id":Uuid::now_v7(),"title":"Tenant qualified approval","body":"Approval survives as history","base_ref":"refs/heads/main","head_ref":"refs/heads/feature"})).await.error_for_status().unwrap();
    h.write(
        Method::PUT,
        "/api/repos/team/private/settings/branch-protections",
        &alice_cookie,
        json!({"expected_version":0,"rules":[{"branch":"main","required_approvals":1}]}),
    )
    .await
    .error_for_status()
    .unwrap();
    *h.provider.mode.lock().await = "member".into();
    let bob_cookie = h.login().await;
    h.write(Method::POST,"/api/repos/team/private/pulls/1/reviews",&bob_cookie,json!({"request_id":Uuid::now_v7(),"state":"approved","body":"Tenant qualified reviewer","commit_oid":head})).await.error_for_status().unwrap();
    let before = h
        .json("/api/repos/team/private/pulls/1", &alice_cookie)
        .await;
    assert_eq!(before["can_merge"], true, "{before}");
    let base = repository.ref_oid("refs/heads/main").await.unwrap();
    eligible(&h, tenant, alice, bob, 1, false).await;
    let after = h
        .json("/api/repos/team/private/pulls/1", &alice_cookie)
        .await;
    assert_eq!(after["can_merge"], false, "{after}");
    assert_eq!(before["version"], after["version"]);
    let denied=h.write(Method::POST,"/api/repos/team/private/pulls/1/merge",&alice_cookie,json!({"request_id":Uuid::now_v7(),"version":after["version"],"method":"merge_commit","base_oid":after["base_oid"],"head_oid":head,"message":"","tested_candidate_oid":null})).await;
    assert_eq!(denied.status(), StatusCode::CONFLICT);
    assert_eq!(repository.ref_oid("refs/heads/main").await.unwrap(), base);
    let history = h
        .json("/api/repos/team/private/pulls/1/reviews", &alice_cookie)
        .await;
    assert_eq!(history["items"][0]["state"], "approved");
    h.close().await;
}
