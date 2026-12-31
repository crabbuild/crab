use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use crate::cells::billing::{meter, webhooks};
use axum::{
    body::{Body, BodyDataStream, Bytes},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use futures_util::{StreamExt, stream};
use uuid::Uuid;

use super::{Billing, Error, egress::Grant};

pub(super) const CHECKPOINT_BYTES: usize = 8 * 1024 * 1024;
const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(5);
const IDLE_HEARTBEAT: Duration = Duration::from_secs(60);
pub(crate) const GIT_PACK_RESPONSE: &str = "x-crab-internal-git-pack";
pub(crate) const METER_REVISION: i32 = 1;
pub(crate) const STALE_CHECKPOINT_SECONDS: i64 = 15 * 60;

#[derive(Clone, Copy)]
pub(crate) enum Surface {
    Git,
    Lfs,
    Browser,
    CatalogS3,
}

impl Surface {
    fn name(self) -> &'static str {
        match self {
            Self::Git => "git",
            Self::Lfs => "lfs",
            Self::Browser => "browser",
            Self::CatalogS3 => "catalog_s3",
        }
    }
}

pub(crate) struct Delivery {
    pub(crate) organization: Uuid,
    pub(crate) repository: Uuid,
    pub(crate) ownership_epoch: u32,
    pub(crate) placement_generation: u64,
    pub(crate) repository_name: String,
}

impl Delivery {
    pub(super) fn source(&self, placement: u64) -> Result<meter::Source, Error> {
        Ok(meter::Source {
            organization: self.organization,
            repository: self.repository,
            repository_name: Some(self.repository_name.clone()),
            ownership_epoch: i64::from(self.ownership_epoch),
            placement_generation: Some(i64::try_from(placement).map_err(|_| Error::Reconcile)?),
        })
    }

    pub(crate) fn for_repository(repository: &crate::repository::Repository) -> Option<Self> {
        Some(Self {
            organization: repository.owning_organization()?,
            repository: repository.id,
            ownership_epoch: repository.ownership_epoch,
            placement_generation: repository.identity.placement_generation(),
            repository_name: repository.config.name.clone(),
        })
    }
}

pub(crate) fn payload(method: &axum::http::Method, path: &str) -> Option<Surface> {
    use axum::http::Method;
    if let Some(tail) = crate::git::transport_tail(path) {
        return match *method {
            Method::POST if tail == "git-upload-pack" => Some(Surface::Git),
            Method::GET => tail
                .strip_prefix("info/lfs/objects/")
                .filter(|oid| oid.len() == 64 && oid.bytes().all(|byte| byte.is_ascii_hexdigit()))
                .map(|_| Surface::Lfs),
            _ => None,
        };
    }
    if method != Method::GET {
        return None;
    }
    (path.starts_with("/api/discussion-attachments/")
        || path
            .strip_prefix("/api/repos/")
            .and_then(|rest| rest.splitn(3, '/').nth(2))
            .is_some_and(|tail| {
                matches!(
                    tail,
                    "archive"
                        | "blob"
                        | "asset"
                        | "lfs-content"
                        | "crab-content"
                        | "datasets/parquet"
                ) || tail.starts_with("datasets/content/")
                    || tail
                        .strip_prefix("releases/")
                        .and_then(|release| release.split_once("/assets/"))
                        .is_some_and(|(number, asset)| {
                            number.parse::<u64>().is_ok() && Uuid::parse_str(asset).is_ok()
                        })
            }))
    .then_some(Surface::Browser)
}

impl Billing {
    #[cfg(test)]
    pub(crate) async fn deliveries(&self, payer: Uuid) -> Vec<meter::Attempt> {
        let current = super::Period::at(time::OffsetDateTime::now_utc()).unwrap();
        self.read::<crate::cells::billing::usage::Attempts>((payer, current.start, None))
            .await
            .unwrap()
    }

    pub(super) async fn fence_stale_deliveries(&self) -> Result<(), Error> {
        if self
            .read::<webhooks::InspectQueue>(())
            .await?
            .stale_delivery
        {
            super::write::<meter::Fence>(&self.cells, ()).await?;
        }
        Ok(())
    }

