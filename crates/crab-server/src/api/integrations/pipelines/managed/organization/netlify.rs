//! Netlify OAuth tickets keep the access token on the server during site selection.
use super::*;

const TICKETS: &str = "https://api.netlify.com/api/v1/oauth/tickets";
const PREFIX: &str = "netlify-grant:";

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum Step {
    Begin { client_id: String },
    Finish { state: String },
}

#[derive(Deserialize)]
struct Ticket {
    id: String,
    authorized: bool,
}

#[derive(Deserialize)]
struct Token {
    access_token: String,
}

pub(super) fn resolve(server: &Server, org: Uuid, actor: Uuid, secret: String) -> Result<String> {
    match secret.strip_prefix(PREFIX) {
        Some(value) => read(server, org, actor, b"netlify-grant", value),
        None => Ok(secret),
    }
}

async fn api<T: serde::de::DeserializeOwned>(request: reqwest::RequestBuilder) -> Result<T> {
    #[cfg(test)]
    let request = deployments::tests::route(request);
    http::send(request).await.map_err(|_| {
        Error::Invalid("Netlify authorization failed. Check the OAuth application and try again.")
    })
}

pub(super) async fn authorize(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path(org): Path<Uuid>,
    Json(input): Json<Step>,
) -> Result<Json<Value>> {
    let actor = owner(&server, &principal, org).await?;
    let reply = exchange(&server, org, actor, input).await?;
    owner(&server, &principal, org).await?;
    Ok(Json(reply))
}

async fn exchange(server: &Server, org: Uuid, actor: Uuid, input: Step) -> Result<Value> {
    key(server)?;
    let client = http::client().map_err(|_| Error::CellContract("Netlify client unavailable"))?;
    let reply = match input {
        Step::Begin { client_id } => {
            if !crate::config::valid_repository_component(&client_id) {
                return Err(Error::Invalid(
                    "Enter a Netlify OAuth application client ID",
                ));
            }
            let ticket: Ticket =
                api(client.post(TICKETS).query(&[("client_id", client_id)])).await?;
            if ticket.authorized || !crate::config::valid_repository_component(&ticket.id) {
                return Err(Error::Invalid("Invalid Netlify authorization ticket"));
            }
            let state = issue(server, org, actor, b"netlify-ticket", ticket.id.clone())?;
            json!({"ticket":ticket.id,"state":state})
        }
        Step::Finish { state } => {
            let id: String = read(server, org, actor, b"netlify-ticket", &state)?;
            let ticket: Ticket = api(client.get(format!("{TICKETS}/{id}"))).await?;
            if ticket.id != id || !ticket.authorized {
                return Err(Error::Invalid("Approve access in Netlify, then try again."));
            }
            let token: Token = api(client.post(format!("{TICKETS}/{id}/exchange"))).await?;
            if !http::valid_token(&token.access_token) {
                return Err(Error::Invalid("Netlify did not return a valid grant"));
            }
            let grant = issue(server, org, actor, b"netlify-grant", token.access_token)?;
            json!({"grant":format!("{PREFIX}{grant}")})
        }
    };
    Ok(reply)
}

#[cfg(test)]
#[tokio::test]
async fn oauth_grant_is_bound_to_the_owner_and_never_returns_the_access_token() {
    use crate::tests::http::Harness;
    let h = Harness::with_pipelines(|_| async { Pipelines::default() }).await;
    let (org, alice, bob) = crate::tests::http::organizations::bootstrap(&h).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let handler = |method: reqwest::Method, uri: axum::http::Uri| async move {
        let path = uri
            .path()
            .strip_prefix("/api.netlify.com/api/v1/oauth/tickets")
            .unwrap();
        Json(match (method.as_str(), path) {
            ("POST", "") => {
                assert_eq!(uri.query(), Some("client_id=example"));
                json!({"id":"ticket","authorized":false})
            }
            ("GET", "/ticket") => json!({"id":"ticket","authorized":true}),
            ("POST", "/ticket/exchange") => json!({"access_token":"fixture-token"}),
            _ => panic!("unexpected OAuth request"),
        })
    };
    let task = tokio::spawn(async move {
        axum::serve(listener, Router::new().fallback(handler))
            .await
            .unwrap()
    });
    deployments::tests::FIXTURE
        .scope(origin, async {
            let begin = exchange(
                &h.server,
                org,
                alice,
                Step::Begin {
                    client_id: "example".into(),
                },
            )
            .await
            .unwrap();
            let state = begin["state"].as_str().unwrap().to_owned();
            assert!(
                exchange(
                    &h.server,
                    org,
                    bob,
                    Step::Finish {
                        state: state.clone()
                    }
                )
                .await
                .is_err()
            );
            let finish = exchange(&h.server, org, alice, Step::Finish { state })
                .await
                .unwrap();
            assert!(!finish.to_string().contains("fixture-token"));
            let grant = finish["grant"].as_str().unwrap().to_owned();
            assert!(resolve(&h.server, Uuid::now_v7(), alice, grant.clone()).is_err());
            assert!(resolve(&h.server, org, bob, grant.clone()).is_err());
            assert_eq!(
                resolve(&h.server, org, alice, grant).unwrap(),
                "fixture-token"
            );
        })
        .await;
    task.abort();
    h.close().await;
}
