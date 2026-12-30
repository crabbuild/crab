use axum::http::{StatusCode, header};
use reqwest::Method;
use serde_json::{Value, json};

use crate::tests::http::{Harness, browser::Browser};

const STAR: &str = "/api/repos/team/private/star";

async fn set(h: &Harness, cookie: &str, starred: bool, version: u64) -> Value {
    h.write(
        Method::PUT,
        STAR,
        cookie,
        json!({"starred":starred,"version":version}),
    )
    .await
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_stars_count_distinct_readers_and_fence_stale_choices() {
    let h = Harness::new(false).await;
    let alice = h.login().await;
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let (first, second) = tokio::join!(set(&h, &alice, true, 0), set(&h, &bob, true, 0));
    assert_eq!(first["starred"], true);
    assert_eq!(second["starred"], true);
    assert_eq!(
        set(&h, &alice, true, 0).await,
        json!({"count":2,"starred":true,"version":1})
    );
    assert_eq!(
        set(&h, &alice, false, 1).await,
        json!({"count":1,"starred":false,"version":2})
    );
    assert_eq!(
        h.write(
            Method::PUT,
            STAR,
            &alice,
            json!({"starred":true,"version":1})
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        h.json(STAR, &bob).await,
        json!({"count":1,"starred":true,"version":1})
    );
    *h.provider.mode.lock().await = "outsider".into();
    let outsider = h.login().await;
    assert_eq!(
        h.http
            .get(format!("{}{STAR}", h.origin))
            .header(header::COOKIE, outsider)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn public_stars_and_watches_require_a_session_and_survive_archive() {
    let store =
        crab_storage::Store::new(std::sync::Arc::new(object_store::memory::InMemory::new()));
    let h = Harness::new_with_store_and_prefix(false, false, store, "public-stars").await;
    h.initialize_directory().await;
    let alice = h.login().await;
    h.choose_username(&alice, "alice").await;
    let created = h.write(Method::POST, "/api/repos/creation", &alice,
        json!({"request_id":uuid::Uuid::now_v7(),"name":"library","description":"","visibility":"public"}))
        .await.error_for_status().unwrap().json::<Value>().await.unwrap();
    let id = created["id"].as_str().unwrap();
    let path = "/api/repos/alice/library/star";
    *h.provider.mode.lock().await = "outsider".into();
    let outsider = h.login().await;
    let write = async |cookie: &str, path: &str, body: Value| {
        let session = h.json("/api/session", cookie).await;
        h.http
            .put(format!("{}{path}", h.origin))
            .header(header::COOKIE, cookie)
            .header(header::ORIGIN, &h.origin)
            .header("x-csrf-token", session["csrf"].as_str().unwrap())
            .header("x-crab-repository-id", id)
            .json(&body)
            .send()
            .await
            .unwrap()
    };
    assert_eq!(
        h.http
            .put(format!("{}{path}", h.origin))
            .json(&json!({"starred":true,"version":0}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        write(&outsider, path, json!({"starred":true,"version":0}))
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        h.json(path, "").await,
        json!({"count":1,"starred":false,"version":0})
    );
    let subscription = "/api/repos/alice/library/subscription";
    assert_eq!(h.json(subscription, &outsider).await["mode"], "direct");
    assert_eq!(
        write(
            &outsider,
            subscription,
            json!({"mode":"issues","version":0})
        )
        .await
        .status(),
        StatusCode::OK
    );
    let session = h.json("/api/session", &alice).await;
    h.http
        .post(format!("{}/api/repos/alice/library/issues", h.origin))
        .header(header::COOKIE, &alice)
        .header(header::ORIGIN, &h.origin)
        .header("x-csrf-token", session["csrf"].as_str().unwrap())
        .header("x-crab-repository-id", id)
        .json(&json!({"request_id":uuid::Uuid::now_v7(),"title":"Public watch delivery","body":""}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    h.deliver_notifications("alice", "library").await;
    assert_eq!(
        h.json("/api/notifications", &outsider).await["items"][0]["title"],
        "Public watch delivery"
    );
    assert_eq!(
        h.json("/api/notifications/watched", &outsider).await["items"][0]["repository"]["name"],
        "library"
    );
    let visibility = format!("/api/repositories/{id}/visibility");
    // Public creation publishes its first visibility revision before serving.
    let visibility_state = h.json(&visibility, &alice).await;
    let private_setting: Value = write(
        &alice,
        &visibility,
        json!({"value":"private","version":visibility_state["setting"]["version"],"confirmation":"alice/library"}),
    )
    .await
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(
        h.json("/api/notifications", &outsider).await["items"],
        json!([])
    );
    assert_eq!(
        h.json("/api/notifications/watched", &outsider).await["items"],
        json!([])
    );
    write(
        &alice,
        &visibility,
        json!({"value":"public","version":private_setting["version"],"confirmation":"alice/library"}),
    )
    .await
    .error_for_status()
    .unwrap();
    assert_eq!(
        write(
            &alice,
            "/api/repos/alice/library/settings/archive",
            json!({"archived":true,"expected_version":0,"repository":"alice/library"})
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        write(&outsider, path, json!({"starred":false,"version":1}))
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(h.json(path, "").await["count"], 0);
    h.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_session_can_star_without_a_browser_profile() {
    let h = Harness::local().await;
    assert!(h.json("/api/session", "").await["user"].is_null());
    assert_eq!(
        set(&h, "", true, 0).await,
        json!({"count":1,"starred":true,"version":1})
    );
    h.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires agent-browser and built embedded UI; isolated real OIDC and native Cells"]
async fn embedded_browser_stars_watches_and_opens_security_settings() {
    let h = Harness::new(false).await;
    h.server
        .catalog()
        .unwrap()
        .mark_cell_ready(h.server.repositories.values()[0].id)
        .await
        .unwrap();
    let alice = h.login().await;
    let browser = Browser::new("repository-actions");
    browser
        .run(&["open", &format!("{}/team/private/issues", h.origin)])
        .await;
    browser.sign_in().await;
    // Star and Watch are on the Code tab only.
    browser.run(&["wait", "nav[aria-label='Repository']"]).await;
    browser
        .run(&["find", "role", "link", "click", "--name", "Code", "--exact"])
        .await;
    browser
        .run(&["wait", "[aria-label='Star repository']:not([disabled])"])
        .await;
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Star repository",
            "--exact",
        ])
        .await;
    browser
        .run(&["wait", "[aria-label='Unstar repository']"])
        .await;
    assert_eq!(h.json(STAR, &alice).await["count"], 1);
    browser.run(&["reload"]).await;
    browser
        .run(&["wait", "[aria-label='Unstar repository']"])
        .await;
    browser
        .run(&[
            "find", "role", "button", "click", "--name", "Watch", "--exact",
        ])
        .await;
    browser
        .choose_select("[role='dialog'] [role='combobox']", "issues")
        .await;
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Save preference",
            "--exact",
        ])
        .await;
    browser
        .run(&["wait", "--fn", "!document.querySelector('[role=dialog]')"])
        .await;
    assert_eq!(
        h.json("/api/repos/team/private/subscription", &alice).await["mode"],
        "issues"
    );
    browser
        .run(&["wait", "a[href='/team/private/settings']"])
        .await;
    browser
        .run(&[
            "find", "role", "link", "click", "--name", "Settings", "--exact",
        ])
        .await;
    browser
        .run(&["wait", "a[href='/team/private/settings/security']"])
        .await;
    browser
        .run(&[
            "find", "role", "link", "click", "--name", "Security", "--exact",
        ])
        .await;
    browser
        .run(&[
            "wait",
            "--text",
            "Crab does not run security scans automatically.",
        ])
        .await;
    for width in ["1740", "375"] {
        browser.run(&["set", "viewport", width, "900"]).await;
        browser
            .run(&[
                "wait",
                "--fn",
                "document.documentElement.scrollWidth === innerWidth",
            ])
            .await;
    }
    browser
        .run(&["find", "role", "link", "click", "--name", "Code", "--exact"])
        .await;
    browser
        .run(&["wait", "[aria-label='Unstar repository']:not([disabled])"])
        .await;
    browser
        .run(&[
            "find",
            "role",
            "button",
            "click",
            "--name",
            "Unstar repository",
            "--exact",
        ])
        .await;
    browser
        .run(&["wait", "[aria-label='Star repository']"])
        .await;
    assert_eq!(h.json(STAR, &alice).await["count"], 0);
    h.close().await;
}
