use super::*;
use crate::{
    auth::ActorAuthority,
    cells::{
        directory::notifications::email as mail,
        repository::{
            RepositoryActor,
            collaboration::{mentions, watches},
        },
    },
    server::identity_preparation::Preparation,
    tests::http::{Harness, management::request},
};
use axum::http::StatusCode;
use reqwest::Method;
use serde_json::{Value, json};

const CERTIFICATE: &str = "/internal/identities/resources/certificate";
const CONSENT: &str = "/internal/identities/email-consent";

async fn call(h: &Harness, method: &str, path: &str, input: Value) -> Value {
    let (status, body) = request(&h.server, method, path, input).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}
fn aggregate(h: &Harness, actor: Uuid, revision: &Value, action: &str) -> Value {
    json!({"expected_source":resources::source(&h.server).unwrap(),"expected_revision":revision,"actor":actor,"reason":"Recover retained notification delivery","writers_drained":true,"action":action})
}
async fn restart(h: &Harness, actor: Uuid) -> Value {
    let before = call(h, "GET", CERTIFICATE, Value::Null).await;
    call(
        h,
        "PUT",
        CERTIFICATE,
        aggregate(h, actor, &before["revision"], "restart"),
    )
    .await
}
async fn original_email(h: &Harness, key: String) -> Option<Value> {
    h.server
        .cells()
        .unwrap()
        .query::<mail::preparation::tests::ReadOriginal>(Address::Directory, None, key)
        .await
        .unwrap()
        .output
        .map(|raw| serde_json::from_str(&raw).unwrap())
}
async fn original_watch(h: &Harness, repository: Uuid, key: String) -> Option<Value> {
    h.server
        .cells()
        .unwrap()
        .query::<watches::preparation::tests::ReadOriginal>(
            Address::Repository(repository),
            None,
            key,
        )
        .await
        .unwrap()
        .output
}
fn original_client(h: &Harness) -> crate::auth::connections::ClientConfig {
    h.server.auth.as_ref().unwrap().original_client().clone()
}

