use super::*;
use crate::{
    app,
    auth::connections::ClientConfig,
    cells::{
        Address,
        directory::{IdentityKey, LookupAccounts, identities::preparation},
        organization::{ChangeOutcome, DecideInvitation, Decision},
        repository::{
            CreatePullOutcome,
            review_requests::{GetReviewRequest, Key, State, tests::ByOwner},
        },
    },
};
use uuid::Uuid;

async fn qualified_recipient(h: &Harness) -> Uuid {
    let cells = h.server.cells().unwrap();
    assert!(
        cells
            .query::<preparation::Status>(Address::Directory, None, ())
            .await
            .unwrap()
            .output
            .unwrap()
            .complete
    );
    let snapshot = h
        .configure_connection(ClientConfig::Oidc {
            issuer: h.provider.issuer.clone(),
            client_id: "recipient-fixture".into(),
            client_secret_file: None,
        })
        .await;
    let previous = h.provider.claims.lock().await.clone();
    h.provider.claims.lock().await.extend(
        serde_json::from_value::<serde_json::Map<String, Value>>(json!({
            "sub":"new-qualified-recipient", "preferred_username":"Qualified recipient"
        }))
        .unwrap(),
    );
    let cookie = h.login_connection(snapshot.connection).await;
    *h.provider.claims.lock().await = previous;
    let account =
        serde_json::from_value(h.json("/api/session", &cookie).await["account"].clone()).unwrap();
    assert_eq!(
        cells
            .query::<LookupAccounts>(
                Address::Directory,
                None,
                vec![IdentityKey {
                    issuer: snapshot.evidence.client.issuer().into(),
                    subject: "new-qualified-recipient".into(),
                }],
            )
            .await
            .unwrap()
            .output,
        [None]
    );
    let profile: Value = h
        .write(
            Method::POST,
            "/api/profile",
            &cookie,
            json!({"request_id":Uuid::now_v7(),"handle":"qualified-recipient","name":"Qualified recipient"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(profile["id"], json!(account));
    assert_eq!(profile["handle"], "qualified-recipient");
    assert_eq!(profile["name"], "Qualified recipient");
    account
}

async fn repository_write(
    h: &Harness,
    path: &str,
    cookie: &str,
    repository: Uuid,
    body: Value,
) -> Value {
    let session = h.json("/api/session", cookie).await;
    h.http
        .put(format!("{}{path}", h.origin))
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, &h.origin)
        .header("x-csrf-token", session["csrf"].as_str().unwrap())
        .header("x-crab-repository-id", repository.to_string())
        .json(&body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn zero_origin_recipient_is_selected_and_automatically_routed_through_http() {
    let h = Harness::new(false).await;
    let (organization, _, _) = crate::tests::http::organizations::bootstrap(&h).await;
    let alice = h.login().await;
    let recipient = qualified_recipient(&h).await;
    let org = format!("/api/organizations/{organization}");
    h.write(
        Method::PUT,
        &format!("{org}/invitations/{recipient}"),
        &alice,
        json!({"version":0,"role":"member"}),
    )
    .await
    .error_for_status()
    .unwrap();
    let cells = h.server.cells().unwrap();
    assert!(matches!(
        cells
            .command::<DecideInvitation>(
                Address::Organization(organization),
                app::mutation_identity().unwrap(),
                Decision {
                    actor: recipient,
                    version: 1,
                    accept: true
                },
            )
            .await
            .unwrap()
            .output,
        ChangeOutcome::Applied(_)
    ));
    let team = Uuid::now_v7();
    for (request, command) in [
        (
            team,
            json!({"kind":"create","name":"Recipients","description":"","visibility":"closed"}),
        ),
        (
            Uuid::now_v7(),
            json!({"kind":"member","team":team,"member":recipient,"version":0,"role":"member"}),
        ),
        (
            Uuid::now_v7(),
            json!({"kind":"review_routing","team":team,"version":0,"algorithm":"fewest_open","reviewers":1}),
        ),
    ] {
        h.write(
            Method::POST,
            &format!("{org}/teams/commands"),
            &alice,
            json!({"request_id":request,"command":command}),
        )
        .await
        .error_for_status()
        .unwrap();
    }
    let created = h
        .write(
            Method::POST,
            &format!("{org}/repositories/creation"),
            &alice,
            json!({"request_id":Uuid::now_v7(),"name":"recipient-routing","description":""}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let repository = Uuid::parse_str(created["id"].as_str().unwrap()).unwrap();
    let owner = created["owner"].as_str().unwrap();
    let repo = format!("/api/repos/{owner}/recipient-routing");
    let access = format!("{repo}/team-access");
    let revision = h.json(&access, &alice).await["revision"].clone();
    repository_write(
        &h,
        &access,
        &alice,
        repository,
        json!({"expected_revision":revision,"teams":[{"team":team,"access":"write"}]}),
    )
    .await;
    let cell = cells.repository(repository).unwrap();
    let author = h.repository_actor("alice-id", "Alice").await;
    for number in 1..=2 {
        assert!(matches!(
            cell.client
                .command::<CreatePull>(
                    &cell.target,
                    app::mutation_identity().unwrap(),
                    CreatePullInput {
                        code_owner_requests: Default::default(),
                        metadata: Default::default(),
                        draft: false,
                        submission_id: *Uuid::now_v7().as_bytes(),
                        author: author.clone(),
                        title: "Review a qualified account".into(),
                        body: String::new(),
                        base_ref: "refs/heads/main".into(),
                        base_oid: "a".repeat(40),
                        head_ref: format!("refs/heads/feature-{number}"),
                        head_repository: None,
                        head_oid: "b".repeat(40),
                    },
                )
                .await
                .unwrap()
                .output,
            CreatePullOutcome::Created(_)
        ));
    }
    let reviewers = format!("{repo}/pulls/1/reviewers");
    let requests = format!("{repo}/pulls/1/review-requests");
    let page = h.json(&reviewers, &alice).await;
    assert!(
        page["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == json!(recipient))
    );
    let selected = repository_write(
        &h,
        &requests,
        &alice,
        repository,
        json!({"version":page["version"],"change":{"kind":"request","actor_id":recipient}}),
    )
    .await;
    assert_eq!(selected["reviewer"]["name"], "Qualified recipient");
    assert_eq!(selected["candidate_id"], json!(recipient));
    let recipient_actor =
        RepositoryActor::account_recipient(recipient, "Qualified recipient".into()).unwrap();
    let manual = cell
        .client
        .query::<ByOwner>(&cell.target, None, recipient_actor.clone())
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(manual.reviewer, recipient_actor);
    assert_eq!(manual.reviewer.attribution.issuer, "urn:crab:account");
    assert_eq!(manual.reviewer.attribution.subject, recipient.to_string());
    assert_eq!(
        manual.reviewer.authority,
        ActorAuthority::Account { account: recipient }
    );
    assert_eq!(manual.requested_by, author);
    // Routing intentionally does not reselect an account with any prior request
    // on that pull; use a second real pull instead of changing that policy.
    let reviewers = format!("{repo}/pulls/2/reviewers");
    let requests = format!("{repo}/pulls/2/review-requests");
    let page = h.json(&reviewers, &alice).await;
    repository_write(
        &h,
        &requests,
        &alice,
        repository,
        json!({"version":page["version"],"change":{"kind":"request_team","team_id":team}}),
    )
    .await;
    let page = h.json(&reviewers, &alice).await;
    let routed = cell
        .client
        .query::<GetReviewRequest>(
            &cell.target,
            None,
            Key {
                pull: 2,
                id: page["items"][0]["request"]["id"].as_str().unwrap().into(),
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(routed.reviewer, recipient_actor);
    assert_eq!(routed.state, State::Requested);
    assert_eq!(routed.requested_by, author);
    let page = h.json(&reviewers, &alice).await;
    assert!(
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["candidate_id"] == json!(recipient)
                && item["request"]["state"]["kind"] == "requested")
    );
    h.close().await;
}