    pub(crate) async fn observe(
        &self,
        target: Delivery,
        surface: Surface,
        response: Response,
    ) -> Response {
        // Archive and dataset routes can report preparation as HTTP 202.
        // Only an actual full or range payload can open a delivery attempt.
        if !matches!(
            response.status(),
            StatusCode::OK | StatusCode::PARTIAL_CONTENT
        ) || http_body::Body::is_end_stream(response.body())
        {
            return response;
        }
        // Unenrolled repositories must not generate durable admission receipts.
        match self.account(target.organization).await {
            Ok(None) => response,
            Ok(Some(_)) => observe(&self.cells, target, surface, response).await,
            Err(error) => {
                tracing::warn!(%error,"Could not check delivery enrollment");
                StatusCode::SERVICE_UNAVAILABLE.into_response()
            }
        }
    }
}

async fn begin_delivery(
    cells: &crate::cells::CellClient,
    target: &Delivery,
    surface: Surface,
) -> Result<Option<Segment>, Error> {
    let attempt = Uuid::now_v7();
    let source = target.source(target.placement_generation)?;
    // Start the timer before dispatch. Waiting for a durable reply must
    // never extend a segment beyond its UTC service cutoff.
    let before = Instant::now();
    let input = (source, attempt, surface.name().to_owned());
    match super::write::<meter::Admit>(cells, input).await?.output {
        meter::Admission::Unmanaged => Ok(None),
        meter::Admission::Expired => Err(Error::ExportExpired),
        meter::Admission::Open {
            end,
            remaining_ms,
            expires,
        } => {
            let delay = u64::try_from(remaining_ms).map_err(|_| Error::InvalidPeriod)?;
            Ok(Some(Segment {
                attempt,
                end,
                deadline: before + Duration::from_millis(delay),
                expires,
            }))
        }
    }
}

