use crate::{
    auth::connections::ClientConfig,
    cells::{
        Address,
        directory::{GetActor, IdentityKey, connections::platform, identities},
        repository::ListLabels,
    },
    tests::http::{Harness, browser::Browser},
};
use axum::http::StatusCode;
use reqwest::Method;
use serde_json::json;
use std::sync::atomic::Ordering;
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires agent-browser and the current built embedded UI with qualified connection/login/link routes and native Cells"]
async fn browser_links_github_after_fresh_oidc_and_keeps_account_profile_and_repository_writes() {
    // The fixture keeps this real mounted confidential-client secret alive.
    // Both providers use actual authorize/code/PKCE/token verification paths.
    let h = Harness::new(true).await;
    let initial = h.initial_connection().await;
    let ClientConfig::Oidc {
        client_id,
        client_secret_file: Some(secret),
        ..
    } = &initial.evidence.client
    else {
        panic!("the confidential fixture must supply its original OIDC secret reference");
    };
    let target = h
        .configure_connection(ClientConfig::GitHub {
            issuer: h.provider.issuer.clone(),
            client_id: client_id.clone(),
            client_secret_file: secret.clone(),
            endpoints: crate::GitHubConfig {
                authorize_url: format!("{}/github/authorize", h.provider.issuer),
                token_url: format!("{}/github/token", h.provider.issuer),
                api_url: format!("{}/github/", h.provider.issuer),
            },
        })
        .await;
    let cells = h.server.cells().unwrap();
    let target_name = cells
        .query::<platform::GetDraft>(Address::Directory, None, target.connection)
        .await
        .unwrap()
        .output
        .unwrap()
        .name;
    let original = h.login().await;
    let account = h.account_id("alice-id").await;
    let created = h
        .write(
            Method::POST,
            "/api/profile",
            &original,
            json!({"request_id":Uuid::now_v7(),"handle":"linked-browser","name":"Stable account profile"}),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let profile = cells
        .query::<GetActor>(Address::Directory, None, account)
        .await
        .unwrap()
        .output
        .unwrap();
    let source = cells
        .query::<identities::LookupIdentity>(
            Address::Directory,
            None,
            identities::Identity {
                connection: initial.connection,
                identity: IdentityKey {
                    issuer: initial.evidence.client.issuer().into(),
                    subject: "alice-id".into(),
                },
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(source.account, account);
    let catalog = h.server.catalog().unwrap();
    let membership = catalog.membership("team", "private").await.unwrap();
    assert!(
        membership
            .members
            .iter()
            .any(|member| member.account == account)
    );

    let browser = Browser::new("verified-identity-link");
    browser
        .run(&[
            "open",
            &format!(
                "{}/-/sign-in?return_to=%2Fteam%2Fprivate%2Flabels",
                h.origin
            ),
        ])
        .await;
    browser.sign_in().await;
    browser.run(&["wait", "--text", "New label"]).await;
    browser
        .run(&["open", &format!("{}/-/settings/account", h.origin)])
        .await;
    browser.run(&["wait", "#identity-link-source"]).await;
    browser
        .choose_select("#identity-link-source", &source.id.to_string())
        .await;
    browser
        .choose_select("#identity-link-target", &target.connection.to_string())
        .await;
    let before_link = h.provider.exchanges.load(Ordering::SeqCst);
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Confirm and connect identity",
            "--exact",
        ])
        .await;
    browser
        .run(&[
            "wait",
            "--text",
            "Sign-in identity connected to your account.",
        ])
        .await;
    let target_name_json = serde_json::to_string(&target_name).unwrap();
    browser
        .run(&[
            "wait", "--fn",
            &format!("[...document.querySelectorAll('[aria-label=\"Your sign-in identities\"] li')].some(row => row.textContent.includes({target_name_json}) && row.textContent.includes('GitHub') && row.textContent.includes('Available'))"),
        ])
        .await;
    // One fresh OIDC proof plus one GitHub possession proof. The signed fixture
    // emits auth_time only for max_age=0; successful linking requires that claim.
    assert_eq!(h.provider.exchanges.load(Ordering::SeqCst), before_link + 2);
    let linked_identity = identities::Identity {
        connection: target.connection,
        identity: IdentityKey {
            issuer: target.evidence.client.issuer().into(),
            subject: "4242".into(),
        },
    };
    let linked = cells
        .query::<identities::LookupIdentity>(Address::Directory, None, linked_identity.clone())
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(linked.account, account);
    assert!(linked.active);

    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Open user menu",
            "--exact",
        ])
        .await;
    browser
        .run(&[
            "find", "role", "menuitem", "click", "--name", "Sign out", "--exact",
        ])
        .await;
    let choice = format!("Continue with {target_name}");
    browser.run(&["wait", "--text", &choice]).await;
    // A stopped/missing connection must reach the embedded chooser's failure
    // state, so the browser can recover through another active sign-in method.
    browser
        .run(&[
            "open",
            &format!("{}/auth/connections/{}/login", h.origin, Uuid::now_v7()),
        ])
        .await;
    browser
        .run(&[
            "wait",
            "--text",
            "This sign-in connection is no longer available. Choose another connection or reload the options.",
        ])
        .await;
    let before_github_login = h.provider.exchanges.load(Ordering::SeqCst);
    browser
        .run(&[
            "find", "role", "link", "click", "--name", &choice, "--exact",
        ])
        .await;
    browser
        .run(&["wait", "button[aria-label='Open user menu']"])
        .await;
    assert_eq!(
        h.provider.exchanges.load(Ordering::SeqCst),
        before_github_login + 1
    );
    // Observe the browser's actual HttpOnly session through its public endpoint;
    // never export cookies or turn a separately logged-in client into UI proof.
    browser
        .run(&[
            "eval",
            &format!("(async () => {{ const response = await fetch('/api/session'); if (!response.ok) throw new Error('session lookup failed'); const session = await response.json(); if (session.account !== '{account}' || session.user?.subject !== '4242') throw new Error('GitHub sign-in changed account'); return true; }})()"),
        ])
        .await;
    browser
        .run(&["open", &format!("{}/team/private/labels", h.origin)])
        .await;
    browser.run(&["wait", "--text", "New label"]).await;
    // Initialization seeds labels; this action must add one without rewriting
    // any existing label records.
    let before_labels = cells
        .query::<ListLabels>(Address::Repository(membership.repository_id), None, ())
        .await
        .unwrap()
        .output;
    assert!(
        before_labels
            .labels
            .iter()
            .all(|label| label.name != "GitHub-linked write")
    );
    browser
        .run(&[
            "find",
            "label",
            "Name",
            "fill",
            "GitHub-linked write",
            "--exact",
        ])
        .await;
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Create label",
            "--exact",
        ])
        .await;
    browser
        .run(&["wait", "--text", "GitHub-linked write"])
        .await;
    browser.run(&["reload"]).await;
    browser
        .run(&["wait", "--text", "GitHub-linked write"])
        .await;
    let labels = cells
        .query::<ListLabels>(Address::Repository(membership.repository_id), None, ())
        .await
        .unwrap()
        .output;
    assert_eq!(labels.labels.len(), before_labels.labels.len() + 1);
    let created_label = labels
        .labels
        .iter()
        .find(|label| label.name == "GitHub-linked write")
        .unwrap();
    assert_eq!(created_label.version, 1);
    assert_eq!(created_label.color, "0969da");
    assert_eq!(created_label.description, None);
    assert_eq!(
        labels
            .labels
            .iter()
            .filter(|label| label.number != created_label.number)
            .cloned()
            .collect::<Vec<_>>(),
        before_labels.labels
    );
    assert_eq!(
        cells
            .query::<identities::LookupIdentity>(Address::Directory, None, linked_identity)
            .await
            .unwrap()
            .output,
        Some(linked)
    );
    assert_eq!(
        cells
            .query::<GetActor>(Address::Directory, None, account)
            .await
            .unwrap()
            .output,
        Some(profile)
    );
    assert_eq!(
        catalog.membership("team", "private").await.unwrap(),
        membership
    );
    drop(browser);
    h.close().await;
}
