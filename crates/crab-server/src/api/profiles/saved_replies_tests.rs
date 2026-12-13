use crate::tests::http::Harness;
use axum::http::{StatusCode, header};
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

const ROUTE: &str = "/api/profile/saved-replies";

#[tokio::test]
async fn versioned_replies_are_private_and_survive_profile_changes() {
    let h = Harness::new(false).await;
    let alice = h.login().await;
    let id = Uuid::now_v7();
    let path = format!("{ROUTE}/{id}");
    let create = json!({"version":0,"title":"Triage","body":"Thanks, %cursor%!"});
    assert_eq!(
        h.http
            .put(format!("{}{path}", h.origin))
            .header(header::COOKIE, &alice)
            .json(&create)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let created: Value = h
        .write(Method::PUT, &path, &alice, create.clone())
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        created,
        json!({"id":id,"version":1,"title":"Triage","body":"Thanks, %cursor%!"})
    );
    let edit = json!({"version":1,"title":"Triage","body":"Thanks for the report!"});
    let edited: Value = h
        .write(Method::PUT, &path, &alice, edit.clone())
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(edited["version"], 2);
    assert_eq!(
        h.write(Method::PUT, &path, &alice, edit)
            .await
            .json::<Value>()
            .await
            .unwrap(),
        edited
    );
    assert_eq!(
        h.write(
            Method::PUT,
            &path,
            &alice,
            json!({"version":1,"title":"Conflict","body":"Different"})
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    for (method, body) in [
        (
            Method::POST,
            json!({"request_id":Uuid::now_v7(),"handle":"alice","name":"Alice"}),
        ),
        (
            Method::PATCH,
            json!({"version":1,"handle":"alice-renamed","name":"Alice"}),
        ),
    ] {
        h.write(method, "/api/profile", &alice, body)
            .await
            .error_for_status()
            .unwrap();
    }
    let second_session = h.login().await;
    assert_eq!(
        h.json(ROUTE, &second_session).await,
        json!({"items":[edited]})
    );
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    assert_eq!(h.json(ROUTE, &bob).await, json!({"items":[]}));
    assert_eq!(
        h.write(Method::DELETE, &path, &bob, json!({"version":2}))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    for version in [2, 2] {
        assert!(
            h.write(Method::DELETE, &path, &alice, json!({"version":version}))
                .await
                .status()
                .is_success()
        );
    }
    assert_eq!(
        h.write(Method::PUT, &path, &alice, create).await.status(),
        StatusCode::CONFLICT
    );
    assert_eq!(h.json(ROUTE, &alice).await, json!({"items":[]}));
    h.close().await;
}
