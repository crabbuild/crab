use std::{path::Path, time::Duration};

use bytes::Bytes;
use futures_util::StreamExt as _;
use s3s::dto::StreamingBlob;
use tokio::io::{AsyncWriteExt as _, BufWriter};

use crate::metrics::{
    Metrics, ScratchCapacityError, ScratchFailure, ScratchPurpose, ScratchReservation, ScratchUsage,
};

pub(crate) const MAX_PUT_OBJECT_BYTES: u64 = 5 * 1024 * 1024 * 1024;
pub(crate) const MAX_MULTIPART_OBJECT_BYTES: u64 = 50_000_000_000_000;
pub(crate) const MAX_MULTIPART_PART_BYTES: u64 = 5 * 1024 * 1024 * 1024;
pub(crate) const BODY_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const RESPONSE_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub(crate) struct ResponseIdleTimeout;

impl std::fmt::Display for ResponseIdleTimeout {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("response body was idle for too long")
    }
}

impl std::error::Error for ResponseIdleTimeout {}

pub(crate) fn max_multipart_object_bytes(provider: crab_storage::StorageProviderKind) -> u64 {
    MAX_MULTIPART_OBJECT_BYTES.min(crab_storage::multipart::upload_limits(provider).max_object_size)
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("request body exceeds the operation limit")]
    TooLarge,
    #[error("request body length does not match Content-Length")]
    Incomplete,
    #[error("request body stream failed")]
    Body(#[source] s3s::StdError),
    #[error("request body was idle for too long")]
    BodyTimeout,
    #[error("content spool I/O failed")]
    Io(#[from] std::io::Error),
    #[error("content spool capacity is unavailable")]
    Capacity(#[from] ScratchCapacityError),
}

pub(crate) use crate::protocol::Digests;

/// Request digests bounded by an operation's byte limit.
pub(crate) struct Digester(crate::protocol::Digester);

impl Digester {
    pub(crate) fn new() -> Self {
        Self(crate::protocol::Digester::new())
    }

    pub(crate) fn write(&mut self, bytes: &[u8], max_bytes: u64) -> Result<(), Error> {
        let size = u64::try_from(bytes.len()).map_err(|_| Error::TooLarge)?;
        if self
            .0
            .size()
            .checked_add(size)
            .is_none_or(|total| total > max_bytes)
        {
            return Err(Error::TooLarge);
        }
        self.0.update(bytes);
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<(u64, Digests), Error> {
        Ok(self.0.finish())
    }
}

pub(crate) struct Spool {
    path: tempfile::TempPath,
    // Accounting follows the temporary file across writer-to-spool ownership.
    // Dropping either side releases both the file and its metric charge.
    scratch: ScratchUsage,
    pub(crate) size: u64,
    pub(crate) digests: Digests,
}

impl Spool {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) async fn bytes(&self) -> Result<Bytes, Error> {
        match tokio::fs::read(&self.path).await {
            Ok(bytes) => Ok(Bytes::from(bytes)),
            Err(error) => {
                self.scratch.record_failure(ScratchFailure::Read);
                Err(error.into())
            }
        }
    }
}

pub(crate) struct SpoolWriter {
    file: BufWriter<tokio::fs::File>,
    path: tempfile::TempPath,
    digester: Digester,
    reservation: ScratchReservation,
    scratch: ScratchUsage,
}

impl SpoolWriter {
    pub(crate) async fn new(metrics: &Metrics, expected_bytes: Option<u64>) -> Result<Self, Error> {
        let reservation = metrics.reserve_scratch(expected_bytes.unwrap_or(0))?;
        let scratch = metrics.start_scratch(ScratchPurpose::ContentSpool);
        // A spool has one file. Owning its path avoids a directory creation and
        // recursive removal on every upload while retaining cancellation cleanup.
        let (file, path) = tokio::task::spawn_blocking(tempfile::NamedTempFile::new)
            .await
            .map_err(std::io::Error::other)
            .and_then(|result| result)
            .inspect_err(|_| {
                scratch.record_failure(ScratchFailure::Create);
            })?
            .into_parts();
        Ok(Self {
            path,
            file: BufWriter::new(tokio::fs::File::from_std(file)),
            digester: Digester::new(),
            reservation,
            scratch,
        })
    }

    pub(crate) async fn write(&mut self, bytes: &[u8], max_bytes: u64) -> Result<(), Error> {
        self.digester.write(bytes, max_bytes)?;
        let size = u64::try_from(bytes.len()).map_err(|_| Error::TooLarge)?;
        let capacity = self.reservation.reserve_write(size)?;
        self.scratch.reserve(size);
        if let Err(error) = self.file.write_all(bytes).await {
            self.scratch.record_failure(ScratchFailure::Write);
            return Err(error.into());
        }
        self.scratch.record_written(size);
        drop(capacity);
        Ok(())
    }

    pub(crate) fn size(&self) -> u64 {
        self.digester.0.size()
    }

    pub(crate) async fn finish(mut self) -> Result<Spool, Error> {
        if let Err(error) = self.file.flush().await {
            self.scratch.record_failure(ScratchFailure::Flush);
            return Err(error.into());
        }
        drop(self.file);
        let (size, digests) = self.digester.finish()?;
        Ok(Spool {
            path: self.path,
            scratch: self.scratch,
            size,
            digests,
        })
    }
}

pub(crate) async fn spool_body(
    body: Option<StreamingBlob>,
    declared: Option<i64>,
    max_bytes: u64,
    metrics: &Metrics,
) -> Result<Spool, Error> {
    spool_body_with_timeout(body, declared, max_bytes, metrics, BODY_IDLE_TIMEOUT).await
}

async fn spool_body_with_timeout(
    body: Option<StreamingBlob>,
    declared: Option<i64>,
    max_bytes: u64,
    metrics: &Metrics,
    idle_timeout: Duration,
) -> Result<Spool, Error> {
    let declared = declared
        .map(|length| u64::try_from(length).map_err(|_| Error::Incomplete))
        .transpose()?;
    if declared.is_some_and(|length| length > max_bytes) {
        return Err(Error::TooLarge);
    }
    let mut writer = SpoolWriter::new(metrics, declared).await?;
    if let Some(mut body) = body {
        while let Some(chunk) = tokio::time::timeout(idle_timeout, body.next())
            .await
            .map_err(|_| Error::BodyTimeout)?
        {
            writer
                .write(&chunk.map_err(Error::Body)?, max_bytes)
                .await?;
        }
    }
    if declared.is_some_and(|length| length != writer.size()) {
        return Err(Error::Incomplete);
    }
    writer.finish().await
}

pub(crate) fn md5_hex(digest: &[u8; 16]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
#[path = "content_tests.rs"]
mod tests;
