//! Operator authority for a pinned workflow and a local Cellar executor.
use super::{Error, Result, actions::Run};
use crate::ActionsExecutorConfig;
use cellar::sdk::{Application, DeploymentGraph, ExternalNodeServices};
use ed25519_dalek::{Signature, SigningKey, VerifyingKey, pkcs8::DecodePrivateKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    profile: String,
    repository: uuid::Uuid,
    owner_epoch: u32,
    commit: String,
    plan_digest: String,
    executor: String,
    image: String,
    fence_image: String,
    expires_ms: i64,
}

pub(crate) struct Enrollment {
    // The server owns the Cell node. A strong reference here would keep
    // both alive during shutdown. Until installation checkout fails closed.
    pub server: std::sync::OnceLock<std::sync::Weak<crate::server::Server>>,
    approval: Approval,
    digest: String,
    pub key: SigningKey,
}

impl Enrollment {
    pub async fn load(config: &ActionsExecutorConfig) -> Result<Self> {
        let document = tokio::fs::read(&config.policy).await.map_err(Error::sdk)?;
        let signature = tokio::fs::read(&config.signature)
            .await
            .map_err(Error::sdk)?;
        let secret = tokio::fs::read(&config.signing_key)
            .await
            .map_err(Error::sdk)?;
        let key = SigningKey::from_pkcs8_der(&secret).map_err(Error::sdk)?;
        let issuer = blake3::Hash::from_hex(&config.issuer).map_err(Error::sdk)?;
        let issuer = VerifyingKey::from_bytes(issuer.as_bytes()).map_err(Error::sdk)?;
        Self::verify(&document, &signature, issuer, key)
    }

    fn verify(
        document: &[u8],
        signature: &[u8],
        issuer: VerifyingKey,
        key: SigningKey,
    ) -> Result<Self> {
        issuer
            .verify_strict(
                document,
                &Signature::from_slice(signature).map_err(Error::sdk)?,
            )
            .map_err(Error::sdk)?;
        let approval: Approval = serde_json::from_slice(document)?;
        let image = |s: &str| {
            s.strip_prefix("sha256:")
                .is_some_and(|v| blake3::Hash::from_hex(v).is_ok())
        };
        if approval.profile != "crab-steps-v1"
            || approval.repository.is_nil()
            || approval.executor
                != blake3::Hash::from_bytes(key.verifying_key().to_bytes()).to_string()
            || key.verifying_key() == issuer
            || !image(&approval.image)
            || !image(&approval.fence_image)
            || approval.image == approval.fence_image
            || blake3::Hash::from_hex(&approval.plan_digest).is_err()
            || approval.commit.len() != 40
            || !approval.commit.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(Error::Invalid("Invalid Actions executor approval"));
        }
        Ok(Self {
            server: Default::default(),
            approval,
            digest: format!("{:x}", Sha256::digest(document)),
            key,
        })
    }

    pub fn approve(&self, run: &Run, now: i64) -> Option<&str> {
        let policy = &self.approval;
        (run.key.repository == policy.repository
            && run.owner_epoch == policy.owner_epoch
            && run.commit == policy.commit
            && run.plan_digest == policy.plan_digest
            && policy.expires_ms > now)
            .then_some(&self.digest)
    }

    pub fn authorizes(&self, run: &Run, now: i64) -> bool {
        self.approve(run, now)
            .is_some_and(|digest| run.enrollment.as_deref() == Some(digest))
    }

    pub fn executor(&self) -> &str {
        &self.approval.executor
    }

    pub fn expires_ms(&self) -> i64 {
        self.approval.expires_ms
    }

    pub fn install(
        &self,
        services: &mut ExternalNodeServices,
        graph: &mut DeploymentGraph,
        application: Arc<dyn Application>,
    ) -> Result<Arc<dyn Application>> {
        if !cfg!(target_os = "linux") {
            return Err(Error::Invalid(
                "Actions execution requires Linux with runsc",
            ));
        }
        services.containers = Some(
            super::sandbox::engine(
                graph,
                self.approval.image.clone(),
                self.approval.fence_image.clone(),
            )
            .map_err(Error::sdk)?,
        );
        super::sandbox::application(application, self.digest.clone()).map_err(Error::sdk)
    }
}
