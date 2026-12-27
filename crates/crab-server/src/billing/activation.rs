use std::{sync::Arc, time::Duration};

use serde::{Deserialize, Serialize};
use sqlx_core::{query::query, query_as::query_as, query_scalar::query_scalar};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    app,
    auth::tenant_access,
    cells::{
        Address,
        billing::service::{self, Work},
        directory::LookupIdentities,
    },
    server::{Server, organization_membership},
};

use super::{
    Billing, Error,
    assets::matches_placement,
    delivery::METER_REVISION,
    storage_coverage::{native_heads_match, valid_digest},
    write,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Approval {
    fingerprint: String,
    audit_digest: String,
}

#[derive(Serialize)]
pub(crate) struct Deployment {
    fingerprint: String,
    audit_digest: Option<String>,
}

#[derive(Serialize)]
struct Scope {
    repository: Uuid,
    ownership_epoch: u32,
    placement_generation: u64,
    git_baseline: Uuid,
    git_sequence: i64,
    git_step: i64,
    root_digest: String,
    asset_baseline: Uuid,
    asset_sequence: i64,
    asset_digest: Option<String>,
}

// The build script maps absent and malformed revisions to the same
// sentinel. An approval for it would carry over to unrelated binaries.
fn eligible_origin(
    provider: crab_storage::StorageProviderKind,
    namespace: &str,
    source: &str,
) -> bool {
    (provider == crab_storage::StorageProviderKind::S3 && source != "unknown")
        || (cfg!(test) && namespace == "memory:test")
}

impl Billing {
    fn deployment_fingerprint(&self, server: &Server) -> Result<String, Error> {
        let catalog = server.catalog().ok_or(Error::Conflict)?;
        let root = catalog.root();
        let source = env!("CRAB_SERVICE_SOURCE_SHA");
        let provider = root.store.bucket_identity().cloud;
        if !eligible_origin(provider, &root.provider_namespace, source)
            || server.huggingface.is_some()
            || server.download_url.is_some()
            || server.auth.is_none()
        {
            return Err(Error::Conflict);
        }
        #[cfg(feature = "provider-cdn")]
        if !root.cdn.is_empty() {
            return Err(Error::Conflict);
        }
        let binding = serde_json::to_vec(&(
            source,
            env!("CRAB_SERVICE_TARGET"),
            env!("CRAB_SERVICE_PROFILE"),
            env!("CRAB_SERVICE_FEATURES"),
            env!("CRAB_UI_MANIFEST_SHA256"),
            METER_REVISION,
            self.public_url.as_str(),
            &root.provider_namespace,
            &root.prefix,
            server
                .s3
                .as_ref()
                .map(|adapter| adapter.url.as_ref().map(url::Url::as_str)),
        ))
        .map_err(Error::ActivationEncoding)?;
        Ok(
            blake3::Hasher::new_derive_key("crab billing deployment qualification v1")
                .update(&binding)
                .finalize()
                .to_hex()
                .to_string(),
        )
    }

    pub(crate) async fn deployment(&self, server: &Server) -> Result<Deployment, Error> {
        let fingerprint = self.deployment_fingerprint(server)?;
        let audit_digest = self
            .cells
            .query::<service::Qualification>(Address::Billing, None, fingerprint.clone())
            .await?
            .output;
        Ok(Deployment {
            fingerprint,
            audit_digest,
        })
    }

    pub(crate) async fn approve_deployment(
        &self,
        server: &Server,
        approval: Approval,
    ) -> Result<Deployment, Error> {
        let fingerprint = self.deployment_fingerprint(server)?;
        if fingerprint != approval.fingerprint || !valid_digest(&approval.audit_digest) {
            return Err(Error::Conflict);
        }
        let audit_digest = approval.audit_digest;
        if !write::<service::Approve>(&self.cells, (fingerprint.clone(), audit_digest.clone()))
            .await?
            .output
        {
            return Err(Error::Conflict);
        }
        Ok(Deployment {
            fingerprint,
            audit_digest: Some(audit_digest),
        })
    }

    pub(crate) async fn run_activation(self: &Arc<Self>, server: &Arc<Server>) {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                () = server.cancellation.cancelled() => return,
                _ = interval.tick() => {}
            }
            if let Err(error) = self.activate_next(server).await {
                tracing::warn!(%error, "Managed billing activation deferred");
            }
        }
    }

    pub(super) async fn activate_next(self: &Arc<Self>, server: &Arc<Server>) -> Result<(), Error> {
        let organization = match self
            .cells
            .query::<service::Next>(Address::Billing, None, ())
            .await?
            .output
        {
            None => return Ok(()),
            Some(Work::Project(payer)) => return self.project_service(payer).await,
            Some(Work::Activate(payer)) => payer,
        };
        let deployment = match self.deployment(server).await {
            Ok(deployment) if deployment.audit_digest.is_some() => deployment,
            Ok(_) | Err(Error::Conflict) => return Ok(()),
            Err(error) => return Err(error),
        };
        let Some((setup, actor)) = write::<service::Claim>(&self.cells, organization)
            .await?
            .output
        else {
            return Ok(());
        };
        let billing = Arc::clone(self);
        let worker = Arc::clone(server);
        let result =
            organization_membership::with_policy(server, organization, move |lease| async move {
                billing
                    .activate(
                        &worker,
                        organization,
                        setup,
                        actor,
                        &deployment.fingerprint,
                        &lease,
                    )
                    .await
                    .map_err(|error| crate::app::Error::RepositoryBilling(Box::new(error)))
            })
            .await;
        match result {
            Ok(()) | Err(crate::app::Error::NotFound) => Ok(()),
            Err(crate::app::Error::RepositoryBilling(error)) => Err(*error),
            Err(error) => Err(Error::ActivationAuthority(Box::new(error))),
        }
    }

    async fn activate(
        &self,
        server: &Server,
        organization: Uuid,
        setup: Uuid,
        actor: Uuid,
        deployment: &str,
        lease: &CancellationToken,
    ) -> Result<(), Error> {
        let cells = server.cells().ok_or(crate::cells::Error::Unavailable)?;
        let catalog = server.catalog().ok_or(Error::Conflict)?;
        let (document, _) = catalog.load_snapshot().await.map_err(Error::AssetCatalog)?;
        let mut scopes = Vec::new();
        for record in document
            .repositories
            .iter()
            .filter(|r| r.organization_id() == Some(organization))
        {
            let Some(repository) = server.repositories.by_id(record.id) else {
                return Ok(());
            };
            if lease.is_cancelled()
                || record.visibility.value.is_public()
                || !matches_placement(&catalog, record, &repository)
            {
                return Ok(());
            }
            let generation =
                i64::try_from(record.placement_generation).map_err(|_| Error::Reconcile)?;
            type ActivationBaseline = (Uuid, i64, i64, String, Uuid, i64, Option<String>);
            let baseline: Option<ActivationBaseline> = query_as(
                "SELECT p.id,p.projected_sequence,p.projected_step,p.projected_root_digest,a.id,asset.sequence,asset.digest
                   FROM crab_billing_payload_baselines p JOIN crab_billing_asset_baselines a
                   USING (organization,repository,ownership_epoch,placement_generation,provider_namespace,prefix)
                   JOIN crab_billing_asset_projections asset ON asset.baseline=a.id
                  WHERE p.organization=$1 AND p.repository=$2 AND p.ownership_epoch=$3 AND p.placement_generation=$4
                    AND p.provider_namespace=$5 AND p.prefix=$6 AND p.retirement_event IS NULL AND a.retirement_event IS NULL
                    AND GREATEST(p.completed_at,a.completed_at)<=date_trunc('second',clock_timestamp())
                    AND p.completed_at IS NOT NULL AND a.completed_at IS NOT NULL AND p.projected_sequence IS NOT NULL",
            ).bind(organization).bind(record.id).bind(i64::from(record.ownership_epoch)).bind(generation)
                .bind(&catalog.root().provider_namespace).bind(repository.layout.repo_prefix())
                .fetch_optional(&self.pool).await?;
            let Some((
                git_baseline,
                git_sequence,
                git_step,
                root_digest,
                asset_baseline,
                asset_sequence,
                asset_digest,
            )) = baseline
            else {
                return Ok(());
            };
            if !native_heads_match(
                &cells,
                &repository,
                git_sequence,
                &root_digest,
                asset_sequence,
                asset_digest.as_deref(),
            )
            .await?
            {
                return Ok(());
            }
            scopes.push(Scope {
                repository: record.id,
                ownership_epoch: record.ownership_epoch,
                placement_generation: record.placement_generation,
                git_baseline,
                git_sequence,
                git_step,
                root_digest,
                asset_baseline,
                asset_sequence,
                asset_digest,
            });
        }
        let (latest, _) = catalog.load_snapshot().await.map_err(Error::AssetCatalog)?;
        if lease.is_cancelled() || latest.version != document.version {
            return Ok(());
        }
        if !setup_owner(server, organization, actor).await? {
            return Ok(());
        }
        scopes.sort_by_key(|scope| scope.repository);
        let manifest = serde_json::to_string(&scopes).map_err(Error::ActivationEncoding)?;
        let mut tx = self.pool.begin().await?;
        let current: Option<Uuid> = query_scalar(
            "SELECT organization FROM crab_billing_accounts WHERE organization=$1 AND setup_attempt=$2
             AND authorizing_actor=$3 AND payment_ready AND activated_at IS NULL FOR UPDATE",
        ).bind(organization).bind(setup).bind(actor).fetch_optional(&mut *tx).await?;
        if current.is_none() || lease.is_cancelled() {
            return Ok(());
        }
        // Take the same payer lock as delivery admission. Use a fresh statement
        // so a pre-activation request that committed while we waited is visible.
        // A quiet whole-second boundary keeps that traffic out of paid usage.
        let quiet:Option<i64>=query_scalar(
            "WITH cutoff AS MATERIALIZED (SELECT floor(EXTRACT(epoch FROM clock_timestamp()))::bigint AS start)
             SELECT start FROM cutoff WHERE NOT EXISTS (
                 SELECT 1 FROM crab_billing_deliveries d WHERE d.organization=$1 AND NOT d.export
                   AND (NOT d.terminal OR d.admitted_at>=cutoff.start
                        OR (d.confirmed_bytes>0 AND d.checkpointed_at>to_timestamp(cutoff.start))))"
        ).bind(organization).fetch_optional(&mut *tx).await?;
        let Some(activated) = quiet else {
            return Ok(());
        };
        if lease.is_cancelled() {
            return Ok(());
        }
        let evidence = service::Evidence {
            organization,
            attempt: setup,
            actor,
            deployment: deployment.to_owned(),
            activated,
            scopes: manifest,
        };
        if !write::<service::Activate>(&self.cells, evidence)
            .await?
            .output
        {
            return Ok(());
        }
        // Cellar owns the decision. Keep the admission lock until the usage
        // projection is visible. A failed commit leaves durable work for Next.
        let result=query(
            "UPDATE crab_billing_accounts SET activated_at=$2 WHERE organization=$1 AND activated_at IS NULL"
        ).bind(organization).bind(activated).execute(&mut *tx).await?;
        if result.rows_affected() != 1 {
            return Err(Error::Reconcile);
        }
        tx.commit().await?;
        write::<service::Projected>(&self.cells, (organization, activated, None)).await?;
        Ok(())
    }

    pub(super) async fn schedule_cancellation(
        &self,
        organization: Uuid,
    ) -> Result<(i64, i64), Error> {
        let terms = write::<service::Cancel>(&self.cells, organization)
            .await?
            .output
            .ok_or(Error::Conflict)?;
        self.project_service(organization).await?;
        Ok(terms)
    }

    async fn project_service(&self, payer: Uuid) -> Result<(), Error> {
        let account = self.account(payer).await?.ok_or(Error::Reconcile)?;
        let activated = account.activated_at.ok_or(Error::Reconcile)?;
        // Never move a previously projected cutoff or clear a concurrent
        // cancellation when replaying an interrupted activation.
        let result=query(
            "UPDATE crab_billing_accounts SET activated_at=$2,cancellation_at=coalesce(cancellation_at,$3),
                    export_ends_at=coalesce(export_ends_at,$4)
             WHERE organization=$1 AND payment_ready AND (activated_at IS NULL OR activated_at=$2)
               AND ($3::bigint IS NULL OR cancellation_at IS NULL OR (cancellation_at=$3 AND export_ends_at=$4))",
        ).bind(payer).bind(activated).bind(account.cancellation_at).bind(account.export_ends_at)
          .execute(&self.pool).await?;
        if result.rows_affected() != 1 {
            return Err(Error::Reconcile);
        }
        write::<service::Projected>(&self.cells, (payer, activated, account.cancellation_at))
            .await?;
        Ok(())
    }
}

