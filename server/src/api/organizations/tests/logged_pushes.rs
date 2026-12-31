//! Members push to repositories whose Cells commit before the origin has the push.

use std::{path::PathBuf, sync::Arc, time::Duration};

use tokio::sync::OwnedRwLockWriteGuard;

use super::*;
use crate::{
    repository::Repository,
    tests::{
        git::{git, success},
        requests::Requests,
    },
};

const MAIN: &str = "refs/heads/main";
const TOPIC: &str = "refs/heads/topic";

/// A repository that Alice's organization lets its member Bob push to.
struct Fixture {
    h: Harness,
    requests: Arc<Requests>,
    root: String,
    alice: String,
    bob: String,
    repo: Arc<Repository>,
    _local: tempfile::TempDir,
    checkout: PathBuf,
    /// The repository's address with Bob's token.
    remote: String,
}

impl Fixture {
    async fn start() -> Self {
        let requests = Arc::new(Requests::default());
        let store = crab_storage::Store::new(requests.clone());
        let h = Harness::with_ci_key_store("organization-push", store).await;
        let (organization, _, member) = crate::tests::http::organizations::bootstrap(&h).await;
        let root = format!("/api/organizations/{organization}");
        let alice = h.login().await;
        *h.provider.mode.lock().await = "member".into();
        let bob = h.login().await;
        let send = async |method, path: String, cookie: &str, body| -> Value {
            let response = h.write(method, &path, cookie, body).await;
            let response = response.error_for_status().unwrap();
            serde_json::from_slice(&response.bytes().await.unwrap()).unwrap_or_default()
        };
        let offer = json!({"version": 0, "role": "member"});
        send(
            Method::PUT,
            format!("{root}/invitations/{member}"),
            &alice,
            offer,
        )
        .await;
        let consent = json!({"version": 1, "accept": true});
        send(Method::POST, format!("{root}/invitation"), &bob, consent).await;
        let policy = json!({"version": 0, "member_creation": false, "baseline": "write"});
        send(
            Method::PUT,
            format!("{root}/repository-policy"),
            &alice,
            policy,
        )
        .await;
        let create = json!({"request_id": Uuid::now_v7(), "name": "shared", "description": ""});
        let creation = format!("{root}/repositories/creation");
        let created = send(Method::POST, creation, &alice, create).await;
        let owner = created["owner"].as_str().unwrap();
        let scope = json!({"owner": owner, "repository": "shared", "access": "write"});
        let token = send(Method::POST, "/api/git-token".into(), &bob, scope).await;
        let mut remote = url::Url::parse(&format!("{}/git/{owner}/shared.git", h.origin)).unwrap();
        remote.set_username("crab").unwrap();
        remote.set_password(token["token"].as_str()).unwrap();

        let local = tempfile::tempdir().unwrap();
        let checkout = local.path().join("checkout");
        std::fs::create_dir(&checkout).unwrap();
        success(&checkout, &["init", "--initial-branch=main", "."]).await;
        let id = Uuid::parse_str(created["id"].as_str().unwrap()).unwrap();
        let fixture = Self {
            repo: h.server.repositories.by_id(id).unwrap(),
            requests,
            root,
            alice,
            bob,
            _local: local,
            checkout,
            remote: remote.into(),
            h,
        };
        fixture.commit("first").await;
        fixture.push("HEAD:refs/heads/main").await;
        fixture
    }

    async fn commit(&self, message: &str) -> String {
        let commit = ["commit", "--allow-empty", "-m", message];
        success(&self.checkout, &commit).await;
        success(&self.checkout, &["rev-parse", "HEAD"]).await
    }

    async fn push(&self, refspec: &str) {
        success(&self.checkout, &["push", &self.remote, refspec]).await;
    }

    /// The repository's address with a new personal token of Bob, and the token's path.
    async fn personal_token(&self) -> (String, String) {
        let session = self.h.json("/api/session", &self.bob).await;
        let create = json!({
            "name": "laptop", "scopes": ["repo"], "expires_in_days": 1,
            "request_id": Uuid::now_v7(), "expected_sign_in_id": session["sign_in_id"],
        });
        let path = "/api/personal-access-tokens";
        let created = self.h.write(Method::POST, path, &self.bob, create).await;
        let created: Value = created.error_for_status().unwrap().json().await.unwrap();
        self.h.drain_account_audit().await;
        let token = &created["credential"];
        let mut remote = url::Url::parse(&self.remote).unwrap();
        remote.set_password(token["token"].as_str()).unwrap();
        let path = format!("{path}/{}", token["id"].as_str().unwrap());
        (remote.into(), path)
    }

    /// Bob's push must fail and change nothing.
    async fn refused(&self, refspec: &str) {
        let refused = git(&self.checkout, &["push", &self.remote, refspec]).await;
        assert!(!refused.status.success());
    }

    /// Tip that Alice's server shows, whether or not the origin has it.
    fn tip(&self, name: &str) -> Option<String> {
        let shown = self.repo.push_log.capture().unwrap().unwrap();
        shown.ref_view().unwrap().refs().get(name).cloned()
    }

    /// Change the organization as its owner, and wait for the reported result.
    async fn change(&self, path: &str, body: Value) {
        let path = format!("{}/{path}", self.root);
        let response = self.h.write(Method::PUT, &path, &self.alice, body);
        response.await.error_for_status().unwrap();
    }

