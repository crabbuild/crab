use super::*;
use crate::{
    auth::connections::{ClientConfig, RuntimeSnapshot},
    cells::{
        Address,
        directory::{connections::platform::lifecycle, identities},
    },
};
use serde_json::json;

pub(super) const INITIAL_CONNECTION_NAME: &str = "Fixture original connection";

pub(crate) fn distinct_application(mut client: ClientConfig) -> ClientConfig {
    // One controlled issuer can host many explicit apps. Token issuance binds
    // the request client ID; independent Crab scopes must not share that audience.
    if let ClientConfig::Oidc { client_id, .. } = &mut client {
        *client_id = format!("crab-fixture-{}", Uuid::now_v7());
    }
    client
}

impl Harness {
    pub(super) fn operator(&self) -> Uuid {
        self.bootstrap_operator
            .expect("fixture requires its explicitly seeded operator")
    }

    pub(super) async fn prepare_initial_connection(&mut self) {
        let connection = Uuid::now_v7();
        let actor = self.operator();
        let base = format!("/internal/directory/platform-connections/{connection}");
        let (status,draft)=management::request(&self.server,"POST",&format!("{base}/import"),json!({"actor":actor,"expected_version":0,"name":INITIAL_CONNECTION_NAME,"reason":"Import the exact fixture original client"})).await;
        assert_eq!(status, StatusCode::OK);
        let (status,progress)=management::request(&self.server,"POST","/internal/directory/identity-preparation",json!({"actor":actor,"connection":connection,"connection_version":draft["version"],"reason":"Preserve preexisting fixture account UUIDs"})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(progress["complete"], true);
        let (status, frame) = management::request(
            &self.server,
            "GET",
            "/internal/accounts/original-source",
            json!(null),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status,_)=management::request(&self.server,"PUT","/internal/accounts/original-source",json!({
            "expected_source":frame["source"],"expected_preparation_digest":frame["preparation_digest"],"connection":connection,"actor":actor,
            "reason":"Qualify the actual fixture lifecycle namespace","writers_drained":true
        })).await;
        assert_eq!(status, StatusCode::OK);
        self.initial_connection_id = Some(connection);
    }

    pub(crate) async fn initial_connection(&self) -> RuntimeSnapshot {
        self.connection_runtime(self.initial_connection_id.unwrap())
            .await
    }
    async fn connection_runtime(&self, connection: Uuid) -> RuntimeSnapshot {
        self.server
            .cells()
            .unwrap()
            .query::<lifecycle::GetRuntime>(Address::Directory, None, connection)
            .await
            .unwrap()
            .output
            .unwrap()
    }
    pub(crate) async fn start_connection_test(&self, connection: Uuid) -> (Uuid, String) {
        let base = format!("/internal/directory/platform-connections/{connection}");
        let (status, draft) = management::request(&self.server, "GET", &base, json!(null)).await;
        assert_eq!(status, StatusCode::OK);
        let (status, state) = management::request(
            &self.server,
            "GET",
            &format!("{base}/lifecycle"),
            json!(null),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status,test)=management::request(&self.server,"POST",&format!("{base}/test"),json!({"actor":self.operator(),"expected_version":state["version"],"expected_draft_version":draft["version"],"reason":"Verify the actual fixture OAuth client through a browser"})).await;
        assert_eq!(status, StatusCode::OK);
        (
            serde_json::from_value(test["test"].clone()).unwrap(),
            test["authorization_url"].as_str().unwrap().into(),
        )
    }
    pub(crate) async fn begin_connection_test(&self, url: &str) -> (String, String) {
        let response = self.http.get(url).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let cookie = cookie_pair(&response, "crab_login");
        let response = self
            .http
            .get(response.headers()[header::LOCATION].to_str().unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        (
            response.headers()[header::LOCATION]
                .to_str()
                .unwrap()
                .into(),
            cookie,
        )
    }
    pub(crate) async fn activate_tested_connection(
        &self,
        connection: Uuid,
        test: Uuid,
    ) -> RuntimeSnapshot {
        let base = format!("/internal/directory/platform-connections/{connection}");
        let (status, state) = management::request(
            &self.server,
            "GET",
            &format!("{base}/lifecycle"),
            json!(null),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status,_)=management::request(&self.server,"POST",&format!("{base}/activate"),json!({"actor":self.operator(),"expected_version":state["version"],"test":test,"reason":"Activate the completed fixture OAuth test"})).await;
        assert_eq!(status, StatusCode::OK);
        self.connection_runtime(connection).await
    }
    pub(crate) async fn test_and_activate_connection(&self, connection: Uuid) -> RuntimeSnapshot {
        let (test, url) = self.start_connection_test(connection).await;
        let (callback, cookie) = self.begin_connection_test(&url).await;
        let response = self
            .http
            .get(callback)
            .header(header::COOKIE, cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            !response
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .any(|value| value.to_str().unwrap().starts_with("crab_session="))
        );
        self.activate_tested_connection(connection, test).await
    }
    pub(crate) async fn configure_connection(&self, client: ClientConfig) -> RuntimeSnapshot {
        let connection = Uuid::now_v7();
        let (status,_)=management::request(&self.server,"PUT",&format!("/internal/directory/platform-connections/{connection}"),json!({"actor":self.operator(),"expected_version":0,"name":"Independent fixture connection","client":client,"reason":"Configure a separate explicit authentication connection"})).await;
        assert_eq!(status, StatusCode::OK);
        self.test_and_activate_connection(connection).await
    }
    pub(crate) async fn disable_connection(&self, connection: Uuid) {
        let base = format!("/internal/directory/platform-connections/{connection}");
        let (status, state) = management::request(
            &self.server,
            "GET",
            &format!("{base}/lifecycle"),
            json!(null),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status,_)=management::request(&self.server,"POST",&format!("{base}/disable"),json!({"actor":self.operator(),"expected_version":state["version"],"reason":"Stop the fixture authentication connection"})).await;
        assert_eq!(status, StatusCode::OK);
    }
    pub(crate) async fn start_login(&self) -> (String, String) {
        self.start_login_connection(self.initial_connection().await.connection)
            .await
    }
    pub(crate) async fn start_login_connection(&self, connection: Uuid) -> (String, String) {
        self.start_login_at(&self.origin, connection).await
    }
    fn browser_transport(&self, transport: &str, canonical: &str) -> reqwest::RequestBuilder {
        let canonical = Url::parse(canonical).unwrap();
        let public = Url::parse(&self.server.auth.as_ref().unwrap().origin()).unwrap();
        assert_eq!(canonical.origin(), public.origin());
        let mut target = Url::parse(transport).unwrap();
        target.set_path(canonical.path());
        target.set_query(canonical.query());
        let host = public[url::Position::BeforeHost..url::Position::AfterPort].to_owned();
        self.http
            .get(target)
            .header(header::HOST, host)
            .header(header::ORIGIN, public.origin().ascii_serialization())
    }
    async fn start_login_at(&self, origin: &str, connection: Uuid) -> (String, String) {
        let public = Url::parse(&self.server.auth.as_ref().unwrap().origin()).unwrap();
        let canonical = public
            .join(&format!(
                "/auth/connections/{connection}/login?return_to=%2Fteam%2Fprivate"
            ))
            .unwrap();
        let response = self
            .browser_transport(origin, canonical.as_str())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let cookie = cookie_pair(&response, "crab_login");
        let response = self
            .http
            .get(response.headers()[header::LOCATION].to_str().unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        (
            response.headers()[header::LOCATION]
                .to_str()
                .unwrap()
                .into(),
            cookie,
        )
    }
    pub(crate) async fn login(&self) -> String {
        self.login_connection(self.initial_connection().await.connection)
            .await
    }
    pub(crate) async fn login_connection(&self, connection: Uuid) -> String {
        self.login_connection_at(&self.origin, connection).await
    }
    pub(crate) async fn login_at(&self, origin: &str) -> String {
        self.login_connection_at(origin, self.initial_connection().await.connection)
            .await
    }
    async fn login_connection_at(&self, origin: &str, connection: Uuid) -> String {
        let (callback, cookie) = self.start_login_at(origin, connection).await;
        let response = self
            .browser_transport(origin, &callback)
            .header(header::COOKIE, cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.headers()[header::LOCATION], "/team/private");
        let cookie = cookie_pair(&response, "crab_session");
        assert!(
            response
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .any(|v| v.to_str().unwrap().contains("HttpOnly; SameSite=Lax"))
        );
        cookie
    }
    pub(crate) async fn login_identity(&self, subject: &str, name: &str) -> String {
        let old = self.provider.claims.lock().await.clone();
        self.provider.claims.lock().await.extend(
            serde_json::from_value::<serde_json::Map<String, Value>>(
                json!({"sub":subject,"preferred_username":name}),
            )
            .unwrap(),
        );
        let cookie = self.login().await;
        *self.provider.claims.lock().await = old;
        cookie
    }

    pub(crate) async fn login_bound_account(
        &self,
        account: Uuid,
        subject: &str,
        name: &str,
    ) -> String {
        let mut snapshot = self.initial_connection().await;
        let mut identity = identities::Identity {
            connection: snapshot.connection,
            identity: crate::cells::directory::IdentityKey {
                issuer: snapshot.evidence.client.issuer().into(),
                subject: subject.into(),
            },
        };
        let mut current = self
            .server
            .cells()
            .unwrap()
            .query::<identities::LookupIdentity>(Address::Directory, None, identity.clone())
            .await
            .unwrap()
            .output;
        if current
            .as_ref()
            .is_some_and(|binding| binding.account != account)
        {
            // An immutable claim cannot be retargeted. Model a separate approved
            // provider connection before binding the requested fixture account.
            snapshot = self
                .configure_connection(distinct_application(snapshot.evidence.client.clone()))
                .await;
            identity.connection = snapshot.connection;
            current = None;
        }
        let outcome = self
            .server
            .cells()
            .unwrap()
            .command::<identities::OperatorSetBinding>(
                Address::Directory,
                crate::app::mutation_identity().unwrap(),
                identities::OperatorChange {
                    actor: self.operator(),
                    connection_version: snapshot.draft_version,
                    account,
                    identity,
                    expected_version: current.map_or(0, |value| value.version),
                    active: true,
                    reason: "Bind an explicit fixture identity to an existing stable account"
                        .into(),
                },
            )
            .await
            .unwrap()
            .output;
        assert!(
            matches!(outcome,identities::Outcome::Applied(binding) if binding.account==account)
        );
        let old = self.provider.claims.lock().await.clone();
        self.provider.claims.lock().await.extend(
            serde_json::from_value::<serde_json::Map<String, Value>>(
                json!({"sub":subject,"preferred_username":name}),
            )
            .unwrap(),
        );
        let cookie = self.login_connection(snapshot.connection).await;
        *self.provider.claims.lock().await = old;
        assert_eq!(
            self.json("/api/session", &cookie).await["account"],
            json!(account)
        );
        cookie
    }
}
