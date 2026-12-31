use super::*;
use crate::{
    cells::directory::notifications::{
        Access, Deliver, Delivery, HandlesAt, Notice, Recipient, ResolveHandlesAt,
    },
    tests::http::Harness,
};
use axum::http::StatusCode;
use reqwest::Method;
use serde_json::{Value, json};

#[tokio::test]
async fn notices_are_private_mark_read_is_idempotent_and_revocation_hides_source() {
    let h = Harness::new(false).await;
    let alice = h.login().await;
    h.write(
        Method::POST,
        "/api/repos/team/private/issues",
        &alice,
        json!({"request_id": Uuid::now_v7(), "title": "Issue mentioned", "body": ""}),
    )
    .await
    .error_for_status()
    .unwrap();
    *h.provider.mode.lock().await = "member".into();
    let bob = h.login().await;
    let profile: Value = h
        .write(
            Method::POST,
            "/api/profile",
            &bob,
            json!({"request_id": Uuid::now_v7(), "handle": "bob", "name": "Bob"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let actor = serde_json::from_value::<Uuid>(profile["id"].clone()).unwrap();
    let updated = profile["updated_at_ms"].as_u64().unwrap();
    let client = h.server.cells().unwrap();
    for (before_ms, expected) in [(updated, None), (updated + 1, Some(actor))] {
        let resolved = client
            .query::<ResolveHandlesAt>(
                Address::Directory,
                None,
                HandlesAt {
                    names: vec!["bob".into(), "missing".into()],
                    before_ms,
                },
            )
            .await
            .unwrap()
            .output;
        assert_eq!(resolved, vec![expected, None]);
    }
    let repo = h.server.repositories.values()[0].clone();
    let notice = Notice {
        id: Uuid::now_v7(),
        repository: repo.id,
        target: Target::Issue { number: 1 }.into(),
        created_at_ms: 100,
        sender: "Alice".into(),
    };
    let mut delivery = Delivery {
        email: false,
        notice: notice.clone(),
        recipients: vec![Recipient {
            actor,
            reason: Reason::Mention,
            access: Access::Direct,
        }],
    };
    let put_read = format!("/api/notifications/{}/state", notice.thread_id());
    let expected =
        json!({"repository_id":repo.id,"expected":notice.position(),"action":{"read":true}});
    for (attempt, access) in [Access::Direct, Access::Group, Access::Direct]
        .into_iter()
        .enumerate()
    {
        delivery.recipients[0].access = access;
        client
            .command::<Deliver>(
                Address::Directory,
                app::mutation_identity().unwrap(),
                delivery.clone(),
            )
            .await
            .unwrap();
        assert_eq!(
            h.json("/api/notifications", &alice).await,
            json!({"items": [], "next": null})
        );
        assert_eq!(
            h.json("/api/notifications/unread", &bob).await,
            json!({"unread": attempt == 0})
        );
        let items = h.json("/api/notifications", &bob).await;
        assert_eq!(
            items,
            json!({"next": null, "items": [{
                "id": notice.thread_id(), "repository": {"id":repo.id, "owner": "team", "name": "private"},
                "subject": {"kind":"issue","number":1},
                "title": "Issue mentioned",
                "href": format!("/team/private/issues/1?repository_id={}", repo.id),
                "sender": "Alice", "reason": "mention", "read": attempt > 0, "saved": false, "done": false,
                "updated": notice.position()
            }]})
        );
        assert_eq!(
            h.write(Method::PUT, &put_read, &bob, expected.clone())
                .await
                .status(),
            StatusCode::OK
        );
    }
    delivery.notice = Notice {
        id: Uuid::now_v7(),
        target: Target::IssueComment {
            issue: 1,
            number: 9,
        }
        .into(),
        created_at_ms: 101,
        ..notice
    };
    delivery.recipients[0].reason = Reason::Subscribed;
    client
        .command::<Deliver>(
            Address::Directory,
            app::mutation_identity().unwrap(),
            delivery.clone(),
        )
        .await
        .unwrap();
    assert_eq!(
        h.write(Method::PUT, &put_read, &bob, expected)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let row = h
        .json("/api/notifications?reason=mention&unread=true", &bob)
        .await;
    let [item] = row["items"].as_array().unwrap().as_slice() else {
        panic!("a new update must leave one unread conversation");
    };
    assert_eq!(item["id"], json!(delivery.notice.thread_id()));
    assert_eq!(item["updated"], json!(delivery.notice.position()));
    assert!(item["href"].as_str().unwrap().ends_with("#issuecomment-9"));
    let before_update = format!("/api/notifications?before=101:{}", delivery.notice.id);
    assert_eq!(h.json(&before_update, &bob).await["items"], json!([]));
    assert_eq!(
        h.write(
            Method::PUT,
            &put_read,
            &bob,
            json!({"repository_id":repo.id,"expected":item["updated"],"action":{"read":true}})
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        h.json("/api/notifications/unread", &bob).await,
        json!({"unread":false})
    );

    let mut members = repo.config.members.clone();
    members.retain(|member| member.subject != "bob-id");
    h.server
        .catalog()
        .unwrap()
        .set_members("team", "private", members, true)
        .await
        .unwrap();
    assert_eq!(
        h.json("/api/notifications", &bob).await,
        json!({"items": [], "next": null})
    );
    h.close().await;
}
