use super::super::{Identity, Session, key, now_epoch};
use crate::{
    RepositoryAccess, app,
    cells::repository::{
        self,
        actors::{
            preparation as native,
            tests::{Edit, EditFixture, InspectRetained},
        },
    },
    server::identity_preparation::resources,
    tests::http::{Harness, management::request},
};
use axum::http::{HeaderMap, StatusCode, header};
use reqwest::Method;
use serde_json::{Value, json};
use std::sync::{Arc, atomic::AtomicBool};
use uuid::Uuid;

const INVENTORY: &str = "/internal/identities/resources/certificate";
const REASON: &str = "Review retained repository owners through the original login client";
async fn alias_session(h: &Harness, account: Uuid, identity: Identity) -> String {
    let token = "retained-owner-http-alias";
    let auth = h.server.auth.as_ref().unwrap();
    auth.store_session(Arc::new(Session {
        account,
        identity,
        groups: vec![],
        csrf: "retained-alias-csrf".into(),
        expires_at: now_epoch().unwrap() + 600,
        session_key: key(token),
        revoked: AtomicBool::new(false),
    }))
    .await
    .unwrap();
    format!("{}={token}", auth.cookie_name(false))
}
async fn status(h: &Harness, path: &str) -> native::PreparationStatus {
    let (status, body) = request(&h.server, "GET", path, json!(null)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    serde_json::from_value(body).unwrap()
}
async fn frame(h: &Harness, path: &str, query: &native::Query) -> native::Frame {
    let (status, body) = request(
        &h.server,
        "POST",
        path,
        serde_json::to_value(query).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    serde_json::from_value(body).unwrap()
}
fn input(frame: &native::Frame, source: &str, account: Uuid, identity: &Identity) -> native::Input {
    let mappings = frame
        .entries
        .iter()
        .filter(|entry| entry.authority.is_none())
        .map(|entry| match &entry.evidence {
            native::Evidence::OpaqueReceipt { .. } => native::Mapping::Reserve {
                address: entry.address.clone(),
            },
            native::Evidence::Recorded { attribution } => native::Mapping::Bind {
                address: entry.address.clone(),
                identity: crate::cells::directory::IdentityKey {
                    issuer: attribution.issuer.clone(),
                    subject: attribution.subject.clone(),
                },
                authority: crate::auth::ActorAuthority::Account { account },
            },
            native::Evidence::Hashed { algorithm, .. } => {
                assert!(matches!(algorithm, native::HashKind::Viewed));
                native::Mapping::Bind {
                    address: entry.address.clone(),
                    identity: crate::cells::directory::IdentityKey {
                        issuer: identity.issuer.clone(),
                        subject: identity.subject.clone(),
                    },
                    authority: crate::auth::ActorAuthority::Account { account },
                }
            }
            native::Evidence::Qualified { .. } => {
                panic!("fixture contains no retained worker intent")
            }
        })
        .collect();
    native::Input {
        query: frame.query.clone(),
        expected_digest: frame.digest.clone(),
        source: source.into(),
        actor: account,
        reason: REASON.into(),
        mappings,
    }
}
async fn closed_public_write(h: &Harness, repository: Uuid, cookie: &str, version: &Value) {
    let response = h
        .http
        .patch(format!("{}/api/repos/team/private/issues/1", h.origin))
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, &h.origin)
        .header("x-csrf-token", "retained-alias-csrf")
        .header("x-crab-repository-id", repository.to_string())
        .json(&json!({"version":version,"body":"Must remain closed"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let error: Value = response.json().await.unwrap();
    assert_eq!(error["error"]["code"], "identity_preparation_required");
}
async fn aggregate(h: &Harness, account: Uuid, source: &str, revision: u64, action: &str) -> Value {
    let (status,body)=request(&h.server,"PUT",INVENTORY,json!({"actor":account,"expected_source":source,"expected_revision":revision,"reason":REASON,"writers_drained":true,"action":action})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

#[tokio::test(flavor = "multi_thread")]
async fn private_http_actor_preparation_validates_original_accounts_and_keeps_aggregate_closed_until_alias_self_edit_is_safe()
 {
    let h = Harness::new(false).await;
    let cookie = h.login().await;
    let auth = h.server.auth.as_ref().unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    let principal = auth.principal(&headers).await;
    let author = app::repository_actor(&principal).unwrap();
    let account = principal.account_id().unwrap();
    let identity = principal.identity().unwrap();
    let other = h.account_id("bob-id").await;
    assert_ne!(account, other);
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let mut members = repo.config.members.clone();
    for member in &mut members {
        member.access = RepositoryAccess::Read;
    }
    h.server
        .catalog()
        .unwrap()
        .set_members("team", "private", members, true)
        .await
        .unwrap();
    let issue:Value=h.write(Method::POST,"/api/repos/team/private/issues",&cookie,json!({"request_id":Uuid::now_v7(),"title":"Retained account-owned issue","body":"Original retained body"})).await.error_for_status().unwrap().json().await.unwrap();
    let cell = app::repository_cell(&h.server, &repo).unwrap();
    let created = cell
        .client
        .command::<repository::CreatePull>(
            &cell.target,
            app::mutation_identity().unwrap(),
            repository::CreatePullInput {
                metadata: Default::default(),
                code_owner_requests: Default::default(),
                draft: false,
                submission_id: *Uuid::now_v7().as_bytes(),
                author,
                title: "Private state source scope".into(),
                body: String::new(),
                base_ref: "refs/heads/main".into(),
                base_oid: "a".repeat(40),
                head_ref: "refs/heads/retained".into(),
                head_repository: None,
                head_oid: "b".repeat(40),
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(created, repository::CreatePullOutcome::Created(_)));
    let alias = alias_session(
        &h,
        account,
        Identity {
            issuer: identity.issuer.clone(),
            subject: "approved-owner-alias".into(),
            name: "Alias display".into(),
        },
    )
    .await;
    let source = resources::source(&h.server).unwrap();
    let (code, certificate) = request(&h.server, "GET", INVENTORY, json!(null)).await;
    assert_eq!(code, StatusCode::OK);
    let certificate = aggregate(
        &h,
        account,
        &source,
        certificate["revision"].as_u64().unwrap(),
        "restart",
    )
    .await;
    assert_eq!(certificate["phase"]["state"], "capturing");
    assert!(!h.server.preparation.ready());
    cell.client
        .command::<EditFixture>(
            &cell.target,
            app::mutation_identity().unwrap(),
            Edit::Unprepare {
                identity: crate::cells::directory::IdentityKey {
                    issuer: identity.issuer.clone(),
                    subject: identity.subject.clone(),
                },
                duplicate: false,
            },
        )
        .await
        .unwrap();
    let original = cell
        .client
        .query::<InspectRetained>(&cell.target, None, ())
        .await
        .unwrap()
        .output;
    let path = format!("/internal/identities/repositories/{}/actors", repo.id);
    let first = native::Query {
        kind: native::SourceKind::Issue,
        after: None,
    };
    let initial = frame(&h, &path, &first).await;
    let valid = input(&initial, &source, account, &identity);
    for (owner, foreign, expected) in [
        (Uuid::now_v7(), false, StatusCode::NOT_FOUND),
        (account, true, StatusCode::BAD_REQUEST),
        (other, false, StatusCode::BAD_REQUEST),
    ] {
        let mut rejected = valid.clone();
        let native::Mapping::Bind {
            identity,
            authority,
            ..
        } = &mut rejected.mappings[0]
        else {
            panic!("issue must require an owner mapping")
        };
        *authority = crate::auth::ActorAuthority::Account { account: owner };
        if foreign {
            identity.issuer.push_str("/foreign-original-client");
        }
        let (code, body) = request(
            &h.server,
            "PUT",
            &path,
            serde_json::to_value(rejected).unwrap(),
        )
        .await;
        assert_eq!(code, expected, "{body}");
        assert!(matches!(
            status(&h, &path).await,
            native::PreparationStatus::Outdated
        ));
        assert_eq!(
            cell.client
                .query::<InspectRetained>(&cell.target, None, ())
                .await
                .unwrap()
                .output,
            original
        );
    }
    let mut foreign_source = valid.clone();
    foreign_source.source = "0".repeat(64);
    assert_eq!(
        request(
            &h.server,
            "PUT",
            &path,
            serde_json::to_value(foreign_source).unwrap()
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let (code, body) = request(
        &h.server,
        "PUT",
        &path,
        serde_json::to_value(valid.clone()).unwrap(),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(
        request(
            &h.server,
            "PUT",
            &path,
            serde_json::to_value(valid).unwrap()
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    closed_public_write(&h, repo.id, &alias, &issue["version"]).await;
    let checkpoint = status(&h, &path).await;
    let (_, saved_certificate) = request(&h.server, "GET", INVENTORY, json!(null)).await;
    assert_eq!(saved_certificate, certificate);
    assert!(matches!(
        checkpoint,
        native::PreparationStatus::Preparing { .. }
    ));
    // Resume from the persisted native cursor instead of inventing a fresh request.
    for _ in 0..200 {
        let native::PreparationStatus::Preparing {
            after: Some(query), ..
        } = status(&h, &path).await
        else {
            panic!("capture unexpectedly became ready")
        };
        if query == first {
            break;
        }
        let current = frame(&h, &path, &query).await;
        let (code, body) = request(
            &h.server,
            "PUT",
            &path,
            serde_json::to_value(input(&current, &source, account, &identity)).unwrap(),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{body}");
    }
    let native::PreparationStatus::Preparing {
        after: Some(query), ..
    } = status(&h, &path).await
    else {
        panic!("verification cursor missing")
    };
    assert_eq!(query, first);
    let certificate_path = format!("{path}/certificate");
    for _ in 0..200 {
        let native::PreparationStatus::Preparing { version, .. } = status(&h, &path).await else {
            break;
        };
        let (code, body) = request(
            &h.server,
            "POST",
            &certificate_path,
            json!({"source":source,"expected_version":version,"actor":account,"reason":REASON}),
        )
        .await;
        assert!(
            matches!(code, StatusCode::OK | StatusCode::CONFLICT),
            "{body}"
        );
    }
    assert!(matches!(
        status(&h, &path).await,
        native::PreparationStatus::Ready { .. }
    ));
    assert_eq!(
        cell.client
            .query::<InspectRetained>(&cell.target, None, ())
            .await
            .unwrap()
            .output,
        original
    );
    closed_public_write(&h, repo.id, &alias, &issue["version"]).await;
    assert!(!h.server.preparation.ready());
    let mut certificate = certificate;
    for _ in 0..100 {
        if certificate["phase"]["state"] == "complete" {
            break;
        }
        certificate = aggregate(
            &h,
            account,
            &source,
            certificate["revision"].as_u64().unwrap(),
            "advance",
        )
        .await;
    }
    assert_eq!(certificate["phase"]["state"], "complete");
    assert!(h.server.preparation.ready());
    let visible = h.json("/api/repos/team/private/issues/1", &alias).await;
    assert_eq!(visible["body"], "Original retained body");
    assert_eq!(visible["can_edit"], true);
    let edited:Value=h.write(Method::PATCH,"/api/repos/team/private/issues/1",&alias,json!({"version":issue["version"],"body":"Visible edit by the same prepared account alias"})).await.error_for_status().unwrap().json().await.unwrap();
    assert_eq!(
        edited["body"],
        "Visible edit by the same prepared account alias"
    );
    assert_eq!(
        h.json("/api/repos/team/private/issues/1", &cookie).await["body"],
        edited["body"]
    );
    h.close().await;
}
