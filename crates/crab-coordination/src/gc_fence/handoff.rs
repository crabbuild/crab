//! Switch the publication domain without moving Git objects or invalidating read retention.

use super::*;

const GATE: &str = "publication-handoff-";

pub(super) fn is_gate(holder: &str) -> bool {
    holder.starts_with(GATE)
}

/// Object-store authority for one enrolled repository’s Git publishers.
#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PublicationRoot {
    global: String,
    generation: uuid::Uuid,
}

impl PublicationRoot {
    /// Read the current writer binding without initializing a GC domain.
    pub async fn load(store: &Arc<dyn ObjectStore>, repo: &str) -> Result<Option<Self>> {
        let path = gc_fence_path(repo)?;
        let (control, _) = load_control(store, &path).await?;
        Ok(control.publication)
    }

    /// Return the active shared content prefix.
    pub fn global(&self) -> &str {
        &self.global
    }

    /// Identify this exact tenure, even after migrating back to the same location.
    pub fn generation(&self) -> uuid::Uuid {
        self.generation
    }

    pub(super) fn validate(&self, path: &str) -> Result<()> {
        if self.generation.get_version_num() != 7 || push_locks_prefix(&self.global).is_err() {
            return Err(malformed(path, "invalid publication authority"));
        }
        Ok(())
    }

    pub(super) fn require(&self, global: &str) -> Result<()> {
        if self.global != global {
            return Err(CoordinationError::Configuration {
                key: "repository publication".into(),
                origin: "writer authority moved to another storage root; switch Git remotes".into(),
            });
        }
        Ok(())
    }
}

/// Short non-destructive exclusive admission. Hold only for the final state check.
/// The lease is deliberately private so it cannot authorize a GC sweep.
#[must_use]
pub struct PublicationHandoff(pub(super) GcFenceLease);

impl PublicationHandoff {
    /// Reject live publishers and pending decisions before checking the captured Git view.
    pub async fn acquire(store: &Arc<dyn ObjectStore>, repo: &str) -> Result<Self> {
        let holder = format!("{GATE}{}", uuid::Uuid::now_v7());
        sweep::acquire(store, repo, Duration::from_secs(30), holder, false)
            .await
            .map(Self)
    }

    /// Reopen admission without changing the active publisher.
    pub async fn abort(self) -> Result<()> {
        self.0.release().await
    }

    /// Set writer authority and reopen admission in one conditional write.
    ///
    /// Supply no predecessor only for initial enrollment. On an ambiguous
    /// provider error reread the binding before attempting another switch.
    pub async fn commit(
        self,
        previous: Option<&PublicationRoot>,
        global: &str,
    ) -> Result<PublicationRoot> {
        let inner = &self.0.inner;
        let result = async {
            let (control, _) = inner.control().await?;
            if control.publication.as_ref() != previous {
                return Err(conflict(&inner.path));
            }
            let root = PublicationRoot {
                global: global.to_owned(),
                generation: uuid::Uuid::now_v7(),
            };
            root.validate(&inner.path)?;
            // No publisher or competing cutover can change this control record
            // without displacing the unique acquisition checked again by mutate.
            sweep::mutate(inner, false, Some(&root)).await?;
            inner.released.store(true, Ordering::Release);
            Ok(root)
        }
        .await;
        if result.is_err()
            && let Err(error) = self.abort().await
        {
            tracing::warn!(%error, "failed to release publication gate after failed switch");
        }
        result
    }
}

/// Hold shared GC admission while copying or verifying a live snapshot.
/// This guard cannot authorize Git publication. The operation must observe
/// cancellation and drain started work before returning.
pub async fn retain_for_handoff<T, E>(
    store: &Arc<dyn ObjectStore>,
    domains: &[&str],
    cancel: &CancellationToken,
    operation: impl AsyncFnOnce(CancellationToken) -> std::result::Result<T, E>,
) -> std::result::Result<T, E>
where
    E: From<CoordinationError>,
{
    let scoped = cancel.child_token();
    let mut leases = Vec::new();
    let mut result = async {
        for domain in domains {
            let lease = GcFenceLease::acquire_writer(store, domain, DEFAULT_GC_FENCE_TTL).await?;
            let heartbeat =
                GcFenceHeartbeat::spawn(&lease, scoped.clone(), DEFAULT_GC_FENCE_TTL / 3);
            leases.push((lease, heartbeat));
        }
        operation(scoped).await
    }
    .await;
    for (lease, heartbeat) in leases.into_iter().rev() {
        heartbeat.stop().await;
        if let Err(error) = lease.release().await {
            if result.is_ok() {
                result = Err(error.into());
            } else {
                tracing::warn!(%error, "failed to release migration retention");
            }
        }
    }
    result
}
