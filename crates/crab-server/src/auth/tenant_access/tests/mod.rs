use crate::RepositoryAccess;
use crate::catalog::visibility::Visibility;
use crate::{
    auth::{PersonalCredential, Principal},
    tests::{
        git,
        http::{Harness, tenant_credentials::TenantResource},
    },
};
use axum::http::{HeaderMap, header};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use std::time::Duration;

async fn token(h: &Harness, cookie: &str) -> (PersonalCredential, String) {
    token_with_scopes(h, cookie, &["repo", "read:org"]).await
}
async fn token_with_scopes(
    h: &Harness,
    cookie: &str,
    scopes: &[&str],
) -> (PersonalCredential, String) {
    let response = h
        .write(
            Method::POST,
            "/api/personal-access-tokens",
            cookie,
            json!({"name":"Actual resource transport",
        "scopes":scopes,"expires_in_days":7}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let body: Value = response.json().await.unwrap();
    (
        PersonalCredential::PersonalToken {
            id: serde_json::from_value(body["id"].clone()).unwrap(),
        },
        body["token"].as_str().unwrap().into(),
    )
}
async fn principal(h: &Harness, secret: &str) -> Principal {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {secret}").parse().unwrap(),
    );
    h.server
        .auth
        .as_ref()
        .unwrap()
        .api_principal(&headers)
        .await
        .unwrap()
        .unwrap()
}
async fn sso(h: &Harness, cookie: &str, resource: &TenantResource) {
    h.allow_tenant_personal_policy(&resource.tenant).await;
    h.complete_tenant_sso(
        resource.tenant.tenant,
        cookie,
        resource.tenant.binding,
        "alice-id",
    )
    .await;
}
fn repo(h: &Harness, r: &TenantResource) -> std::sync::Arc<crate::repository::Repository> {
    h.server.repositories.by_id(r.repository).unwrap()
}
async fn revoke(h: &Harness, cookie: &str, tenant: uuid::Uuid, approval: &Value) {
    let response=h.write(Method::POST,&format!("/api/tenants/{tenant}/credentials/authorizations/{}/revoke",approval["id"].as_str().unwrap()),cookie,
        json!({"request_id":approval["request"],"revocation_revision":approval["revocation_revision"],"reason":"Retire resource-use proof during admission"})).await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread")]
async fn actual_pat_push_requires_explicit_approval_and_caps_owner_ruleset_authority() {
    use crate::cells::repository::rulesets::{BypassActor, BypassGrant, BypassMode};
    let h = Harness::with_ci_key("personal-resource-pat").await;
    let cookie = h.login().await;
    let r = h
        .configure_tenant_resource(&cookie, "pat-use", Visibility::Private)
        .await;
    let (credential, secret) = token(&h, &cookie).await;
    let denied = principal(&h, &secret).await;
    let catalog = h.server.catalog().unwrap();
    let snapshot = catalog.membership(&r.owner, &r.name).await.unwrap();
    let (first, second) = tokio::join!(
        super::repository(&h.server, &denied, &snapshot),
        super::organization(&h.server, &denied, r.organization)
    );
    assert_eq!(first.unwrap(), None);
    assert!(!second.unwrap());
    let work = tempfile::tempdir().unwrap();
    git::success(
        work.path(),
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    std::fs::write(
        work.path().join("proof.txt"),
        "explicit Tenant credential approval\n",
    )
    .unwrap();
    git::success(work.path(), &["add", "proof.txt"]).await;
    git::success(
        work.path(),
        &["commit", "-m", "Actual approved personal effect"],
    )
    .await;
    let oid = git::success(work.path(), &["rev-parse", "HEAD"]).await;
    let remote = format!("{}/git/{}/{}.git", h.origin, r.owner, r.name);
    assert!(
        !git::with_http_token(
            work.path(),
            &secret,
            &["push", &remote, "HEAD:refs/heads/approved"]
        )
        .await
    );
    sso(&h, &cookie, &r).await;
    h.approve_tenant_personal(
        r.tenant.tenant,
        &cookie,
        credential,
        RepositoryAccess::Write,
    )
    .await;
    assert!(
        super::repository(&h.server, &denied, &snapshot)
            .await
            .unwrap()
            .is_none()
    );
    let fresh = principal(&h, &secret).await;
    let current = crate::app::membership(&h.server, &fresh, &repo(&h, &r))
        .await
        .unwrap();
    assert!(current.principal.can_write(r.repository));
    assert!(!current.principal.can_admin(r.repository));
    let bypass = current.bypass_context(r.repository);
    assert_eq!(bypass.role, Some(RepositoryAccess::Write));
    assert!(!bypass.organization_owner);
    for actor in [BypassActor::RepositoryAdmin, BypassActor::OrganizationOwner] {
        assert!(!bypass.allows(
            &[BypassGrant {
                actor,
                mode: BypassMode::Always
            }],
            false
        ));
    }
    assert!(
        git::with_http_token(
            work.path(),
            &secret,
            &["push", &remote, "HEAD:refs/heads/approved"]
        )
        .await
    );
    assert_eq!(
        repo(&h, &r)
            .open_ref_view()
            .await
            .unwrap()
            .refs()
            .get("refs/heads/approved"),
        Some(&oid)
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_request_keeps_exact_references_across_related_scopes_and_does_not_poison_another_tenant()
 {
    let h = Harness::with_ci_key("personal-resource-pins").await;
    let cookie = h.login().await;
    let a = h
        .configure_tenant_resource(&cookie, "tenant-a", Visibility::Private)
        .await;
    let b = h
        .configure_tenant_resource(&cookie, "tenant-b", Visibility::Private)
        .await;
    let (credential, secret) = token(&h, &cookie).await;
    for r in [&a, &b] {
        sso(&h, &cookie, r).await;
    }
    let old = h
        .approve_tenant_personal(
            a.tenant.tenant,
            &cookie,
            credential,
            RepositoryAccess::Write,
        )
        .await;
    h.approve_tenant_personal(
        b.tenant.tenant,
        &cookie,
        credential,
        RepositoryAccess::Write,
    )
    .await;
    let original = principal(&h, &secret).await;
    let current = crate::app::membership(&h.server, &original, &repo(&h, &a))
        .await
        .unwrap()
        .principal;
    let related = current.related_catalog(a.repository).unwrap();
    assert!(
        crate::app::membership(&h.server, &related, &repo(&h, &b))
            .await
            .unwrap()
            .principal
            .can_write(b.repository)
    );
    revoke(&h, &cookie, a.tenant.tenant, &old).await;
    h.approve_tenant_personal(
        a.tenant.tenant,
        &cookie,
        credential,
        RepositoryAccess::Write,
    )
    .await;
    assert!(matches!(
        crate::app::membership(&h.server, &current, &repo(&h, &a)).await,
        Err(crate::app::Error::NotFound)
    ));
    assert!(matches!(
        crate::app::membership(&h.server, &related, &repo(&h, &a)).await,
        Err(crate::app::Error::NotFound)
    ));
    assert!(
        crate::app::membership(&h.server, &related, &repo(&h, &b))
            .await
            .unwrap()
            .principal
            .can_write(b.repository)
    );
    let fresh = principal(&h, &secret).await;
    assert!(
        crate::app::membership(&h.server, &fresh, &repo(&h, &a))
            .await
            .unwrap()
            .principal
            .can_write(a.repository)
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn all_six_ceiling_roles_restrict_existing_grants_and_source_outages_never_become_denial_pins()
 {
    let h = Harness::with_ci_key("personal-resource-roles").await;
    let cookie = h.login().await;
    let r = h
        .configure_tenant_resource(&cookie, "role-use", Visibility::Private)
        .await;
    let (credential, secret) = token(&h, &cookie).await;
    sso(&h, &cookie, &r).await;
    for role in [
        RepositoryAccess::Read,
        RepositoryAccess::Triage,
        RepositoryAccess::Moderate,
        RepositoryAccess::Write,
        RepositoryAccess::Maintain,
        RepositoryAccess::Admin,
    ] {
        h.approve_tenant_personal(r.tenant.tenant, &cookie, credential, role)
            .await;
        let original = principal(&h, &secret).await;
        let current = crate::app::membership(&h.server, &original, &repo(&h, &r))
            .await
            .unwrap();
        assert_eq!(
            current.principal.can_write(r.repository),
            role >= RepositoryAccess::Write
        );
        assert_eq!(
            current.principal.can_admin(r.repository),
            role == RepositoryAccess::Admin
        );
        assert_eq!(
            current.principal.write_role(r.repository),
            (role >= RepositoryAccess::Write).then_some(role)
        );
        assert_eq!(
            current.bypass_context(r.repository).organization_owner,
            role == RepositoryAccess::Admin
        );
    }
    let fresh = principal(&h, &secret).await;
    assert!(fresh.tenant_approval(r.tenant.tenant).is_none());
    h.server.cells().unwrap().close_admission();
    assert!(matches!(
        crate::app::membership(&h.server, &fresh, &repo(&h, &r)).await,
        Err(crate::app::Error::Cell(crate::cells::Error::Unavailable))
    ));
    assert!(fresh.tenant_approval(r.tenant.tenant).is_none());
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn admitted_pat_upload_cannot_adopt_a_successor_approval_while_git_intake_is_staged() {
    let h = Harness::with_ci_key("personal-resource-late").await;
    let cookie = h.login().await;
    let r = h
        .configure_tenant_resource(&cookie, "late-use", Visibility::Private)
        .await;
    let (credential, secret) = token(&h, &cookie).await;
    sso(&h, &cookie, &r).await;
    let old = h
        .approve_tenant_personal(
            r.tenant.tenant,
            &cookie,
            credential,
            RepositoryAccess::Write,
        )
        .await;
    let history = git::history_with_blob(b"must never publish under replaced approval");
    let command = format!(
        "{} {} refs/heads/staged\0report-status atomic\n",
        "0".repeat(40),
        history.oids[0]
    );
    let mut wire = format!("{:04x}{command}0000", command.len() + 4).into_bytes();
    wire.extend_from_slice(history.pack.pack_bytes());
    let split = wire.len() / 2;
    let (sender, receiver) = tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(2);
    sender
        .send(Ok(bytes::Bytes::copy_from_slice(&wire[..split])))
        .await
        .unwrap();
    let stream = futures_util::stream::unfold(receiver, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    let baseline = h.server.local_staging.available_mebibytes();
    let request = h
        .http
        .post(format!(
            "{}/git/{}/{}.git/git-receive-pack",
            h.origin, r.owner, r.name
        ))
        .basic_auth("crab", Some(&secret))
        .header("content-type", "application/x-git-receive-pack-request")
        .body(reqwest::Body::wrap_stream(stream));
    let staged = tokio::spawn(async move { request.send().await.unwrap() });
    tokio::time::timeout(Duration::from_secs(10), async {
        while h.server.local_staging.available_mebibytes() == baseline {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    revoke(&h, &cookie, r.tenant.tenant, &old).await;
    h.approve_tenant_personal(
        r.tenant.tenant,
        &cookie,
        credential,
        RepositoryAccess::Write,
    )
    .await;
    sender
        .send(Ok(bytes::Bytes::copy_from_slice(&wire[split..])))
        .await
        .unwrap();
    drop(sender);
    assert_eq!(staged.await.unwrap().status(), StatusCode::NOT_FOUND);
    assert!(
        !repo(&h, &r)
            .open_ref_view()
            .await
            .unwrap()
            .refs()
            .contains_key("refs/heads/staged")
    );
    let response = h
        .http
        .post(format!(
            "{}/git/{}/{}.git/git-receive-pack",
            h.origin, r.owner, r.name
        ))
        .basic_auth("crab", Some(&secret))
        .header("content-type", "application/x-git-receive-pack-request")
        .body(wire)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        repo(&h, &r)
            .open_ref_view()
            .await
            .unwrap()
            .refs()
            .get("refs/heads/staged"),
        Some(&history.oids[0])
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_personal_approval_retains_only_the_existing_explicit_public_read_boundary() {
    let h = Harness::with_ci_key("personal-resource-public").await;
    let cookie = h.login().await;
    let r = h
        .configure_tenant_resource(&cookie, "public-use", Visibility::Public)
        .await;
    let (_, secret) = token(&h, &cookie).await;
    let mut viewer = principal(&h, &secret).await;
    viewer.allow_public_reads();
    let current = crate::app::membership(&h.server, &viewer, &repo(&h, &r))
        .await
        .unwrap();
    assert!(current.principal.is_anonymous());
    assert!(current.principal.can_read(r.repository));
    assert!(!current.principal.can_write(r.repository));
    assert!(current.principal.tenant_approval(r.tenant.tenant).is_none());
    assert!(viewer.tenant_approval(r.tenant.tenant).unwrap().is_none());
    let response = h
        .http
        .get(format!(
            "{}/git/{}/{}.git/info/refs?service=git-upload-pack",
            h.origin, r.owner, r.name
        ))
        .header("Git-Protocol", "version=2")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn foreign_fork_requires_both_tenants_and_uses_the_lower_approval_ceiling() {
    let h = Harness::with_ci_key("personal-resource-fork").await;
    let cookie = h.login().await;
    let source = h
        .configure_tenant_resource(&cookie, "upstream", Visibility::Private)
        .await;
    let destination = h
        .configure_tenant_resource(&cookie, "destination", Visibility::Private)
        .await;
    let (credential, secret) = token(&h, &cookie).await;
    for resource in [&source, &destination] {
        sso(&h, &cookie, resource).await;
    }
    let source_proof = h
        .approve_tenant_personal(
            source.tenant.tenant,
            &cookie,
            credential,
            RepositoryAccess::Admin,
        )
        .await;
    h.approve_tenant_personal(
        destination.tenant.tenant,
        &cookie,
        credential,
        RepositoryAccess::Read,
    )
    .await;
    let workspace = tempfile::tempdir().unwrap();
    git::success(
        workspace.path(),
        &["init", "--initial-branch=main", "--object-format=sha1", "."],
    )
    .await;
    std::fs::write(
        workspace.path().join("source.txt"),
        "copied through the actual private fork journey",
    )
    .unwrap();
    git::success(workspace.path(), &["add", "source.txt"]).await;
    git::success(workspace.path(), &["commit", "-m", "Fork source"]).await;
    let remote = format!("{}/git/{}/{}.git", h.origin, source.owner, source.name);
    assert!(git::with_http_token(workspace.path(), &secret, &["push", &remote, "main"]).await);
    let policy_path = format!(
        "/api/organizations/{}/repository-policy",
        source.organization
    );
    let mut policy = h.json(&policy_path, &cookie).await;
    policy["private_forks"] = json!(true);
    policy["external_forks"] = json!(true);
    h.write(Method::PUT, &policy_path, &cookie, policy)
        .await
        .error_for_status()
        .unwrap();
    let request = uuid::Uuid::now_v7();
    let session = h.json("/api/session", &cookie).await;
    let response = h.http.post(format!("{}/api/repos/{}/{}/forks", h.origin, source.owner, source.name))
        .header(header::COOKIE, &cookie).header(header::ORIGIN, &h.origin)
        .header("x-csrf-token", session["csrf"].as_str().unwrap())
        .header("x-crab-repository-id", source.repository.to_string())
        .json(&json!({"request_id":request,"name":"qualified-fork","organization":destination.organization,"default_branch_only":true}))
        .send().await.unwrap();
    response.error_for_status().unwrap();
    let job_path = format!(
        "/api/organizations/{}/repositories/imports/git/{request}",
        destination.organization
    );
    let job = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let job = h.json(&job_path, &cookie).await;
            match job["state"].as_str() {
                Some("succeeded") => break job,
                Some("queued" | "running") => tokio::time::sleep(Duration::from_millis(100)).await,
                _ => panic!("Actual foreign fork did not complete: {job}"),
            }
        }
    })
    .await
    .unwrap();
    let fork = h
        .server
        .repositories
        .get(&(
            job["repository"]["owner"].as_str().unwrap().into(),
            "qualified-fork".into(),
        ))
        .unwrap();
    let snapshot = h
        .server
        .catalog()
        .unwrap()
        .membership(&fork.config.owner, &fork.config.name)
        .await
        .unwrap();
    assert_eq!(
        snapshot.organization.as_ref().unwrap().id,
        source.organization
    );
    assert_eq!(snapshot.fork_destination, Some(destination.organization));
    let reader = principal(&h, &secret).await;
    let membership = crate::app::membership(&h.server, &reader, &fork)
        .await
        .unwrap();
    assert!(membership.principal.can_read(fork.id));
    assert!(!membership.principal.can_write(fork.id));
    // A new request may select replacement approvals, but still takes the
    // lower of source and destination rather than the fork owner's ACL role.
    revoke(&h, &cookie, source.tenant.tenant, &source_proof).await;
    h.approve_tenant_personal(
        source.tenant.tenant,
        &cookie,
        credential,
        RepositoryAccess::Write,
    )
    .await;
    h.approve_tenant_personal(
        destination.tenant.tenant,
        &cookie,
        credential,
        RepositoryAccess::Admin,
    )
    .await;
    assert!(matches!(
        crate::app::membership(&h.server, &reader, &fork).await,
        Err(crate::app::Error::NotFound)
    ));
    let fresh = principal(&h, &secret).await;
    let membership = crate::app::membership(&h.server, &fresh, &fork)
        .await
        .unwrap();
    assert_eq!(
        membership.principal.write_role(fork.id),
        Some(RepositoryAccess::Write)
    );
    assert!(!membership.principal.can_admin(fork.id));
    let visible = crate::api::catalog::visible_matching(&h.server, &fresh, None, |repository| {
        repository.id == fork.id
    })
    .await
    .unwrap();
    assert_eq!(visible.len(), 1);
    assert!(!visible[0].principal.can_admin(fork.id));
    assert_eq!(
        fork.open_ref_view()
            .await
            .unwrap()
            .refs()
            .get("refs/heads/main"),
        repo(&h, &source)
            .open_ref_view()
            .await
            .unwrap()
            .refs()
            .get("refs/heads/main")
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn repo_only_approval_can_create_without_gaining_organization_disclosure() {
    let h = Harness::with_ci_key("personal-resource-creation").await;
    let cookie = h.login().await;
    let resource = h
        .configure_tenant_resource(&cookie, "existing", Visibility::Private)
        .await;
    sso(&h, &cookie, &resource).await;
    let (discovery_id, discovery) = token(&h, &cookie).await;
    h.approve_tenant_personal(
        resource.tenant.tenant,
        &cookie,
        discovery_id,
        RepositoryAccess::Read,
    )
    .await;
    let response: Value = h.http.post(format!("{}/api/graphql", h.origin)).bearer_auth(&discovery)
        .json(&json!({"query":"query($owner:String!){organization(login:$owner){id}}","variables":{"owner":resource.owner}}))
        .send().await.unwrap().json().await.unwrap();
    assert!(response.get("errors").is_none(), "{response}");
    let organization = response["data"]["organization"]["id"].as_str().unwrap();
    for (scopes, name, allowed) in [
        (&["repo"][..], "created-by-repo", true),
        (&["read:org"][..], "refused-by-org-read", false),
    ] {
        let (credential, secret) = token_with_scopes(&h, &cookie, scopes).await;
        h.approve_tenant_personal(
            resource.tenant.tenant,
            &cookie,
            credential,
            if allowed {
                RepositoryAccess::Write
            } else {
                RepositoryAccess::Read
            },
        )
        .await;
        let response: Value = h.http.post(format!("{}/api/graphql", h.origin)).bearer_auth(&secret)
            .json(&json!({"query":"mutation($input:CreateRepositoryInput!){createRepository(input:$input){repository{id name}}}",
                "variables":{"input":{"ownerId":organization,"name":name,"visibility":"PRIVATE"}}}))
            .send().await.unwrap().json().await.unwrap();
        if allowed {
            assert!(response.get("errors").is_none(), "{response}");
            assert_eq!(
                response["data"]["createRepository"]["repository"]["name"],
                name
            );
            let created = h
                .server
                .repositories
                .get(&(resource.owner.clone(), name.into()))
                .unwrap();
            assert_eq!(created.organization, Some(resource.organization));
            let principal = principal(&h, &secret).await;
            assert!(
                !super::organization(&h.server, &principal, resource.organization)
                    .await
                    .unwrap()
            );
            assert!(
                crate::app::membership(&h.server, &principal, &created)
                    .await
                    .unwrap()
                    .principal
                    .can_write(created.id)
            );
        } else {
            assert!(response.get("errors").is_some(), "{response}");
            assert!(
                h.server
                    .repositories
                    .get(&(resource.owner.clone(), name.into()))
                    .is_none()
            );
        }
    }
    h.close().await;
}
