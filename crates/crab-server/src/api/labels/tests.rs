use crate::test_support::http::Harness;
use axum::http::StatusCode;
use axum::http::header;
use serde_json::Value;
use serde_json::json;

const LABELS: &str = "/api/repos/team/private/labels";
const ISSUES: &str = "/api/repos/team/private/issues";

fn nonce(id: usize) -> String {
    format!("00000000-0000-4000-8001-{id:012}")
}

async fn write(
    h: &Harness,
    cookie: &str,
    method: &str,
    path: &str,
    body: Value,
) -> (StatusCode, Option<Value>) {
    let session = h.json("/api/session", cookie).await;
    let response = h
        .http
        .request(method.parse().unwrap(), format!("{}{path}", h.origin))
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, &h.origin)
        .header("x-csrf-token", session["csrf"].as_str().unwrap())
        .header(
            "x-crab-repository-id",
            h.server.repositories.values()[0].id.to_string(),
        )
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    let body = (!bytes.is_empty()).then(|| serde_json::from_slice(&bytes).unwrap());
    (status, body)
}

#[tokio::test]
async fn repository_labels_are_durable_assignable_and_tombstoned() {
    let h = Harness::new(false).await;
    let alice = h.login().await;
    let request = json!({
        "request_id": nonce(1),
        "name": "triage",
        "color": "0E8A16",
        "description": "Needs initial review"
    });
    let (status, body) = write(&h, &alice, "POST", LABELS, request.clone()).await;
    assert_eq!(status, StatusCode::CREATED);
    let original = body.unwrap();
    let id = original["id"].as_u64().unwrap();
    assert_eq!(original["color"], "0e8a16");

    let path = format!("{LABELS}/{id}");
    let (status, body) = write(
        &h,
        &alice,
        "PATCH",
        &path,
        json!({"version":1,"name":"kind/triage","color":"b60205","description":"Confirmed triage"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let edited = body.unwrap();
    assert_eq!(edited["version"], 2);
    assert_eq!(
        write(&h, &alice, "POST", LABELS, request.clone()).await.1,
        Some(edited.clone())
    );
    assert_eq!(
        write(
            &h,
            &alice,
            "POST",
            LABELS,
            json!({"request_id":nonce(2),"name":"KIND/TRIAGE","color":"ffffff","description":null})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );

    let issue = write(
        &h,
        &alice,
        "POST",
        ISSUES,
        json!({"request_id":nonce(3),"title":"Label this report","body":"Details"}),
    )
    .await
    .1
    .unwrap();
    let issue_path = format!("{ISSUES}/{}", issue["number"]);
    let (status, assigned) = write(
        &h,
        &alice,
        "PATCH",
        &issue_path,
        json!({"version":1,"label_ids":[id]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(assigned.unwrap()["labels"][0]["name"], "kind/triage");
    for invalid in [vec![id, id], vec![id + 1_000]] {
        assert_eq!(
            write(
                &h,
                &alice,
                "PATCH",
                &issue_path,
                json!({"version":2,"label_ids":invalid})
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        write(&h, &alice, "DELETE", &path, json!({"version":1}))
            .await
            .0,
        StatusCode::CONFLICT
    );

    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    assert_eq!(h.json(LABELS, &bob).await["can_manage"], false);
    assert_eq!(
        write(
            &h,
            &bob,
            "PATCH",
            &issue_path,
            json!({"version":2,"label_ids":[]})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        write(
            &h,
            &bob,
            "POST",
            LABELS,
            json!({"request_id":nonce(4),"name":"denied","color":"ffffff","description":null})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );

    *h.provider.mode.lock().await = String::new();
    assert_eq!(
        write(&h, &alice, "DELETE", &path, json!({"version":2}))
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        write(&h, &alice, "DELETE", &path, json!({"version":2}))
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert!(
        h.json(&issue_path, &alice).await["labels"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        write(&h, &alice, "POST", LABELS, request).await.0,
        StatusCode::NOT_FOUND
    );
    let items = h.json(LABELS, &alice).await["items"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(items.len(), crate::cells::repository::DEFAULT_LABELS.len());
    assert!(items.iter().all(|item| item["id"] != id));
    h.close().await;
}

#[tokio::test]
async fn new_repository_seeds_deletable_and_recreatable_default_labels() {
    let local = Harness::local().await;
    let local_catalog = local.json(LABELS, "").await;
    assert_eq!(local_catalog["can_manage"], true);
    assert_eq!(local_catalog["can_delete"], true);
    assert_eq!(
        local_catalog["items"].as_array().unwrap().len(),
        crate::cells::repository::DEFAULT_LABELS.len()
    );
    local.close().await;

    let h = Harness::new(false).await;
    let alice = h.login().await;
    let initial = h.json(LABELS, &alice).await;
    let items = initial["items"].as_array().unwrap();
    assert_eq!(items.len(), crate::cells::repository::DEFAULT_LABELS.len());
    for (index, (actual, expected)) in items
        .iter()
        .zip(crate::cells::repository::DEFAULT_LABELS.iter())
        .enumerate()
    {
        assert_eq!(actual["id"], index as u64 + 1);
        assert_eq!(actual["name"], expected.name);
        assert_eq!(actual["color"], expected.color);
        assert_eq!(actual["description"], expected.description);
        assert_eq!(actual["version"], 1);
    }

    let enhancement = items
        .iter()
        .find(|item| item["name"] == "enhancement")
        .unwrap();
    let (status, updated) = write(
        &h,
        &alice,
        "PATCH",
        &format!("{LABELS}/{}", enhancement["id"]),
        json!({"version":1,"name":"enhancement","color":"0052cc","description":"Feature request"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let updated = updated.unwrap();
    assert_eq!(updated["version"], 2);
    assert_eq!(updated["color"], "0052cc");

    let bug = items.iter().find(|item| item["name"] == "bug").unwrap();
    let bug_id = bug["id"].as_u64().unwrap();
    let issue = write(
        &h,
        &alice,
        "POST",
        ISSUES,
        json!({"request_id":nonce(10),"title":"Bug report","body":"Details"}),
    )
    .await
    .1
    .unwrap();
    let issue_path = format!("{ISSUES}/{}", issue["number"]);
    assert_eq!(
        write(
            &h,
            &alice,
            "PATCH",
            &issue_path,
            json!({"version":1,"label_ids":[bug_id]})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        write(
            &h,
            &alice,
            "DELETE",
            &format!("{LABELS}/{bug_id}"),
            json!({"version":bug["version"]})
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert!(
        h.json(&issue_path, &alice).await["labels"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let (status, recreated) = write(
        &h,
        &alice,
        "POST",
        LABELS,
        json!({"request_id":nonce(11),"name":"bug","color":"b60205","description":"Recreated"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let recreated = recreated.unwrap();
    assert!(recreated["id"].as_u64().unwrap() > bug_id);
    assert_eq!(recreated["version"], 1);

    for item in h.json(LABELS, &alice).await["items"].as_array().unwrap() {
        assert_eq!(
            write(
                &h,
                &alice,
                "DELETE",
                &format!("{LABELS}/{}", item["id"]),
                json!({"version":item["version"]})
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );
    }
    assert!(
        h.json(LABELS, &alice).await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    h.close().await;
}
