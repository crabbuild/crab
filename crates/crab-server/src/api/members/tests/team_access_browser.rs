use reqwest::Method;
use uuid::Uuid;

use super::*;
use crate::{
    catalog::{AccountActor, OrganizationAccess},
    tests::http::{browser::Browser, organizations::bootstrap},
};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires agent-browser and the built embedded UI; uses isolated real OIDC/native Cell fixtures"]
async fn organization_owner_grants_and_revokes_a_team_members_repository_access_in_the_browser() {
    let h = Harness::new(false).await;
    let (organization, _, member) = bootstrap(&h).await;
    let repo = h.server.repositories.values()[0].clone();
    h.login_identity("other-admin", "Other administrator").await;
    let other_admin = h.account_id("other-admin").await;
    let catalog = h.server.catalog().unwrap();
    catalog
        .set_members(
            "team",
            "private",
            vec![crate::RepositoryMember {
                account: other_admin,
                name: "Other administrator".into(),
                access: crate::RepositoryAccess::Admin,
            }],
            true,
        )
        .await
        .unwrap();
    let revision = catalog
        .membership("team", "private")
        .await
        .unwrap()
        .revision;
    catalog
        .set_organization_access(
            "team",
            "private",
            repo.id,
            revision,
            OrganizationAccess {
                id: organization,
                teams: vec![],
            },
            AccountActor::local(),
        )
        .await
        .unwrap();

    catalog.mark_cell_ready(repo.id).await.unwrap();
    let (document, _) = catalog.load().await.unwrap();
    h.server.install_catalog(document).await.unwrap();
    let alice = h.login().await;
    let org = format!("/api/organizations/{organization}");
    let offer: Value = h
        .write(
            Method::PUT,
            &format!("{org}/invitations/{member}"),
            &alice,
            json!({"version":0,"role":"member"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let owner = Browser::new("grant-owner");
    let repository = format!("{}/team/private", h.origin);
    sign_in(&owner, &repository).await;
    owner
        .run(&["wait", "--text", "This repository is empty"])
        .await;
    click(&owner, "link", "Settings").await;
    owner.run(&["wait", "--text", "Team access"]).await;
    click(&owner, "link", "Team access").await;
    owner
        .run(&[
            "wait",
            "--text",
            "No teams have access through a team grant.",
        ])
        .await;

    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    h.write(
        Method::POST,
        &format!("{org}/invitation"),
        &bob,
        json!({"version":offer["version"],"accept":true}),
    )
    .await
    .error_for_status()
    .unwrap();
    let team = Uuid::now_v7();
    let commands = format!("{org}/teams/commands");
    for body in [
        json!({"request_id":team,"command":{"kind":"create","name":"Release engineers","description":"","visibility":"secret"}}),
        json!({"request_id":Uuid::now_v7(),"command":{"kind":"member","team":team,"member":member,"version":0,"role":"member"}}),
    ] {
        h.write(Method::POST, &commands, &alice, body)
            .await
            .error_for_status()
            .unwrap();
    }
    let team_repositories = format!(
        "{}/-/organizations/{organization}?tab=teams&team={team}&view=repositories",
        h.origin
    );
    owner.run(&["open", &team_repositories]).await;
    owner
        .run(&[
            "wait",
            "--text",
            "No repositories with team access are visible to you.",
        ])
        .await;
    let teammate = Browser::new("grant-teammate");
    sign_in(&teammate, &repository).await;
    teammate
        .run(&["wait", "--text", "Repository not found"])
        .await;

    click(&owner, "button", "Grant repository access").await;
    owner
        .run(&["wait", "[aria-label='Available repositories'] button"])
        .await;
    click(&owner, "button", "private").await;
    owner.run(&["wait", "[aria-label='Repository role']"]).await;
    click(&owner, "combobox", "Repository role").await;
    owner.run(&["wait", "--text", "Admin"]).await;
    click(&owner, "option", "Admin").await;
    click(&owner, "button", "Save grant").await;
    owner
        .run(&["wait", "--text", "Team access saved for private."])
        .await;
    owner
        .run(&[
            "wait",
            "--fn",
            "!document.querySelector('[data-slot=dialog-content]')",
        ])
        .await;
    owner
        .run(&["wait", "a[aria-label='Manage team access for private']"])
        .await;
    owner
        .run(&["click", "a[aria-label='Manage team access for private']"])
        .await;
    let role = "[aria-label='Role for Release engineers']";
    teammate.run(&["open", &team_repositories]).await;
    teammate
        .run(&[
            "wait", "--fn",
            "[...document.querySelectorAll('[aria-label=\"Repository results\"] > li')].some(row => row.querySelector('a[href=\"/team/private\"]') && row.textContent.includes('Admin'))",
        ])
        .await;
    assert!(
        !teammate
            .run(&["snapshot"])
            .await
            .contains("Manage team access")
    );
    teammate.run(&["open", &repository]).await;
    teammate
        .run(&["wait", "--text", "This repository is empty"])
        .await;
    click(&teammate, "link", "Settings").await;
    teammate.run(&["wait", "--text", "Members"]).await;
    click(&teammate, "link", "Members").await;
    teammate
        .run(&["wait", "--text", "Other administrator"])
        .await;
    let members = "/api/repos/team/private/members";
    assert_eq!(h.json(members, &bob).await["can_admin"], true);

    owner.run(&["reload"]).await;
    owner
        .run(&[
            "wait",
            "--fn",
            "document.querySelector('[role=\"combobox\"][aria-label=\"Role for Release engineers\"]')?.textContent.trim() === 'Admin'",
        ])
        .await;
    owner.choose_select(role, "write").await;
    click(&owner, "button", "Save team access").await;
    owner.run(&["wait", "--text", "Team access saved."]).await;
    owner.run(&["reload"]).await;
    owner
        .run(&[
            "wait",
            "--fn",
            "document.querySelector('[role=\"combobox\"][aria-label=\"Role for Release engineers\"]')?.textContent.trim() === 'Write'",
        ])
        .await;
    teammate.run(&["open", &repository]).await;
    teammate
        .run(&["wait", "--text", "This repository is empty"])
        .await;
    click(&teammate, "link", "Settings").await;
    teammate.run(&["wait", "#code-scanning-heading"]).await;
    let settings = teammate.run(&["snapshot"]).await;
    assert!(!settings.contains("link \"Members\""), "{settings}");
    assert!(!settings.contains("link \"Team access\""), "{settings}");
    teammate
        .run(&["open", &format!("{repository}/settings/access")])
        .await;
    teammate
        .run(&[
            "wait",
            "--text",
            "Administrator access is required for these settings.",
        ])
        .await;
    let labels = "/api/repos/team/private/labels";
    assert_eq!(
        h.write(
            Method::POST,
            labels,
            &bob,
            json!({"request_id":Uuid::now_v7(),"name":"Team-authorized write","color":"abcdef"}),
        )
        .await
        .status(),
        StatusCode::CREATED
    );
    assert!(
        h.json(labels, &bob).await["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|label| label["name"] == "Team-authorized write")
    );
    let before = catalog.membership("team", "private").await.unwrap();
    let denied = h
        .http
        .get(format!("{}{members}", h.origin))
        .header(header::COOKIE, &bob)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::NOT_FOUND);
    let mut attempted = before.members.clone();
    attempted.push(crate::RepositoryMember {
        account: member,
        name: "Bob".into(),
        access: crate::RepositoryAccess::Admin,
    });
    assert_eq!(
        h.write(
            Method::PUT,
            members,
            &bob,
            json!({"expected_revision":before.revision,"members":attempted,"groups":&before.groups}),
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(catalog.membership("team", "private").await.unwrap(), before);

    click(&owner, "button", "Remove Release engineers").await;
    owner
        .run(&[
            "wait",
            "--text",
            "No teams have access through a team grant.",
        ])
        .await;
    click(&owner, "button", "Save team access").await;
    owner.run(&["wait", "--text", "Team access saved."]).await;
    teammate.run(&["open", &repository]).await;
    teammate
        .run(&["wait", "--text", "Repository not found"])
        .await;
    teammate.run(&["open", &team_repositories]).await;
    teammate
        .run(&[
            "wait",
            "--text",
            "No repositories with team access are visible to you.",
        ])
        .await;

    owner.run(&["reload"]).await;
    owner
        .run(&[
            "wait",
            "--text",
            "No teams have access through a team grant.",
        ])
        .await;
    drop(teammate);
    drop(owner);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires agent-browser and the current built embedded UI; uses real OIDC/native Cell fixtures"]
async fn account_member_browser_changes_commit_and_control_another_users_native_writes() {
    let h = Harness::new(false).await;
    let repository = h.server.repositories.values()[0].clone();
    let catalog = h.server.catalog().unwrap();
    catalog.mark_cell_ready(repository.id).await.unwrap();
    h.server
        .install_catalog(catalog.load().await.unwrap().0)
        .await
        .unwrap();
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let account = h.account_id("bob-id").await;
    h.provider.mode.lock().await.clear();
    let labels = "/api/repos/team/private/labels";
    let label =
        json!({"request_id":Uuid::now_v7(),"name":"Browser-authorized write","color":"abcdef"});
    assert_eq!(
        h.write(Method::POST, labels, &bob, label.clone())
            .await
            .status(),
        StatusCode::FORBIDDEN
    );

    let owner = Browser::new("account-member-owner");
    sign_in(&owner, &format!("{}/team/private", h.origin)).await;
    owner
        .run(&["wait", "--text", "This repository is empty"])
        .await;
    owner
        .run(&[
            "open",
            &format!("{}/team/private/settings/access", h.origin),
        ])
        .await;
    owner.run(&["wait", "--text", "Bob"]).await;
    click(&owner, "button", "Remove Bob").await;
    click(&owner, "button", "Remove member").await;
    click(&owner, "button", "Save access").await;
    owner.run(&["wait", "--text", "Access updated."]).await;
    let denied = h
        .http
        .get(format!("{}{labels}", h.origin))
        .header(header::COOKIE, &bob)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::NOT_FOUND);

    owner.run(&["reload"]).await;
    owner.run(&["wait", "--text", "Add member"]).await;
    click(&owner, "button", "Add member").await;
    owner.run(&["wait", "#member-account"]).await;
    owner
        .run(&["fill", "#member-account", &account.to_string()])
        .await;
    owner.run(&["fill", "#member-name", "Bob"]).await;
    click(&owner, "button", "Access").await;
    owner.run(&["wait", "[role=menuitemradio]"]).await;
    owner
        .run(&["find", "role", "menuitemradio", "click", "--name", "Write"])
        .await;
    owner
        .run(&[
            "click",
            "[data-slot=dialog-content] form button[type=submit]",
        ])
        .await;
    owner
        .run(&[
            "wait",
            "--fn",
            "!document.querySelector('[data-slot=dialog-content]')",
        ])
        .await;
    click(&owner, "button", "Save access").await;
    owner.run(&["wait", "--text", "Access updated."]).await;
    owner.run(&["reload"]).await;
    owner.run(&["wait", "--text", "Bob"]).await;
    assert!(
        owner
            .run(&["snapshot"])
            .await
            .contains(&account.to_string())
    );
    let saved = catalog.membership("team", "private").await.unwrap();
    assert_eq!(
        saved
            .members
            .iter()
            .find(|member| member.account == account)
            .unwrap()
            .access,
        crate::RepositoryAccess::Write
    );
    assert_eq!(
        h.write(Method::POST, labels, &bob, label).await.status(),
        StatusCode::CREATED
    );
    let visible = h.json(labels, &bob).await;
    assert!(
        visible["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == "Browser-authorized write")
    );

    click(&owner, "button", "Remove Bob").await;
    click(&owner, "button", "Remove member").await;
    click(&owner, "button", "Save access").await;
    owner.run(&["wait", "--text", "Access updated."]).await;
    let revoked = h
        .http
        .get(format!("{}{labels}", h.origin))
        .header(header::COOKIE, &bob)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::NOT_FOUND);
    owner.run(&["reload"]).await;
    owner.run(&["wait", "--text", "Add member"]).await;
    assert!(
        !catalog
            .membership("team", "private")
            .await
            .unwrap()
            .members
            .iter()
            .any(|member| member.account == account)
    );
    drop(owner);
    h.close().await;
}

async fn click(browser: &Browser, role: &str, name: &str) {
    browser
        .run(&["find", "role", role, "click", "--name", name, "--exact"])
        .await;
}

async fn sign_in(browser: &Browser, url: &str) {
    browser.run(&["open", url]).await;
    browser.sign_in().await;
}
