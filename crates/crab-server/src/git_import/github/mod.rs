//! One-time GitHub REST import after the verified Git destination is available.

mod payload;

use super::{
    ImportAccount, ImportContext, ImportError, ValidatedImport,
    jobs::{self, GitHubProgress, GitHubStage, State},
    remote::Remote,
    source,
};
use crate::{
    app,
    cells::repository::github_import::{BATCH, Import, ReviewSources},
    server::Server,
};
use tokio_util::sync::CancellationToken;

pub(super) async fn run(
    server: &Server,
    context: &ImportContext,
    job: &jobs::Writer,
    request: &ValidatedImport,
    account: &ImportAccount,
    mut progress: GitHubProgress,
    cancellation: &CancellationToken,
) {
    let result = {
        let work = async {
            let _slot = context
                .github_slots
                .acquire()
                .await
                .map_err(|_| ImportError::Unavailable)?;
            let repo = source::github_repository(&request.source)?;
            let origin = "https://api.github.com";
            #[cfg(test)]
            let origin = context
                .github_fixture
                .get()
                .map_or(origin, |(_, api)| api.as_str());
            let remote = Remote::new(&format!("{origin}/repos/{repo}"), request.token.as_deref())?;
            progress.state = State::Running;
            job.github_progress(&progress).await?;
            copy(server, job, account, &remote, &mut progress).await
        };
        let run = async {
            tokio::select! {
                () = cancellation.cancelled() => Err(ImportError::Cancelled),
                result = work => result,
            }
        };
        job.with_heartbeat(cancellation, run).await
    };
    match result {
        Ok(()) => progress.state = State::Succeeded,
        Err(error) => {
            progress.state = State::Failed;
            progress.message = Some(match error {
                ImportError::Git(_) => "GitHub request failed. Check the API rate limit and token read access to issues and pull requests, then resume.",
                ImportError::NotFound | ImportError::DestinationChanged => "Check the original destination, visibility and admin access before resuming.",
                ImportError::Cancelled => "The worker stopped. Resume the GitHub import to continue.",
                _ => "Could not import this GitHub page. Check the server logs before resuming.",
            }.into());
            tracing::warn!(job = %job.key().id, error = ?error, "GitHub discussion import failed");
        }
    }
    if let Err(error) = job.github_progress(&progress).await {
        tracing::warn!(error = ?error, "GitHub import status write failed");
    }
}

async fn copy(
    server: &Server,
    job: &jobs::Writer,
    account: &ImportAccount,
    remote: &Remote,
    progress: &mut GitHubProgress,
) -> Result<(), ImportError> {
    let id = job.key().repository_id()?;
    let status = job.status().await;
    let mut principal = account.principal.clone();
    principal.allow_public_reads();
    let mut sources = Vec::new().into_iter();
    loop {
        let repo = server
            .repositories
            .by_id(id)
            .ok_or(ImportError::DestinationChanged)?;
        if repo.config.owner != status.owner
            || repo.config.name != status.name
            || repo.organization != account.organization.map(|org| org.id)
        {
            return Err(ImportError::DestinationChanged);
        }
        let routed = app::repository_cell(server, &repo)?;
        let stage = progress.stage;
        let mut pull = None;
        let resource = match stage {
            GitHubStage::Labels => "labels".to_owned(),
            GitHubStage::Issues => "issues".to_owned(),
            GitHubStage::Pulls => "pulls".to_owned(),
            GitHubStage::Comments => "issues/comments".to_owned(),
            GitHubStage::InlineComments => "pulls/comments".to_owned(),
            GitHubStage::Reviews => {
                if progress.reviewed_pulls == progress.counts.pulls {
                    return Ok(());
                }
                if sources.as_slice().is_empty() {
                    sources = app::query_output(
                        routed
                            .client
                            .query::<ReviewSources>(&routed.target, None, progress.reviewed_pulls)
                            .await,
                    )?
                    .into_iter();
                }
                let number = *sources
                    .as_slice()
                    .first()
                    .ok_or(ImportError::DestinationChanged)?;
                pull = Some(number);
                format!("pulls/{number}/reviews")
            }
        };
        let body = remote.github_page(&resource, progress.page).await?;
        let (items, last) = tokio::task::spawn_blocking(move || payload::parse(stage, pull, &body))
            .await
            .map_err(|error| ImportError::Io(std::io::Error::other(error)))??;
        let mut items = items.into_iter();
        while !items.as_slice().is_empty() {
            let batch = items.by_ref().take(BATCH).collect();
            job.verify_github().await?;
            let membership = app::membership(server, &principal, &repo).await?;
            // Git is already writable. Stop a private copy if an administrator
            // has since made this destination public.
            if !status.visibility.is_public() && membership.principal.reads_public(id) {
                return Err(ImportError::DestinationChanged);
            }
            if !membership.principal.can_admin(id) {
                return Err(ImportError::NotFound);
            }
            if let Some(organization) = account.organization {
                organization.require_writable(server).await?;
            }
            progress.counts = app::command_output(
                routed
                    .client
                    .command::<Import>(&routed.target, app::mutation_identity()?, batch)
                    .await,
            )?;
        }
        if !last {
            progress.page = progress
                .page
                .checked_add(1)
                .ok_or(ImportError::Unavailable)?;
        } else {
            progress.page = 1;
            progress.stage = match stage {
                GitHubStage::Labels => GitHubStage::Issues,
                GitHubStage::Issues => GitHubStage::Pulls,
                GitHubStage::Pulls => GitHubStage::Comments,
                GitHubStage::Comments => GitHubStage::InlineComments,
                GitHubStage::InlineComments => GitHubStage::Reviews,
                GitHubStage::Reviews => {
                    sources.next();
                    progress.reviewed_pulls += 1;
                    // A review endpoint is per PR. Bound status writes even for
                    // thousands of empty lists. Failure also saves the cursor.
                    if !progress.reviewed_pulls.is_multiple_of(25) {
                        continue;
                    }
                    GitHubStage::Reviews
                }
            };
        }
        job.github_progress(progress).await?;
    }
}