// A Checkout completion or a delayed activation can outlive both the browser
// session and the owner's tenant access. Recheck the saved account at each step.
pub(super) async fn setup_owner(
    server: &Server,
    organization: Uuid,
    actor: Uuid,
) -> Result<bool, Error> {
    let check = async {
        let auth = server.auth.as_ref().ok_or(app::Error::NotFound)?;
        let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
        organization_membership::require_owner(&cells, Address::Organization(organization), actor)
            .await?;
        if !tenant_access::enrolled(server, organization, actor).await? {
            return Ok(false);
        }
        let identities = app::query_output(
            cells
                .query::<LookupIdentities>(Address::Directory, None, vec![actor])
                .await,
        )?;
        let [Some(identity)] = identities.as_slice() else {
            return Ok(false);
        };
        Ok(identity.issuer == auth.issuer()
            && !auth
                .account_state(&identity.subject)
                .await
                .map_err(|error| app::Error::IdentityAuthority(Box::new(error)))?
                .suspended)
    };
    match check.await {
        Err(app::Error::NotFound) => Ok(false),
        result => result.map_err(|error| Error::ActivationAuthority(Box::new(error))),
    }
}

#[cfg(test)]
mod tests {
    use super::eligible_origin;
    use crab_storage::StorageProviderKind::{Local, S3};

    #[test]
    fn deployment_approval_requires_a_versioned_server_on_s3() {
        let source = "a".repeat(40);
        assert!(eligible_origin(S3, "s3:managed", &source));
        assert!(!eligible_origin(S3, "s3:managed", "unknown"));
        assert!(!eligible_origin(Local, "local:managed", &source));
    }
}
