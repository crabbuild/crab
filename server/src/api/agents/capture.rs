//! Capture the selected branch under the same publication authority as manual Actions.
use super::*;
use crate::git::receive::{ActionSource, ReceiveError, fence::Fence};
use std::collections::BTreeSet;

impl Writer<'_> {
    // The parent is server-reserved. A restored or externally populated
    // repository must still prove that every private ref has a matching owner.
    pub(super) async fn preflight(&self) -> Result<()> {
        let view = self.repo.open_ref_view().await?;
        let pins = app::query_output(
            self.cell
                .client
                .query::<queue::Pins>(self.repo.id, None, ())
                .await,
        )?;
        for (name, commit) in view.refs().range(crate::git::AGENT_SESSIONS.to_owned()..) {
            let Some(tail) = name.strip_prefix(crate::git::AGENT_SESSIONS) else {
                break;
            };
            if (tail.is_empty() || tail.starts_with('/'))
                && !pins.iter().any(|p| {
                    p.key.repository == self.repo.id
                        && &crate::git::agent_root(p.key.session) == name
                        && &p.commit == commit
                })
            {
                return Err(Error::Conflict);
            }
        }
        Ok(())
    }

    pub(super) async fn capture(&self, key: Key, source: &Source) -> Result<()> {
        let server = self.server;
        let repo = &self.repo;
        if key.repository != repo.id || source.capture != Some(key) {
            return Err(Error::NotFound);
        }
        self.permit(key.session, source).await?;
        let failed = |error| Error::ActionSource(Box::new(error));
        let plan = ActionSource::agent(key, &source.head).map_err(failed)?;
        let fence = Fence::start(server, None, repo, &server.cancellation)
            .await
            .map_err(failed)?;
        if plan.receipt(repo).await.map_err(failed)?.is_none() {
            let head = repo.open_ref_view().await?.head().to_owned();
            let refs = BTreeSet::from([head.clone(), source.branch.clone()]);
            let capture = &plan;
            let result = capture
                .with_leases(server, repo, refs.clone(), |writers, cancel| async move {
                    let live = repo.ref_view_for_refs(&refs).await?;
                    if live.head() != head || live.refs().get(&source.branch) != Some(&source.head)
                    {
                        return Err(ReceiveError::BranchChanged);
                    }
                    self.permit(key.session, source).await?;
                    if cancel.is_cancelled() {
                        return Err(ReceiveError::Cancelled);
                    }
                    Box::pin(capture.publish(
                        server,
                        repo,
                        fence.as_ref(),
                        &writers,
                        &cancel,
                        Vec::new(),
                    ))
                    .await
                })
                .await;
            // A duplicate attempt may observe the marker between lookup and lease.
            if let Err(error) = result
                && plan.receipt(repo).await.map_err(failed)?.is_none()
            {
                return Err(failed(error));
            }
        }
        let root = crate::git::agent_root(key.session);
        if repo.ref_oid(&root).await?.as_ref() != Some(&source.head) {
            return Err(Error::Conflict);
        }
        self.permit(key.session, source).await?;
        Ok(())
    }
}
