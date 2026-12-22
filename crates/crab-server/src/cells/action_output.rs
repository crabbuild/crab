//! Retirement-confirmed cleanup of immutable Actions outputs.
use super::{Error, Result, action_artifacts, action_logs, actions::Key, application::Transaction};
use crate::server::Server;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Target {
    Artifact(Uuid),
    Logs {
        job: usize,
        start: usize,
        end: usize,
    },
}

impl Target {
    pub(super) fn collected(self, ctx: &Transaction<'_>) -> Result<()> {
        match self {
            Self::Artifact(id) => action_artifacts::collected(ctx, id),
            Self::Logs { job, start, end } => action_logs::collected(ctx, job, start, end),
        }
    }
}

// This request comes only from an ActionRun alarm after confirmed retirement.
// The worker never needs an executor key or a live workflow approval.
pub(crate) struct Delete {
    pub key: Key,
    pub epoch: u32,
    pub target: Target,
    pub done: tokio::sync::oneshot::Sender<()>,
}

impl Delete {
    pub(crate) async fn collect(self, server: &Server) -> Result<()> {
        let repo = server
            .repositories
            .by_id(self.key.repository)
            .filter(|r| r.ownership_epoch == self.epoch)
            .ok_or(Error::AccessDenied)?;
        let paths = match self.target {
            Target::Artifact(id) => vec![action_artifacts::path(&repo, self.key, id)],
            Target::Logs { job, start, end } => (start..end)
                .map(|cursor| action_logs::path(&repo, self.key, job, cursor))
                .collect(),
        };
        // The provider retries transport failures and the ActionRun alarm
        // owns redelivery. A second retry loop here can outlive the alarm's
        // acknowledgement window and stall unrelated source work.
        let store = repo.store.with_retry_policy(crab_storage::RetryPolicy {
            max_attempts: 1,
            ..crab_storage::RetryPolicy::DEFAULT
        });
        for target in &paths {
            match store.delete(target).await {
                Ok(()) | Err(crab_storage::StorageError::NotFound { .. }) => {}
                Err(error) => return Err(Error::sdk(error)),
            }
        }
        if let Some(billing) = &server.billing {
            billing
                .release_collected(
                    &repo,
                    &paths.iter().map(ToString::to_string).collect::<Vec<_>>(),
                )
                .await
                .map_err(Error::sdk)?;
        }
        let _ = self.done.send(());
        Ok(())
    }
}
