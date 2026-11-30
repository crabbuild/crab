use std::{sync::Arc, time::Duration};

use reqwest::{Client, StatusCode, header, redirect::Policy};
use serde::Serialize;
use url::Url;

use super::{
    Server,
    mentions::{current_grants, recipient_has_grant},
};
use crate::{
    NotificationEmailConfig,
    app::{self, Error},
    cells::{
        Address, CellClient,
        directory::{
            notifications::email::{
                ClaimMail, FinishMail, Job, MailAttempt, MailDestination, MailFinish, MailPending,
            },
            notifications::email::{Consent, GetConsent},
        },
        repository::{GetIssue, collaboration::watches},
    },
};

#[derive(Debug, thiserror::Error)]
pub(super) enum DeliveryError {
    #[error(transparent)]
    Queue(#[from] Error),
    #[error("Notification account authority is unavailable")]
    Account(#[from] crate::auth::AuthError),
}

type Result<T> = std::result::Result<T, DeliveryError>;

mod invitations;
mod transfers;

const IDLE: Duration = Duration::from_secs(5);
const TIMEOUT: Duration = Duration::from_secs(10);
const RETRY_MS: u64 = 60_000;

pub(crate) struct Sender {
    client: Client,
    endpoint: Url,
    key: String,
    from: String,
    text: String,
    transfer_text: String,
    issue_transfer_text: String,
    invitation_text: String,
}

#[derive(Serialize)]
struct Message<'a> {
    from: &'a str,
    to: [&'a str; 1],
    subject: &'static str,
    text: &'a str,
}

impl Sender {
    pub(super) fn new(settings: &NotificationEmailConfig, public: &Url) -> crate::Result<Self> {
        let key = std::fs::read_to_string(&settings.api_key_file)?;
        let endpoint = Url::parse("https://api.resend.com/emails")
            .map_err(|error| crate::Error::Maintenance(Box::new(error)))?;
        Self::with_endpoint(
            settings.from.clone(),
            key.trim().to_owned(),
            public,
            endpoint,
        )
    }

    pub(crate) fn with_endpoint(
        from: String,
        key: String,
        public: &Url,
        endpoint: Url,
    ) -> crate::Result<Self> {
        if key.is_empty() || key.len() > 1024 || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(crate::Error::Config(
                "notification email API-key file is invalid",
            ));
        }
        let client = Client::builder()
            .timeout(TIMEOUT)
            .redirect(Policy::none())
            .build()
            .map_err(|error| crate::Error::Maintenance(Box::new(error)))?;
        let inbox = public
            .join("/-/notifications")
            .map_err(|error| crate::Error::Maintenance(Box::new(error)))?;
        let transfers = public
            .join("/-/notifications?tab=transfers")
            .map_err(|error| crate::Error::Maintenance(Box::new(error)))?;
        let invitations = public
            .join("/-/notifications?tab=organization-invitations")
            .map_err(|error| crate::Error::Maintenance(Box::new(error)))?;
        let issue_transfers = public
            .join("/-/notifications?reason=issue_transferred")
            .map_err(|error| crate::Error::Maintenance(Box::new(error)))?;
        Ok(Self {
            client,
            endpoint,
            key,
            from,
            // Email can outlive repository access. Keep discussion content in
            // the authenticated inbox, where access is checked on each read.
            text: format!("You have new activity in Crab.\n\nOpen your notifications: {inbox}\n"),
            transfer_text: format!(
                "You have a repository transfer offer in Crab.\n\nOpen your notifications: {transfers}\n"
            ),
            issue_transfer_text: format!(
                "An issue that mentions you moved to another repository.\n\nOpen your notifications: {issue_transfers}\n"
            ),
            invitation_text: format!(
                "You have an organization invitation in Crab.\n\nOpen your notifications: {invitations}\n"
            ),
        })
    }

    async fn send(&self, job: &Job, to: &str) -> Option<u64> {
        let (subject, text) = if job.invitation.is_some() {
            ("New organization invitation in Crab", &self.invitation_text)
        } else if job.transfer.is_some() {
            ("New repository transfer in Crab", &self.transfer_text)
        } else if job.issue_transfer.is_some() {
            ("Issue transferred in Crab", &self.issue_transfer_text)
        } else {
            ("New activity in Crab", &self.text)
        };
        let response = self
            .client
            .post(self.endpoint.clone())
            .bearer_auth(&self.key)
            .header("Idempotency-Key", job.id.provider_key())
            .json(&Message {
                from: &self.from,
                to: [to],
                subject,
                text,
            })
            .send()
            .await;
        let Ok(response) = response else {
            tracing::warn!("Notification email request failed");
            return Some(RETRY_MS);
        };
        let status = response.status();
        if status.is_success() {
            return None;
        }

        tracing::warn!(%status, "Notification email provider rejected the request");
        if status == StatusCode::BAD_REQUEST || status == StatusCode::UNPROCESSABLE_ENTITY {
            return None;
        }
        // Reusing the durable key and identical payload handles a lost reply
        // and a concurrent request for the same key at the provider.
        let retry_ms = response
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
            .map(|seconds| seconds.saturating_mul(1_000));
        Some(retry_ms.unwrap_or(RETRY_MS))
    }
}

pub(super) async fn run(server: Arc<Server>) -> crate::Result<()> {
    let Some(sender) = &server.email else {
        return Ok(());
    };
    let cells = server.cells().ok_or(crate::cells::Error::Unavailable)?;
    tokio::join!(
        run_delivery(&server, &cells, sender),
        transfers::run(&server, &cells),
        invitations::run(&server, &cells),
    );
    Ok(())
}

async fn run_delivery(server: &Server, cells: &CellClient, sender: &Sender) {
    let mut delay = IDLE;
    loop {
        tokio::select! {
            _ = server.cancellation.cancelled() => return,
            _ = tokio::time::sleep(delay) => {}
        }
        let result = tokio::select! {
            _ = server.cancellation.cancelled() => return,
            result = deliver_next(server, cells, sender) => result,
        };
        delay = match result {
            Ok(true) => Duration::from_millis(200),
            Ok(false) => IDLE,
            Err(error) => {
                tracing::warn!(%error, "Notification email queue is temporarily unavailable");
                IDLE
            }
        };
    }
}

pub(super) async fn deliver_next(
    server: &Server,
    cells: &CellClient,
    sender: &Sender,
) -> Result<bool> {
    if !server.preparation.ready() {
        return Ok(false);
    }
    if !app::query_output(
        cells
            .query::<MailPending>(Address::Directory, None, ())
            .await,
    )? {
        return Ok(false);
    }
    let Some(job) = app::command_output(
        cells
            .command::<ClaimMail>(Address::Directory, app::mutation_identity()?, ())
            .await,
    )?
    else {
        return Ok(false);
    };

    let attempt = MailAttempt {
        id: job.id,
        attempt: job.attempt,
    };
    let retry_after_ms = if can_deliver(server, cells, &job).await? {
        let address = app::query_output(
            cells
                .query::<MailDestination>(Address::Directory, None, attempt)
                .await,
        )?;
        if !server.preparation.ready() {
            return Ok(false);
        }
        if let Some(address) = address {
            sender.send(&job, &address).await
        } else {
            None
        }
    } else {
        None
    };
    if !server.preparation.ready() {
        return Ok(false);
    }
    app::command_output(
        cells
            .command::<FinishMail>(
                Address::Directory,
                app::mutation_identity()?,
                MailFinish {
                    attempt,
                    retry_after_ms,
                },
            )
            .await,
    )?;
    Ok(true)
}

async fn can_deliver(server: &Server, cells: &CellClient, job: &Job) -> Result<bool> {
    let Some(auth) = server.auth.as_ref() else {
        return Ok(false);
    };
    let consent = app::query_output(
        cells
            .query::<GetConsent>(Address::Directory, None, job.id.actor)
            .await,
    )?;
    let Some(consent) = consent else {
        return Ok(false);
    };
    let expected = Consent::original(
        &auth.configured_client_for_import()?,
        consent.identity.clone(),
    )
    .map_err(Error::Cell)?;
    if consent != expected
        || auth
            .account_suspended(
                job.id.actor,
                &consent.identity.issuer,
                &consent.identity.subject,
            )
            .await?
    {
        return Ok(false);
    }
    let identity = &consent.identity;
    if let Some(source) = job.transfer {
        return Ok(!auth
            .account_suspended(job.id.actor, &identity.issuer, &identity.subject)
            .await?
            && transfers::still_pending(server, job.repository, source, job.id.actor).await?);
    }
    if let Some(source) = job.invitation {
        return Ok(crate::auth::tenant_access::account(
            cells,
            source.organization,
            Some(job.id.actor),
        )
        .await?
            && invitations::pending(cells, source.organization, job.id.actor)
                .await?
                .is_some_and(|current| {
                    current.version == source.version
                        && current.created_at_ms == source.created_at_ms
                }));
    }
    let Some(repo) = server.repositories.by_id(job.repository) else {
        return Ok(false);
    };
    if let Some(source) = job.issue_transfer {
        let Some(origin) = server.repositories.by_id(source.origin) else {
            return Ok(false);
        };
        let cell = app::repository_cell(server, &repo)?;
        if app::query_output(
            cell.client
                .query::<GetIssue>(&cell.target, None, source.number)
                .await,
        )?
        .is_none()
        {
            return Ok(false);
        }
        // The receiver can act on the link only while both grants are current.
        let Some(grants) = current_grants(server, &origin).await? else {
            return Ok(false);
        };
        if !recipient_has_grant(server, &grants, job.id.actor, Some(identity)).await? {
            return Ok(false);
        }
    }
    let Some(grants) = current_grants(server, &repo).await? else {
        return Ok(false);
    };
    if !recipient_has_grant(server, &grants, job.id.actor, Some(identity)).await? {
        return Ok(false);
    }
    let preference = app::query_output(
        cells
            .query::<watches::Get>(Address::Repository(repo.id), None, job.id.actor)
            .await,
    )?;
    if preference.mode == watches::Mode::Muted {
        return Ok(false);
    }
    Ok(!auth
        .account_suspended(job.id.actor, &identity.issuer, &identity.subject)
        .await?)
}

#[cfg(test)]
pub(in crate::server) mod tests;
