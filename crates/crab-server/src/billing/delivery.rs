use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    body::{Body, BodyDataStream, Bytes},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use futures_util::{StreamExt, stream};
use sqlx_core::query::query;
use time::OffsetDateTime;
use uuid::Uuid;

use super::{Billing, Error};

const CHECKPOINT_BYTES: usize = 8 * 1024 * 1024;
const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(5);
const IDLE_HEARTBEAT: Duration = Duration::from_secs(60);
pub(crate) const GIT_PACK_RESPONSE: &str = "x-crab-internal-git-pack";
pub(super) const METER_REVISION: i32 = 1;
pub(super) const STALE_CHECKPOINT_SECONDS: i64 = 15 * 60;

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
    pub(super) async fn fence_stale_deliveries(&self) -> Result<(), Error> {
        query(
            "UPDATE crab_billing_deliveries SET incomplete = true WHERE attempt IN (
                SELECT attempt FROM crab_billing_deliveries
                WHERE NOT terminal AND NOT incomplete
                  AND checkpointed_at < NOW() - $1::bigint * interval '1 second'
                ORDER BY checkpointed_at, attempt LIMIT 400 FOR UPDATE SKIP LOCKED
             )",
        )
        .bind(STALE_CHECKPOINT_SECONDS)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn begin_delivery(
        &self,
        target: &Delivery,
        surface: Surface,
    ) -> Result<Option<Segment>, Error> {
        let attempt = Uuid::now_v7();
        let placement = i64::try_from(target.placement_generation).map_err(|_| Error::Reconcile)?;
        // Take the payer lock before sampling time. A request waiting behind a
        // period close must enter the new period, even if its SQL started earlier.
        let opened: Option<(Option<Uuid>, bool, i64, bool)> =
            sqlx_core::query_as::query_as(
            "WITH account AS MATERIALIZED (
                SELECT organization, cancellation_at, export_ends_at
                FROM crab_billing_accounts WHERE organization = $2 FOR SHARE
             ), clock AS MATERIALIZED (
                SELECT account.*, clock_timestamp() AS admitted FROM account
             ), admission AS (
                SELECT floor(EXTRACT(epoch FROM admitted))::bigint AS admitted_at,
                    organization, export_ends_at, cancellation_at,
                    EXTRACT(epoch FROM (month AT TIME ZONE 'UTC'))::bigint AS period_start,
                    EXTRACT(epoch FROM ((month + INTERVAL '1 month') AT TIME ZONE 'UTC'))::bigint AS month_end,
                    COALESCE(to_timestamp(cancellation_at) <= admitted, false) AS export,
                    COALESCE(to_timestamp(export_ends_at) <= admitted, false) AS expired
                FROM clock CROSS JOIN LATERAL (VALUES (date_trunc('month', admitted AT TIME ZONE 'UTC'))) AS utc(month)
             ), opened AS (
                INSERT INTO crab_billing_deliveries
                    (attempt, organization, repository, ownership_epoch, period_start,
                     repository_name, admitted_at, export, placement_generation, meter_revision, surface)
                SELECT $1, organization, $3, $4, period_start, $5, admitted_at, export, $6, $7, $8
                FROM admission WHERE NOT expired
                RETURNING attempt
             )
             SELECT (SELECT attempt FROM opened), expired,
                    LEAST(month_end, CASE WHEN export THEN export_ends_at ELSE cancellation_at END),
                    COALESCE(export AND export_ends_at <= month_end, false)
             FROM admission",
        )
        .bind(attempt)
        .bind(target.organization)
        .bind(target.repository)
        .bind(i64::from(target.ownership_epoch))
        .bind(&target.repository_name)
        .bind(placement)
        .bind(METER_REVISION)
        .bind(surface.name())
        .fetch_optional(&self.pool)
        .await?;
        let Some((attempt, expired, end, expires)) = opened else {
            return Ok(None);
        };
        if expired {
            return Err(Error::ExportExpired);
        }
        Ok(Some(Segment {
            attempt: attempt.ok_or(Error::Conflict)?,
            end: OffsetDateTime::from_unix_timestamp(end).map_err(|_| Error::InvalidPeriod)?,
            expires,
        }))
    }

    pub(crate) async fn observe(
        self: &Arc<Self>,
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
        let segment = match self.begin_delivery(&target, surface).await {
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
            billing: Arc::clone(self),
            target,
            surface,
            segment,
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
    end: OffsetDateTime,
    expires: bool,
}

struct Transfer {
    billing: Arc<Billing>,
    target: Delivery,
    surface: Surface,
    segment: Segment,
    source: BodyDataStream,
    remainder: Bytes,
    emitted: i64,
    checkpointed: i64,
    last_checkpoint: Instant,
    closed: bool,
}

impl Transfer {
    async fn next(&mut self) -> Result<Option<Bytes>, Box<dyn std::error::Error + Send + Sync>> {
        while self.remainder.is_empty() {
            let pending = self.emitted != self.checkpointed;
            let interval = if pending {
                CHECKPOINT_INTERVAL
            } else {
                IDLE_HEARTBEAT
            };
            let limit = self.last_checkpoint + interval;
            let remaining = Duration::try_from(self.segment.end - OffsetDateTime::now_utc())
                .unwrap_or_default();
            let end = Instant::now() + remaining;
            let frame = tokio::select! {
                frame = self.source.next() => frame,
                () = tokio::time::sleep_until(limit.min(end).into()), if !self.closed => {
                    // Flush an emitted tail even while the origin stalls. At
                    // rollover, waiting for the next frame must not wedge the old period.
                    let rollover = OffsetDateTime::now_utc() >= self.segment.end;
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
        loop {
            if OffsetDateTime::now_utc() >= self.segment.end {
                if !self.closed {
                    self.checkpoint(true).await?;
                }
                if self.segment.expires {
                    return Err(Error::ExportExpired.into());
                }
                self.segment = self
                    .billing
                    .begin_delivery(&self.target, self.surface)
                    .await?
                    .ok_or(Error::Conflict)?;
                self.emitted = 0;
                self.checkpointed = 0;
                self.last_checkpoint = Instant::now();
                self.closed = false;
                if OffsetDateTime::now_utc() >= self.segment.end {
                    return Err(Error::Conflict.into());
                }
            }
            let pending = self.emitted - self.checkpointed;
            if pending >= CHECKPOINT_BYTES as i64
                || self.last_checkpoint.elapsed() >= IDLE_HEARTBEAT
                || pending > 0 && self.last_checkpoint.elapsed() >= CHECKPOINT_INTERVAL
            {
                self.checkpoint(false).await?;
                continue;
            }
            break;
        }
        let room = CHECKPOINT_BYTES - (self.emitted - self.checkpointed) as usize;
        let bytes = self.remainder.split_to(self.remainder.len().min(room));
        self.emitted = self
            .emitted
            .checked_add(bytes.len() as i64)
            .ok_or(Error::InvalidPeriod)?;
        Ok(Some(bytes))
    }

    async fn checkpoint(&mut self, terminal: bool) -> Result<(), Error> {
        persist(&self.billing, self.segment.attempt, self.emitted, terminal).await?;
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
        let billing = Arc::clone(&self.billing);
        let attempt = self.segment.attempt;
        let emitted = self.emitted;
        tokio::spawn(async move {
            if let Err(error) = persist(&billing, attempt, emitted, true).await {
                tracing::warn!(%error, %attempt, "Billing delivery termination remains incomplete");
            }
        });
    }
}

async fn persist(
    billing: &Billing,
    attempt: Uuid,
    bytes: i64,
    terminal: bool,
) -> Result<(), Error> {
    let persisted = query(
        "UPDATE crab_billing_deliveries SET confirmed_bytes = GREATEST(confirmed_bytes, $2),
           terminal = terminal OR $3,
           checkpointed_at = CASE WHEN terminal THEN checkpointed_at ELSE clock_timestamp() END
         WHERE attempt = $1 AND NOT incomplete AND waiver_digest IS NULL
           AND (NOT terminal OR confirmed_bytes = $2)
           AND (NOT $3 OR $2 >= confirmed_bytes)",
    )
    .bind(attempt)
    .bind(bytes)
    .bind(terminal)
    .execute(&billing.pool)
    .await?;
    if persisted.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}