pub(super) async fn observe(
    cells: &Arc<crate::cells::CellClient>,
    target: Delivery,
    surface: Surface,
    response: Response,
) -> Response {
    let segment = match begin_delivery(cells, &target, surface).await {
        Ok(Some(segment)) => segment,
        Ok(None) => return response,
        Err(Error::ExportExpired) => {
            return super::http::repository_rejection(Error::ExportExpired);
        }
        Err(error) => {
            tracing::warn!(%error, "Could not open billing delivery observation");
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    };
    let (parts, body) = response.into_parts();
    let flow = Transfer {
        cells: Arc::clone(cells),
        target,
        surface,
        segment,
        remaining_hint: http_body::Body::size_hint(&body).lower(),
        grant: None,
        source: body.into_data_stream(),
        remainder: Bytes::new(),
        emitted: 0,
        checkpointed: 0,
        last_checkpoint: Instant::now(),
        closed: false,
    };
    let body = Body::from_stream(stream::unfold(Some(flow), async |next| {
        let mut next = next?;
        match next.next().await {
            Ok(Some(data)) => Some((Ok(data), Some(next))),
            Ok(None) => None,
            Err(error) => Some((Err(error), None)),
        }
    }));
    Response::from_parts(parts, body)
}

#[cfg(test)]
#[test]
fn raw_browser_download_routes_are_payloads_but_metadata_and_head_are_not() {
    use axum::http::Method;

    for tail in [
        "blob",
        "asset",
        "archive",
        "datasets/parquet",
        "datasets/content/0123456789abcdef0123456789abcdef01234567/crab/66696c65.parquet",
    ] {
        let path = format!("/api/repos/team/repository/{tail}");
        assert!(payload(&Method::GET, &path).is_some(), "{tail}");
        assert!(payload(&Method::HEAD, &path).is_none(), "{tail}");
    }
    for tail in [
        "datasets/source",
        "datasets/rows",
        "datasets/index",
        "file-preview",
    ] {
        assert!(
            payload(&Method::GET, &format!("/api/repos/team/repository/{tail}")).is_none(),
            "{tail}"
        );
    }
}

struct Segment {
    attempt: Uuid,
    end: i64,
    deadline: Instant,
    expires: bool,
}

struct Transfer {
    cells: Arc<crate::cells::CellClient>,
    target: Delivery,
    surface: Surface,
    segment: Segment,
    source: BodyDataStream,
    remaining_hint: u64,
    grant: Option<Grant>,
    remainder: Bytes,
    emitted: i64,
    checkpointed: i64,
    last_checkpoint: Instant,
    closed: bool,
}

impl Transfer {
    fn checkpoint_deadline(&self) -> Instant {
        let interval = if self.emitted == self.checkpointed {
            IDLE_HEARTBEAT
        } else {
            CHECKPOINT_INTERVAL
        };
        self.last_checkpoint + interval
    }

    async fn next(&mut self) -> Result<Option<Bytes>, Box<dyn std::error::Error + Send + Sync>> {
        while self.remainder.is_empty() {
            let limit = self.checkpoint_deadline().min(self.segment.deadline);
            let frame = tokio::select! {
                frame = self.source.next() => frame,
                () = tokio::time::sleep_until(limit.into()), if !self.closed => {
                    // Flush an emitted tail even while the origin stalls. At
                    // rollover, waiting for the next frame must not wedge the old period.
                    let rollover = Instant::now() >= self.segment.deadline;
                    self.checkpoint(rollover).await?;
                    if rollover && self.segment.expires {
                        return Err(Error::ExportExpired.into());
                    }
                    continue;
                }
            };
            match frame {
                Some(Ok(bytes)) => self.remainder = bytes,
                Some(Err(error)) => {
                    if !self.closed {
                        self.checkpoint(true).await?;
                    }
                    return Err(error.into());
                }
                None => {
                    if !self.closed {
                        self.checkpoint(true).await?;
                    }
                    return Ok(None);
                }
            }
        }
        let room = loop {
            if Instant::now() >= self.segment.deadline {
                if !self.closed {
                    self.checkpoint(true).await?;
                }
                if self.segment.expires {
                    return Err(Error::ExportExpired.into());
                }
                self.segment = begin_delivery(&self.cells, &self.target, self.surface)
                    .await?
                    .ok_or(Error::Conflict)?;
                self.grant = None;
                self.emitted = 0;
                self.checkpointed = 0;
                self.last_checkpoint = Instant::now();
                self.closed = false;
                if Instant::now() >= self.segment.deadline {
                    return Err(Error::Conflict.into());
                }
            }
            let pending = self.emitted - self.checkpointed;
            let due = self.checkpoint_deadline();
            if pending >= CHECKPOINT_BYTES as i64 || Instant::now() >= due {
                self.checkpoint(false).await?;
                continue;
            }
            let room = CHECKPOINT_BYTES - pending as usize;
            if let Some(grant) = &mut self.grant
                && grant.available()
            {
                let count = room.min(grant.remaining).min(self.remainder.len());
                grant.remaining -= count;
                break count;
            }
            // Reserve only known payload. After waiting, recheck the segment,
            // export deadline and checkpoint before yielding even one byte.
            let wanted = self
                .remaining_hint
                .max(self.remainder.len() as u64)
                .min(room as u64);
            let grant = Grant::reserve(
                &self.cells,
                self.target.organization,
                wanted as usize,
                self.segment.end,
            );
            // A busy payer must not delay the last emitted checkpoint. An
            // abandoned allocation expires without creating billable usage.
            let Ok(result) =
                tokio::time::timeout_at(due.min(self.segment.deadline).into(), grant).await
            else {
                continue;
            };
            self.grant = result?;
            if self.grant.is_none() {
                self.segment.deadline = Instant::now();
            }
        };
        let bytes = self.remainder.split_to(room);
        self.remaining_hint = self.remaining_hint.saturating_sub(bytes.len() as u64);
        self.emitted = self
            .emitted
            .checked_add(bytes.len() as i64)
            .ok_or(Error::InvalidPeriod)?;
        Ok(Some(bytes))
    }

    async fn checkpoint(&mut self, terminal: bool) -> Result<(), Error> {
        persist(&self.cells, self.segment.attempt, self.emitted, terminal).await?;
        self.checkpointed = self.emitted;
        self.last_checkpoint = Instant::now();
        self.closed = terminal;
        Ok(())
    }
}

impl Drop for Transfer {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        let cells = Arc::clone(&self.cells);
        let attempt = self.segment.attempt;
        let emitted = self.emitted;
        tokio::spawn(async move {
            if let Err(error) = persist(&cells, attempt, emitted, true).await {
                tracing::warn!(%error, %attempt, "Billing delivery termination remains incomplete");
            }
        });
    }
}

async fn persist(
    cells: &crate::cells::CellClient,
    attempt: Uuid,
    bytes: i64,
    terminal: bool,
) -> Result<(), Error> {
    if !super::write::<meter::Checkpoint>(cells, (attempt, bytes, terminal))
        .await?
        .output
    {
        return Err(Error::Conflict);
    }
    Ok(())
}
