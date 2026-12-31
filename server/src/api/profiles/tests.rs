use crate::{cells::Address, tests::http::Harness};
use axum::http::{StatusCode, header};
use reqwest::Method;
use serde_json::{Value, json};

#[tokio::test]
async fn profile_photo_accepts_only_fixed_pixels_and_can_be_removed() {
    let h = Harness::new(false).await;
    h.initialize_directory().await;
    let alice = h.login().await;
    h.write(Method::POST, "/api/profile", &alice, registration("alice"))
        .await
        .error_for_status()
        .unwrap();
    let route = "/api/profile/photo";
    assert!(
        h.write(Method::PUT, route, &alice, json!({}))
            .await
            .status()
            .is_client_error()
    );
    for bad in [
        "https://example.org/avatar",
        &"!".repeat(6400),
        &"AAAA".repeat(1599),
    ] {
        assert_eq!(
            h.write(Method::PUT, route, &alice, json!({"rgb":bad}))
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    for rgb in [Some("AAEC".repeat(1600)), None] {
        let body = json!({"rgb":rgb});
        h.write(Method::PUT, route, &alice, body.clone())
            .await
            .error_for_status()
            .unwrap();
        assert_eq!(h.json(route, &alice).await, body);
    }
    h.close().await;
}

fn registration(handle: &str) -> Value {
    json!({"request_id":uuid::Uuid::now_v7(),"handle":handle,"name":"Alice 🦀"})
}

#[tokio::test]
async fn github_profile_can_choose_and_later_rename_its_suggested_handle() {
    let h = Harness::new_github().await;
    h.initialize_directory().await;
    let cookie = h.login().await;
    assert_eq!(
        h.json("/api/profile", &cookie).await,
        json!({"profile":null,"suggested_handle":"octocat"})
    );
    let created = h
        .write(
            Method::POST,
            "/api/profile",
            &cookie,
            registration("crab-cat"),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let saved: Value = created.json().await.unwrap();
    assert_eq!(
        h.json("/api/profile", &cookie).await,
        json!({"profile":saved})
    );
    let updated = h
        .write(
            Method::PATCH,
            "/api/profile",
            &cookie,
            json!({"version":saved["version"],"handle":"renamed-cat","name":saved["name"]}),
        )
        .await;
    assert_eq!(updated.status(), StatusCode::OK);
    let changed: Value = updated.json().await.unwrap();
    assert_eq!(changed["id"], saved["id"]);
    assert_eq!(changed["handle"], "renamed-cat");
    assert_eq!(
        h.json("/api/profile", &cookie).await,
        json!({"profile":changed})
    );
    h.close().await;
}

#[tokio::test]
async fn profiles_require_preparation_session_and_csrf_and_expose_only_public_fields() {
    let h = Harness::new_unprepared(false).await;
    let alice = h.login_with_pending_account_audit().await;
    let response = h
        .http
        .get(format!("{}/api/profile", h.origin))
        .header(header::COOKIE, &alice)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        response.json::<Value>().await.unwrap()["error"]["code"],
        "directory_unavailable"
    );
    h.server
        .cells()
        .unwrap()
        .initialize(Address::Directory)
        .await
        .unwrap();
    assert_eq!(
        h.json("/api/profile", &alice).await,
        json!({"profile":null})
    );
    h.drain_account_audit().await;
    let input = registration("alice");
    let csrf_missing = h
        .http
        .post(format!("{}/api/profile", h.origin))
        .header(header::COOKIE, &alice)
        .json(&input)
        .send()
        .await
        .unwrap();
    assert_eq!(csrf_missing.status(), StatusCode::FORBIDDEN);
    let created = h
        .write(Method::POST, "/api/profile", &alice, input.clone())
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let actor: Value = created.json().await.unwrap();
    let mut fields = actor
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>();
    fields.sort_unstable();
    assert_eq!(
        fields,
        [
            "created_at_ms",
            "handle",
            "id",
            "name",
            "updated_at_ms",
            "version"
        ]
    );
    assert_eq!(
        h.write(Method::POST, "/api/profile", &alice, input)
            .await
            .json::<Value>()
            .await
            .unwrap(),
        actor
    );
    let id = actor["id"].as_str().unwrap();
    assert_eq!(h.json(&format!("/api/actors/{id}"), &alice).await, actor);
    for (body, expected) in [
        (
            json!({"request_id":uuid::Uuid::now_v7(),"handle":"Alice","name":"Alice"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"request_id":uuid::Uuid::now_v7(),"handle":"alice","name":"Alice","identity":{"issuer":"https://other.test","subject":"bob"}}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        assert_eq!(
            h.write(Method::POST, "/api/profile", &alice, body)
                .await
                .status(),
            expected
        );
    }
    let token = h
        .write(
            Method::POST,
            "/api/git-token",
            &alice,
            json!({"owner":"team","repository":"private","access":"write"}),
        )
        .await
        .json::<Value>()
        .await
        .unwrap();
    for path in ["/api/profile".to_string(), format!("/api/actors/{id}")] {
        let response = h
            .http
            .get(format!("{}{path}", h.origin))
            .basic_auth("crab", token["token"].as_str())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    h.close().await;
}

#[tokio::test]
async fn profiles_keep_actor_ids_on_rename_and_isolate_accounts_conflicts_and_revoked_sessions() {
    let h = Harness::new(false).await;
    h.server
        .cells()
        .unwrap()
        .initialize(Address::Directory)
        .await
        .unwrap();
    let alice = h.login().await;
    let input = registration("alice");
    let created = h
        .write(Method::POST, "/api/profile", &alice, input.clone())
        .await
        .json::<Value>()
        .await
        .unwrap();
    let edit = json!({"version":1,"handle":"alice-renamed","name":"Alice renamed"});
    let changed = h
        .write(Method::PATCH, "/api/profile", &alice, edit.clone())
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(changed["id"], created["id"]);
    assert_eq!(
        h.write(Method::PATCH, "/api/profile", &alice, edit)
            .await
            .json::<Value>()
            .await
            .unwrap(),
        changed
    );
    let newer = h
        .write(
            Method::PATCH,
            "/api/profile",
            &alice,
            json!({"version":2,"handle":"alice-renamed","name":"Newer name"}),
        )
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        h.write(
            Method::PATCH,
            "/api/profile",
            &alice,
            json!({"version":1,"handle":"alice-renamed","name":"Old draft"})
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        h.write(Method::POST, "/api/profile", &alice, input.clone())
            .await
            .json::<Value>()
            .await
            .unwrap(),
        newer
    );
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let mut collision = registration("bob");
    collision["request_id"] = input["request_id"].clone();
    assert_eq!(
        h.write(Method::POST, "/api/profile", &bob, collision)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(h.json("/api/profile", &bob).await, json!({"profile":null}));
    let taken = h
        .write(
            Method::POST,
            "/api/profile",
            &bob,
            registration("alice-renamed"),
        )
        .await;
    assert_eq!(taken.status(), StatusCode::CONFLICT);
    assert_eq!(
        taken.json::<Value>().await.unwrap()["error"]["code"],
        "handle_taken"
    );
    let registered_bob = h
        .write(Method::POST, "/api/profile", &bob, registration("bob"))
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_ne!(registered_bob["id"], created["id"]);
    assert_eq!(h.json("/api/profile", &alice).await["profile"], newer);
    assert_eq!(
        h.write(
            Method::PATCH,
            "/api/profile",
            &bob,
            json!({"id":created["id"],"version":1,"handle":"alice-renamed","name":"Impersonation"})
        )
        .await
        .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let session = h.json("/api/session", &alice).await;
    assert_eq!(
        h.write(Method::POST, "/auth/logout", &alice, json!({}))
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    let response = h
        .http
        .patch(format!("{}/api/profile", h.origin))
        .header(header::COOKIE, &alice)
        .header(header::ORIGIN, &h.origin)
        .header("x-csrf-token", session["csrf"].as_str().unwrap())
        .json(&json!({"version":3,"handle":"alice-renamed","name":"After logout"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        h.json(
            &format!("/api/actors/{}", created["id"].as_str().unwrap()),
            &bob
        )
        .await,
        newer
    );
    h.close().await;
}

#[tokio::test]
async fn avatar_persists_before_and_after_profile_enrollment_and_validates_inputs() {
    let h = Harness::new(false).await;
    h.server
        .cells()
        .unwrap()
        .initialize(Address::Directory)
        .await
        .unwrap();
    let alice = h.login().await;
    assert_eq!(
        h.json("/api/profile/avatar", &alice).await,
        json!({"avatar": null})
    );
    let avatar = json!({
        "variant": "marble",
        "seed": "Maria Mitchell",
        "colors": ["#92A1C6", "#146A7C", "#F0AB3D", "#C271B4", "#C20D90"]
    });
    let saved = h
        .write(
            Method::PUT,
            "/api/profile/avatar",
            &alice,
            json!({"avatar": avatar}),
        )
        .await;
    assert_eq!(saved.status(), StatusCode::OK);
    assert_eq!(
        saved.json::<Value>().await.unwrap(),
        json!({"avatar": avatar})
    );
    assert_eq!(
        h.json("/api/profile", &alice).await,
        json!({"profile": null, "avatar": avatar})
    );

    let created: Value = h
        .write(Method::POST, "/api/profile", &alice, registration("alice"))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(created["avatar"], avatar);
    let id = created["id"].as_str().unwrap();
    assert_eq!(
        h.json(&format!("/api/actors/{id}"), &alice).await["avatar"],
        avatar
    );

    for bad in [
        json!({"avatar": {"variant": "beam", "seed": " ", "colors": ["#112233"]}}),
        json!({"avatar": {"variant": "beam", "seed": "Maria", "colors": []}}),
        json!({"avatar": {"variant": "beam", "seed": "Maria", "colors": ["not-a-color"]}}),
    ] {
        assert_eq!(
            h.write(Method::PUT, "/api/profile/avatar", &alice, bad)
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
    }

    let cleared = h
        .write(
            Method::PUT,
            "/api/profile/avatar",
            &alice,
            json!({"avatar": null}),
        )
        .await;
    assert_eq!(cleared.status(), StatusCode::OK);
    assert_eq!(
        cleared.json::<Value>().await.unwrap(),
        json!({"avatar": null})
    );
    assert!(
        h.json(&format!("/api/actors/{id}"), &alice)
            .await
            .get("avatar")
            .is_none()
    );
    h.close().await;
}

#[tokio::test]
async fn actor_by_handle_resolves_normalized_handles_follows_renames_and_requires_session() {
    let h = Harness::new_github().await;
    h.initialize_directory().await;
    let alice = h.login().await;
    let not_found = h
        .http
        .get(format!("{}/api/actors/by-handle/octocat", h.origin))
        .header(header::COOKIE, &alice)
        .send()
        .await
        .unwrap();
    assert_eq!(not_found.status(), StatusCode::NOT_FOUND);
    let created: Value = h
        .write(
            Method::POST,
            "/api/profile",
            &alice,
            registration("octocat"),
        )
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        h.json("/api/actors/by-handle/OctoCat", &alice).await,
        created
    );
    let renamed: Value = h
        .write(
            Method::PATCH,
            "/api/profile",
            &alice,
            json!({"version": created["version"], "handle": "crab-cat", "name": created["name"]}),
        )
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        h.http
            .get(format!("{}/api/actors/by-handle/octocat", h.origin))
            .header(header::COOKIE, &alice)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        h.json("/api/actors/by-handle/crab-cat", &alice).await,
        renamed
    );
    assert_eq!(
        h.http
            .get(format!("{}/api/actors/by-handle/Bad--Handle", h.origin))
            .header(header::COOKIE, &alice)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let unauthenticated = h
        .http
        .get(format!("{}/api/actors/by-handle/crab-cat", h.origin))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
    let token = h
        .write(
            Method::POST,
            "/api/git-token",
            &alice,
            json!({"owner":"team","repository":"private","access":"write"}),
        )
        .await
        .json::<Value>()
        .await
        .unwrap();
    let pat_response = h
        .http
        .get(format!("{}/api/actors/by-handle/crab-cat", h.origin))
        .basic_auth("crab", token["token"].as_str())
        .send()
        .await
        .unwrap();
    assert_eq!(pat_response.status(), StatusCode::UNAUTHORIZED);
    h.close().await;
}
