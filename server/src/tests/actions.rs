//! Shared workflow checkout and disposable approval fixtures.
use super::{git, http::Harness};
use ed25519_dalek::{Signer, SigningKey, pkcs8::EncodePrivateKey};
use reqwest::Method;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(crate) const CI: &str = ".github/workflows/ci.yml";

pub(crate) async fn enable_pushes(h: &Harness, alice: &str) -> String {
    enable_pushes_to(h, alice, "private").await
}

pub(crate) async fn enable_pushes_to(h: &Harness, alice: &str, name: &str) -> String {
    h.write(
        Method::PUT,
        &format!("/api/repos/team/{name}/settings/branch-protections"),
        alice,
        json!({"expected_version":0,"rules":[]}),
    )
    .await
    .error_for_status()
    .unwrap();
    let token: Value = h
        .write(
            Method::POST,
            "/api/git-token",
            alice,
            json!({"owner":"team","repository":name,"access":"write"}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    token["token"].as_str().unwrap().to_owned()
}

pub(crate) struct Checkout {
    pub(crate) dir: tempfile::TempDir,
    pub(crate) remote: String,
    pub(crate) token: String,
}

impl Checkout {
    pub(crate) async fn new(h: &Harness, token: String) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let init = ["init", "--initial-branch=main", "--object-format=sha1", "."];
        git::success(dir.path(), &init).await;
        std::fs::create_dir_all(dir.path().join(".github/workflows")).unwrap();
        let remote = format!("{}/git/team/private.git", h.origin);
        Self { dir, remote, token }
    }

    pub(crate) async fn git(&self, args: &[&str]) -> String {
        git::success(self.dir.path(), args).await
    }

    pub(crate) async fn commit(&self, name: &str, text: &str) -> String {
        std::fs::write(self.dir.path().join(name), text).unwrap();
        self.git(&["add", "."]).await;
        self.git(&["commit", "-m", name]).await;
        self.git(&["rev-parse", "HEAD"]).await
    }

    pub(crate) async fn push(&self, branch: &str) {
        let push = self.try_push(branch).await;
        let answer = String::from_utf8_lossy(&push.stderr);
        assert!(push.status.success(), "{branch}: {answer}");
    }

    pub(crate) async fn try_push(&self, branch: &str) -> std::process::Output {
        let args = ["push", &self.remote, branch];
        git::output_with_http_token(self.dir.path(), &self.token, &args).await
    }
}

pub(crate) fn public(key: &SigningKey) -> String {
    blake3::Hash::from_bytes(key.verifying_key().to_bytes()).to_string()
}

/// Signs one approval as an operator does.
pub(crate) fn approve(
    directory: &std::path::Path,
    name: &str,
    issuer: &SigningKey,
    policy: &Value,
) {
    let document = serde_json::to_vec(policy).unwrap();
    let path = |suffix| directory.join(format!("{name}.{suffix}"));
    std::fs::write(path("json"), &document).unwrap();
    std::fs::write(path("sig"), issuer.sign(&document).to_bytes()).unwrap();
}

/// All policies share the images and the expiry of the first one's catalog.
pub(crate) fn signed(
    dir: &std::path::Path,
    issuer: &SigningKey,
    key: &SigningKey,
    policies: impl IntoIterator<Item = Value>,
) -> crate::ActionsExecutorConfig {
    let release = SigningKey::from_bytes(&rand::random());
    let mut policies: Vec<_> = policies.into_iter().collect();
    let config = crate::ActionsExecutorConfig {
        placement: crate::ActionsPlacement::Local,
        slots: 1,
        server_source: "c".repeat(40),
        release_key: public(&release),
        catalog: dir.join("catalog.json"),
        catalog_signature: dir.join("catalog.sig"),
        issuer: public(issuer),
        approvals: dir.join("approvals"),
        image: None,
        signing_key: dir.join("key.der"),
    };
    let catalog = serde_json::to_vec(&json!({
        "schema":"crab.actions.v2","source":config.server_source,
        "expires":policies[0]["expires_ms"].as_i64().unwrap()/1000+1,
        "platform":if cfg!(target_arch="aarch64"){"linux/arm64"}else{"linux/amd64"},
        "inventory_sha256":crate::actions::plan::inventory_digest(),
        "labels":["ubuntu-24.04","ubuntu-latest"],
        "image":policies[0]["image"],"fence_image":policies[0]["fence_image"],
        "image_sha256":"1".repeat(64),"fence_sha256":"2".repeat(64),
        "manifest":{"digest":format!("sha256:{}","3".repeat(64)),"size":100},
        "fence_manifest":{"digest":format!("sha256:{}","4".repeat(64)),"size":101}
    }))
    .unwrap();
    std::fs::create_dir(&config.approvals).unwrap();
    for (i, policy) in policies.iter_mut().enumerate() {
        policy["catalog_sha256"] = json!(format!("{:x}", Sha256::digest(&catalog)));
        policy["profile"] = json!("crab-steps-v8");
        policy["executor"] = json!(public(key));
        approve(&config.approvals, &format!("policy-{i}"), issuer, policy);
    }
    std::fs::write(&config.catalog, &catalog).unwrap();
    std::fs::write(&config.catalog_signature, release.sign(&catalog).to_bytes()).unwrap();
    std::fs::write(&config.signing_key, key.to_pkcs8_der().unwrap().as_bytes()).unwrap();
    config
}

#[cfg(target_os = "linux")]
#[path = "../../tests/actions/runsc/cleanup.rs"]
mod cleanup;

#[cfg(target_os = "linux")]
pub(crate) use cleanup::docker;

#[cfg(target_os = "linux")]
pub(crate) fn image(tag: &str) -> String {
    docker(&["image", "inspect", "--format", "{{.Id}}", tag])
}

#[cfg(target_os = "linux")]
pub(crate) async fn finish_host(info: cellule::sdk::NodeInfo) {
    // Cellar ResourceNames::new with no explicit namespace. The
    // test node has a private state path, even when node names are reused.
    let mut key = Sha256::new();
    key.update(info.node.as_bytes());
    key.update(b"\0state:");
    key.update(info.data_dir.as_os_str().as_encoded_bytes());
    cleanup::finish_test_host(&format!("{:x}", key.finalize())).await;
}
