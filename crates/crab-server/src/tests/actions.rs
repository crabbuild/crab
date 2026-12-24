//! Independent, disposable release and deployment signers for enrolled tests.
use ed25519_dalek::{Signer, SigningKey, pkcs8::EncodePrivateKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(crate) fn public(key: &SigningKey) -> String {
    blake3::Hash::from_bytes(key.verifying_key().to_bytes()).to_string()
}

/// Signs one approval as an operator does.
pub(crate) fn approve(files: &crate::ActionsApproval, issuer: &SigningKey, policy: &Value) {
    let document = serde_json::to_vec(policy).unwrap();
    std::fs::write(&files.policy, &document).unwrap();
    std::fs::write(&files.signature, issuer.sign(&document).to_bytes()).unwrap();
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
    let approvals = (0..policies.len()).map(|i| crate::ActionsApproval {
        policy: dir.join(format!("policy-{i}.json")),
        signature: dir.join(format!("policy-{i}.sig")),
    });
    let config = crate::ActionsExecutorConfig {
        placement: crate::ActionsPlacement::Local,
        slots: 1,
        server_source: "c".repeat(40),
        release_key: public(&release),
        catalog: dir.join("catalog.json"),
        catalog_signature: dir.join("catalog.sig"),
        issuer: public(issuer),
        approvals: approvals.collect(),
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
    for (files, policy) in config.approvals.iter().zip(&mut policies) {
        policy["catalog_sha256"] = json!(format!("{:x}", Sha256::digest(&catalog)));
        policy["profile"] = json!("crab-steps-v6");
        policy["executor"] = json!(public(key));
        approve(files, issuer, policy);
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
pub(crate) async fn finish_host(info: cellar::sdk::NodeInfo) {
    // Cellar ResourceNames::new with no explicit namespace. The
    // test node has a private state path, even when node names are reused.
    let mut key = Sha256::new();
    key.update(info.node.as_bytes());
    key.update(b"\0state:");
    key.update(info.data_dir.as_os_str().as_encoded_bytes());
    cleanup::finish_test_host(&format!("{:x}", key.finalize())).await;
}