    async fn forbid_new_branches(&self) {
        let rule = json!({
            "id": Uuid::now_v7(), "name": "Branches", "target": "branch", "enforcement": "active",
            "include": ["**"], "exclude": [], "restrict_creations": true,
            "restrict_deletions": false, "require_pull_request": false, "required_approvals": 0,
            "required_code_owner_reviews": false, "required_checks": [],
            "required_integrations": [], "bypass_actors": [],
        });
        let repositories = json!({"kind": "selected", "ids": [self.repo.id]});
        let rules = json!([{"ruleset": rule, "repositories": repositories}]);
        let rules = json!({"expected_version": 0, "rulesets": rules});
        self.change("rulesets", rules).await;
    }

    async fn close(self) {
        let server = &self.h.server;
        server.cancellation.cancel();
        server.receives.close();
        server.receives.wait().await;
        self.h.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn members_push_through_the_log_until_their_organization_objects() {
    let fixture = Fixture::start().await;
    let second = fixture.commit("second").await;
    fixture.requests.take();
    fixture.requests.hold("/v2/capsules/");
    let inspect = async {
        fixture.requests.arrival("PUT", "/v2/capsules/").await;
        tokio::time::timeout(Duration::from_secs(30), async {
            while fixture.tip(MAIN).as_ref() != Some(&second) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let origin = fixture.requests.refs(&fixture.repo).await;
        assert_ne!(origin.get(MAIN), Some(&second));
        fixture.requests.release();
    };
    tokio::join!(fixture.push("HEAD:refs/heads/main"), inspect);
    assert_eq!(
        fixture.requests.refs(&fixture.repo).await.get(MAIN),
        Some(&second)
    );

    // The next push already obeys a rule that lives in another Cell.
    fixture.forbid_new_branches().await;
    fixture.refused("HEAD:refs/heads/topic").await;
    let third = fixture.commit("third").await;
    fixture.push("HEAD:refs/heads/main").await;
    // So does the first push after members lose their write access.
    let policy = json!({"version": 1, "member_creation": false, "baseline": "read"});
    fixture.change("repository-policy", policy).await;
    fixture.commit("fourth").await;
    fixture.refused("HEAD:refs/heads/main").await;
    assert_eq!(fixture.tip(MAIN), Some(third));
    assert_eq!(fixture.tip(TOPIC), None);
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delayed_push_obeys_a_rule_that_was_reported_before_it_commits() {
    let fixture = Fixture::start().await;
    // Open the log, so that both pushes wait in it with their access checked.
    fixture.commit("second").await;
    fixture.push("HEAD:refs/heads/main").await;
    let waiting = async |held: &OwnedRwLockWriteGuard<()>| {
        // This guard holds the other one.
        while Arc::strong_count(OwnedRwLockWriteGuard::rwlock(held)) < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };

    let held = fixture.repo.push_log.hold("refs/heads/allowed").await;
    let push = fixture.push("HEAD:refs/heads/allowed");
    let delay = async {
        waiting(&held).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        drop(held);
    };
    // Waiting outlasts the first check. The same rules still allow the push.
    tokio::join!(push, delay);

    let held = fixture.repo.push_log.hold(TOPIC).await;
    let push = fixture.refused("HEAD:refs/heads/topic");
    let change = async {
        waiting(&held).await;
        fixture.forbid_new_branches().await;
        drop(held);
    };
    tokio::join!(push, change);
    assert_eq!(fixture.tip(TOPIC), None);
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_checked_push_obeys_a_rule_that_was_reported_before_it_commits() {
    let fixture = Fixture::start().await;
    fixture.commit("second").await;
    fixture.push("HEAD:refs/heads/main").await;
    // This push has its access checked for the last time when the change begins.
    let change = fixture.forbid_new_branches();
    let push = fixture.refused("HEAD:refs/heads/topic");
    tokio::join!(push, fixture.repo.push_log.gather(1, change));
    assert_eq!(fixture.tip(TOPIC), None);
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delayed_push_needs_its_token_until_it_commits() {
    let fixture = Fixture::start().await;
    // Open the log, so that the first push waits in it.
    fixture.commit("second").await;
    fixture.push("HEAD:refs/heads/main").await;
    let push = async |remote: &str, refspecs: &[&str]| {
        let push = [&["push", remote], refspecs].concat();
        git(&fixture.checkout, &push).await.status.success()
    };
    let revoke = async |path: &str| {
        let revoked = fixture
            .h
            .write(Method::DELETE, path, &fixture.bob, json!({}));
        revoked.await.error_for_status().unwrap();
    };

    let (remote, token) = fixture.personal_token().await;
    let held = fixture.repo.push_log.hold(TOPIC).await;
    let revocation = async {
        while Arc::strong_count(OwnedRwLockWriteGuard::rwlock(&held)) < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        revoke(&token).await;
        drop(held);
    };
    let (accepted, ()) = tokio::join!(push(&remote, &["HEAD:refs/heads/topic"]), revocation);
    assert!(!accepted);
    assert_eq!(fixture.tip(TOPIC), None);

    // The log doesn't take such a long name. The push publishes to storage directly,
    // after uploading its objects.
    let (remote, token) = fixture.personal_token().await;
    fixture.commit("third").await;
    let long = format!("HEAD:refs/heads/long-{}", "n".repeat(115));
    let refs = [long.as_str()];
    fixture.repo.push_log.flushed().await;
    fixture.requests.take();
    fixture.requests.hold("/v2/capsules/");
    let revocation = async {
        fixture.requests.arrival("PUT", "/v2/capsules/").await;
        revoke(&token).await;
        fixture.requests.release();
    };
    let (accepted, ()) = tokio::join!(push(&remote, &refs), revocation);
    assert!(!accepted);
    let origin = fixture.requests.refs(&fixture.repo).await;
    assert!(!origin.keys().any(|name| name.contains("long-")));
    fixture.close().await;
}