async fn auth_identity(
    h: &Harness,
    subject: &str,
) -> crate::cells::directory::identities::Identity {
    h.server
        .auth
        .as_ref()
        .unwrap()
        .original_identity(subject)
        .await
        .unwrap()
}
async fn original_consent(h: &Harness, account: Uuid, subject: &str) -> mail::Consent {
    let cells = h.server.cells().unwrap();
    let auth = h.server.auth.as_ref().unwrap();
    let identity = auth_identity(h, subject).await;
    let binding = cells
        .query::<crate::cells::directory::identities::LookupIdentity>(
            Address::Directory,
            None,
            identity.clone(),
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(binding.account, account);
    let progress = cells
        .query::<crate::cells::directory::identities::preparation::Status>(
            Address::Directory,
            None,
            (),
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let current = auth.account_state(account).await.unwrap();
    let provisioning = auth.provisioning_state(&identity).await.unwrap();
    mail::Consent::original(
        &progress,
        binding,
        current.revision,
        provisioning.revision(),
    )
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn private_consent_preparation_refuses_independent_connection_as_original_without_changing_sources()
 {
    let h = Harness::new(false).await;
    let actor = h.account_id("alice-id").await;
    *h.provider.mode.lock().await = "member".into();
    let runtime = h
        .configure_connection(crate::tests::http::distinct_application(original_client(
            &h,
        )))
        .await;
    let cookie = h.login_connection(runtime.connection).await;
    let account: Uuid =
        serde_json::from_value(h.json("/api/session", &cookie).await["account"].clone()).unwrap();
    let cells = h.server.cells().unwrap();
    let qualified = crate::cells::directory::identities::Identity {
        connection: runtime.connection,
        identity: IdentityKey {
            issuer: h.provider.issuer.clone(),
            subject: "bob-id".into(),
        },
    };
    let binding = cells
        .query::<crate::cells::directory::identities::LookupIdentity>(
            Address::Directory,
            None,
            qualified,
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(binding.account, account);
    restart(&h, actor).await;
    let preference = json!({"address":"retained@example.test","enabled":true,"version":9});
    cells
        .command::<mail::preparation::tests::SeedRetained>(
            Address::Directory,
            app::mutation_identity().unwrap(),
            mail::preparation::tests::Raw {
                reset: true,
                account,
                preference: Some(preference.clone()),
                legacy: None,
                job: None,
            },
        )
        .await
        .unwrap();
    let before = call(&h, "GET", CONSENT, Value::Null).await;
    let page = call(&h, "POST", CONSENT, json!({"after":null})).await;
    let progress = cells
        .query::<crate::cells::directory::identities::preparation::Status>(
            Address::Directory,
            None,
            (),
        )
        .await
        .unwrap()
        .output
        .unwrap();
    let input = json!({"source":resources::source(&h.server).unwrap(),"client":mail::client_fingerprint(&original_client(&h)).unwrap(),"actor":actor,"reason":"Qualify retained consent","writers_drained":true,"expected_revision":before["revision"],"expected":page["digest"],"query":page["query"],"mappings":[{"account":account,"consent":{"binding":binding,"source":{"kind":"original","client":mail::client_fingerprint(&original_client(&h)).unwrap(),"preparation":progress.completed_digest().unwrap()},"account_revision":0,"provisioning_revision":0}}]});
    assert_eq!(
        request(&h.server, "PUT", CONSENT, input).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(call(&h, "GET", CONSENT, Value::Null).await, before);
    assert_eq!(
        original_email(&h, format!("notifications/v1/email/preference/{account}")).await,
        Some(preference)
    );
    assert_eq!(
        original_email(&h, format!("notifications/v2/email/consents/{account}")).await,
        None
    );
    assert_eq!(
        original_email(&h, format!("notifications/v3/email/consents/{account}")).await,
        None
    );
    assert!(!h.server.preparation.ready());
    h.close().await;
}

async fn email_step(
    h: &Harness,
    actor: Uuid,
    recipient: Uuid,
    consent: &mail::Consent,
    state: &Value,
) -> Value {
    let page = call(h, "POST", CONSENT, json!({"after":state["after"]})).await;
    let mappings = page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            let owner: Uuid = serde_json::from_value(entry["account"].clone()).unwrap();
            let proof = if owner == recipient {
                Some(consent.clone())
            } else {
                assert!(
                    !entry["enabled"].as_bool().unwrap()
                        || !entry["has_address"].as_bool().unwrap()
                );
                serde_json::from_value(entry["consent"].clone()).unwrap()
            };
            json!({"account":owner,"consent":proof})
        })
        .collect::<Vec<_>>();
    let mail::ConsentSource::Original { client, .. } = &consent.source else {
        panic!("retained consent must have original source")
    };
    let input = json!({"source":resources::source(&h.server).unwrap(),"client":client,"actor":actor,"reason":"Preserve original opt-in and queued email","writers_drained":true,"expected_revision":state["revision"],"expected":page["digest"],"query":page["query"],"mappings":mappings});
    let next = call(h, "PUT", CONSENT, input.clone()).await;
    assert_eq!(call(h, "PUT", CONSENT, input).await, next);
    next
}
async fn watch_step(
    h: &Harness,
    actor: Uuid,
    repository: Uuid,
    recipient: Uuid,
    identity: &IdentityKey,
    sender: &RepositoryActor,
    state: &Value,
) -> Value {
    let path = format!("/internal/identities/repositories/{repository}/watches");
    let query = if state["query"].is_null() {
        json!({"kind":"preferences","after":null})
    } else {
        state["query"].clone()
    };
    let page = call(h, "POST", &path, query).await;
    let mappings = page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            let accounts = if entry["opaque"].as_array().unwrap().is_empty() {
                vec![]
            } else {
                vec![json!({"identity":identity,"account":recipient})]
            };
            let attribution = entry["attribution"].clone();
            let proof = if attribution.is_null() {
                None
            } else {
                assert_eq!(
                    attribution,
                    serde_json::to_value(&sender.attribution).unwrap()
                );
                Some(sender.clone())
            };
            json!({"key":entry["key"],"accounts":accounts,"actor":proof})
        })
        .collect::<Vec<_>>();
    let input = json!({"source":resources::source(&h.server).unwrap(),"actor":actor,"reason":"Preserve retained watch and outbox ownership","writers_drained":true,"expected_revision":state["revision"],"expected":page["digest"],"query":page["query"],"mappings":mappings});
    let next = call(h, "PUT", &path, input.clone()).await;
    assert_eq!(call(h, "PUT", &path, input).await, next);
    next
}

#[tokio::test(flavor = "multi_thread")]
async fn private_preparation_resumes_retained_watch_notice_and_mail_with_original_delivery_ids() {
    let (endpoint, messages, receiver) = crate::server::email::tests::test_provider().await;
    let h = Harness::with_notification_email(false, endpoint).await;
    let alice = h.login().await;
    let actor = h.account_id("alice-id").await;
    *h.provider.mode.lock().await = "member".into();
    *h.provider.claims.lock().await = json!({"email":"bob@example.test","email_verified":true})
        .as_object()
        .unwrap()
        .clone();
    let bob = h.login().await;
    let recipient = h.account_id("bob-id").await;
    h.write(
        Method::POST,
        "/api/profile",
        &bob,
        json!({"request_id":Uuid::now_v7(),"handle":"bob","name":"Bob"}),
    )
    .await
    .error_for_status()
    .unwrap();
    let settings = h.json("/api/notifications/email", &bob).await;
    h.write(
        Method::PUT,
        "/api/notifications/email",
        &bob,
        json!({"enabled":true,"version":settings["version"]}),
    )
    .await
    .error_for_status()
    .unwrap();
    let issue:Value=h.write(Method::POST,"/api/repos/team/private/issues",&alice,json!({"request_id":Uuid::now_v7(),"title":"Retain the delivery identity","body":"Please review, @bob."})).await.error_for_status().unwrap().json().await.unwrap();
    let repo = h.server.repositories.values()[0].clone();
    let cells = h.server.cells().unwrap();
    let pending = cells
        .query::<mentions::Pending>(Address::Repository(repo.id), None, ())
        .await
        .unwrap()
        .output;
    let event = pending
        .discussions
        .into_iter()
        .find(|event| !event.current.is_empty() && event.follow.is_some())
        .unwrap();
    assert_eq!(
        event.target,
        crate::cells::repository::collaboration::Target::Issue {
            number: issue["number"].as_u64().unwrap()
        }
    );
    let sender = RepositoryActor {
        authority: event.authority,
        attribution: event.actor.clone(),
    };
    assert_eq!(sender.authority, ActorAuthority::Account { account: actor });
    h.deliver_notifications("team", "private").await;
    let first = h.json("/api/notifications", &bob).await;
    assert_eq!(first["items"][0]["updated"]["id"], json!(event.id));
    let mail_key = format!("notifications/v1/email/jobs/{recipient}/{}", event.id);
    let preference_key = format!("notifications/v1/email/preference/{recipient}");
    let original_job = original_email(&h, mail_key.clone()).await.unwrap();
    let preference = original_email(&h, preference_key.clone()).await.unwrap();
    let checkpoint = restart(&h, actor).await;
    cells
        .command::<mail::preparation::tests::SeedRetained>(
            Address::Directory,
            app::mutation_identity().unwrap(),
            mail::preparation::tests::Raw {
                reset: true,
                account: recipient,
                preference: Some(preference.clone()),
                legacy: Some(mail::preparation::LegacyConsent {
                    client: mail::client_fingerprint(&original_client(&h)).unwrap(),
                    identity: IdentityKey {
                        issuer: h.provider.issuer.clone(),
                        subject: "bob-id".into(),
                    },
                }),
                job: None,
            },
        )
        .await
        .unwrap();
    let identity = IdentityKey {
        issuer: h.provider.issuer.clone(),
        subject: "bob-id".into(),
    };
    let consent = original_consent(&h, recipient, "bob-id").await;
    let mut old_hash = blake3::Hasher::new_derive_key("crab repository notification account v1");
    old_hash.update(identity.issuer.as_bytes());
    old_hash.update(b"\0");
    old_hash.update(identity.subject.as_bytes());
    let watch_key = format!(
        "collaboration/v2/watches/preferences/{}",
        old_hash.finalize().to_hex()
    );
    let watch_preference =
        json!({"preference":{"mode":"direct","version":7},"issues_after":null,"pulls_after":null});
    let follow = event.follow.unwrap();
    let tail = format!("{:016x}/{:032x}", !follow.activity, !follow.event.as_u128());
    let retained_key = format!("collaboration/v2/watches/follow-outbox/{tail}");
    let current_key = format!("collaboration/v3/watches/follow-outbox/{tail}");
    let marker = format!(
        "collaboration/v2/watches/discussions/{}/pending-follows/{tail}",
        event.target.subject().key()
    );
    let mut retained = serde_json::to_value(&event).unwrap();
    retained.as_object_mut().unwrap().remove("authority");
    retained["reviewers"] = json!([]);
    retained["assignees"] = json!([]);
    cells
        .command::<watches::preparation::tests::SeedRetained>(
            Address::Repository(repo.id),
            app::mutation_identity().unwrap(),
            watches::preparation::tests::Raw {
                reset: true,
                records: vec![
                    (current_key, Value::Null),
                    (watch_key.clone(), watch_preference.clone()),
                    (retained_key.clone(), retained.clone()),
                    (marker.clone(), json!(follow.activity)),
                ],
            },
        )
        .await
        .unwrap();
    let mut email = call(&h, "GET", CONSENT, Value::Null).await;
    email = email_step(&h, actor, recipient, &consent, &email).await;
    let watch_path = format!("/internal/identities/repositories/{}/watches", repo.id);
    let mut watch = call(&h, "GET", &watch_path, Value::Null).await;
    watch = watch_step(&h, actor, repo.id, recipient, &identity, &sender, &watch).await;
    assert!(!email["complete"].as_bool().unwrap() && !watch["complete"].as_bool().unwrap());
    assert!(
        !crate::server::email::deliver_next(&h.server, &cells, h.server.email.as_ref().unwrap())
            .await
            .unwrap()
    );
    crate::server::mentions::drain_repository(&h.server, &repo)
        .await
        .unwrap();
    assert!(messages.lock().await.is_empty());
    assert!(matches!(
        cells
            .command::<mail::ClaimMail>(Address::Directory, app::mutation_identity().unwrap(), ())
            .await,
        Err(crate::cells::Error::SchemaUnavailable)
    ));
    assert_eq!(
        original_email(&h, mail_key.clone()).await,
        Some(original_job.clone())
    );
    assert_eq!(
        request(
            &h.server,
            "PUT",
            CERTIFICATE,
            aggregate(&h, actor, &checkpoint["revision"], "advance")
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let restored = Preparation::new(true, true, true, false);
    restored.refresh(&h.server).await;
    assert!(!restored.ready());
    for _ in 0..8 {
        if email["complete"] == true {
            break;
        }
        email = email_step(&h, actor, recipient, &consent, &email).await;
    }
    assert_eq!(email["complete"], true);
    for _ in 0..32 {
        if watch["complete"] == true {
            break;
        }
        watch = watch_step(&h, actor, repo.id, recipient, &identity, &sender, &watch).await;
    }
    assert_eq!(watch["complete"], true);
    let mut certificate = call(&h, "GET", CERTIFICATE, Value::Null).await;
    for _ in 0..4 {
        if certificate["phase"]["state"] == "complete" {
            break;
        }
        certificate = call(
            &h,
            "PUT",
            CERTIFICATE,
            aggregate(&h, actor, &certificate["revision"], "advance"),
        )
        .await;
    }
    assert_eq!(certificate["phase"]["state"], "complete");
    assert!(h.server.preparation.ready());
    assert_eq!(original_email(&h, preference_key).await, Some(preference));
    assert_eq!(
        original_email(&h, mail_key.clone()).await,
        Some(original_job)
    );
    assert_eq!(
        original_watch(&h, repo.id, watch_key).await,
        Some(watch_preference)
    );
    assert_eq!(
        original_watch(&h, repo.id, retained_key.clone()).await,
        Some(retained.clone())
    );
    crate::server::mentions::drain_repository(&h.server, &repo)
        .await
        .unwrap();
    let inbox = h.json("/api/notifications", &bob).await;
    assert_eq!(inbox["items"].as_array().unwrap().len(), 1);
    assert_eq!(inbox["items"][0]["updated"]["id"], json!(event.id));
    assert!(
        crate::server::email::deliver_next(&h.server, &cells, h.server.email.as_ref().unwrap())
            .await
            .unwrap()
    );
    assert!(
        !crate::server::email::deliver_next(&h.server, &cells, h.server.email.as_ref().unwrap())
            .await
            .unwrap()
    );
    let sent = messages.lock().await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, format!("crab-notice/{recipient}/{}", event.id));
    drop(sent);
    assert_eq!(original_email(&h, mail_key).await, None);
    assert_eq!(
        original_watch(&h, repo.id, retained_key).await,
        Some(retained)
    );
    assert_eq!(
        original_watch(&h, repo.id, marker).await,
        Some(json!(follow.activity))
    );
    receiver.abort();
    h.close().await;
}
