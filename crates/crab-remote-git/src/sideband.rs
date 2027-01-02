//! Sends packs as packets of sideband channel 1, also while the rest is still written.

use std::{sync::Arc, time::Duration};

use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::io::{AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader, BufWriter};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::pack::io_error;
use crate::pack_space::ResponseSpace;
use crate::{Error, Result};

/// Most pack bytes in one packet.
pub(crate) const SIDEBAND_PAYLOAD: usize = 65_515;
// Packets read and written at once. A slow client holds both buffers until it has
// the pack. Whole packets fill them, so no read or write ends inside one.
const SIDEBAND_PACKETS: usize = 2;
pub(crate) const SIDEBAND_BATCH: usize = SIDEBAND_PACKETS * (SIDEBAND_PAYLOAD + 5);

/// A pack that its client can get while the rest is still written.
///
/// Its bytes are not checked as a whole yet. So end the reply as a complete one only
/// after the call that generates the pack has succeeded. Each clone reads from
/// the beginning and holds the same disk reservation until its file is closed.
#[derive(Clone)]
pub struct GrowingPack {
    file: Arc<NamedTempFile>,
    // Declared after the file: even a deleted one takes up space until it is closed.
    space: ResponseSpace,
    /// Changes whenever the file has grown. True once it is complete.
    is_complete: watch::Receiver<bool>,
}

impl GrowingPack {
    pub(crate) fn new(
        file: &Arc<NamedTempFile>,
        space: &ResponseSpace,
        progress: &watch::Sender<bool>,
    ) -> Self {
        Self {
            file: Arc::clone(file),
            space: space.clone(),
            is_complete: progress.subscribe(),
        }
    }

    /// Stream the pack through protocol-v2 sideband channel 1 as fast as it is written.
    ///
    /// Sends an empty packet each time it did not grow for `quiet`. If its generation
    /// fails, this ends between two packets without an error, so that the caller can
    /// tell the client why.
    pub async fn write_sideband<W: AsyncWrite + Unpin>(
        self,
        writer: &mut W,
        quiet: Duration,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        // A duplicated descriptor would share its cursor with the writer and other
        // clients. Reopen the same file independently for each reader.
        let Self {
            file,
            space,
            is_complete,
        } = self;
        let (reader, _space) =
            tokio::task::spawn_blocking(move || file.reopen().map(|reader| (reader, space)))
                .await
                .map_err(|source| Error::DecodeTask { source })?
                .map_err(io_error)?;
        send(reader.into(), is_complete, quiet, writer, cancellation).await
    }
}

/// Send `file` until `is_complete` is true, or until nobody can change that any more.
///
/// Success includes flushing bounded wire batches.
pub(crate) async fn send<W: AsyncWrite + Unpin>(
    file: File,
    mut is_complete: watch::Receiver<bool>,
    quiet: Duration,
    writer: &mut W,
    cancellation: &CancellationToken,
) -> Result<()> {
    // Refill from disk in batches; Git's packet bound still controls each
    // outgoing frame, not the size of a filesystem read.
    let mut file = BufReader::with_capacity(SIDEBAND_PACKETS * SIDEBAND_PAYLOAD, file);
    // Batch packet prefixes and payloads for unbuffered CLI output while
    // bounding queued HTTP bytes. Flush before callers append response framing.
    let mut writer = BufWriter::with_capacity(SIDEBAND_BATCH, writer);
    let mut chunk = vec![0u8; SIDEBAND_PAYLOAD];
    loop {
        // Ask before reading. What is written after the last read would be missed otherwise.
        let is_last = *is_complete.borrow_and_update();
        loop {
            if cancellation.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let read = file.read(&mut chunk).await.map_err(io_error)?;
            if read == 0 {
                break;
            }
            write_packet(&mut writer, &chunk[..read], cancellation).await?;
        }
        flush(&mut writer, cancellation).await?;
        if is_last {
            return Ok(());
        }
        loop {
            let grown = tokio::time::timeout(quiet, is_complete.changed());
            let grown = tokio::select! {
                biased;
                () = cancellation.cancelled() => return Err(Error::Cancelled),
                grown = grown => grown,
            };
            match grown {
                Ok(Ok(())) => break,
                Ok(Err(_)) => return Ok(()),
                Err(_) => {
                    write_packet(&mut writer, &[], cancellation).await?;
                    flush(&mut writer, cancellation).await?;
                }
            }
        }
    }
}

async fn write_packet<W: AsyncWrite + Unpin>(
    writer: &mut W,
    bytes: &[u8],
    cancellation: &CancellationToken,
) -> Result<()> {
    let prefix = format!("{:04x}\u{1}", bytes.len() + 5);
    write_all(writer, prefix.as_bytes(), cancellation).await?;
    write_all(writer, bytes, cancellation).await
}

async fn write_all<W: AsyncWrite + Unpin>(
    writer: &mut W,
    bytes: &[u8],
    cancellation: &CancellationToken,
) -> Result<()> {
    tokio::select! {
        biased;
        () = cancellation.cancelled() => Err(Error::Cancelled),
        result = writer.write_all(bytes) => result.map_err(io_error),
    }
}

async fn flush<W: AsyncWrite + Unpin>(
    writer: &mut W,
    cancellation: &CancellationToken,
) -> Result<()> {
    tokio::select! {
        biased;
        () = cancellation.cancelled() => Err(Error::Cancelled),
        result = writer.flush() => result.map_err(io_error),
    }
}

#[cfg(test)]
#[path = "sideband_tests.rs"]
pub(crate) mod tests;
