//! Ends downloads that hold local disk for clients which hardly read them.

use std::{
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll, ready},
    time::Duration,
};

use tokio::{io::AsyncWrite, time::Sleep};

use crate::local_disk::LocalStaging;

/// Longest wait of one write, as in common HTTP servers.
const LIMIT: Duration = Duration::from_secs(60);
/// A download that gets less than this within [`LIMIT`] is slow.
pub(super) const LEAST: u64 = 8 * 1024 * 1024;

/// Writer that fails once its reader has taken nothing for [`LIMIT`].
///
/// A finished pack holds local disk until its client has it. Without this limit a
/// client that stopped, or whose host is gone, would keep others from downloading.
pub(super) struct StallLimit<W> {
    writer: W,
    /// Runs while a write waits for the reader.
    stalled: Option<Pin<Box<Sleep>>>,
    taken: Arc<AtomicU64>,
}

impl<W: AsyncWrite + Unpin> StallLimit<W> {
    pub(super) fn new(writer: W) -> Self {
        Self {
            writer,
            stalled: None,
            taken: Arc::default(),
        }
    }

    /// Count of the bytes that this has written.
    pub(super) fn taken(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.taken)
    }

    fn poll_with<T>(
        &mut self,
        context: &mut Context<'_>,
        poll: impl FnOnce(Pin<&mut W>, &mut Context<'_>) -> Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        if let Poll::Ready(result) = poll(Pin::new(&mut self.writer), context) {
            self.stalled = None;
            return Poll::Ready(result);
        }
        let limit = || Box::pin(tokio::time::sleep(LIMIT));
        ready!(
            self.stalled
                .get_or_insert_with(limit)
                .as_mut()
                .poll(context)
        );
        Poll::Ready(Err(io::ErrorKind::TimedOut.into()))
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for StallLimit<W> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let written = self.poll_with(context, |writer, context| writer.poll_write(context, bytes));
        if let Poll::Ready(Ok(bytes)) = written {
            self.taken.fetch_add(bytes as u64, Ordering::Relaxed);
        }
        written
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_with(context, |writer, context| writer.poll_flush(context))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_with(context, |writer, context| writer.poll_shutdown(context))
    }
}

/// Return once another response needs the disk space of a download that is slow.
///
/// `taken` counts what the client got. Without this, a few clients that read just
/// enough for [`StallLimit`] could keep everybody else from downloading.
pub(super) async fn give_way(taken: Arc<AtomicU64>, staging: &LocalStaging) {
    let mut is_slow = false;
    loop {
        let before = taken.load(Ordering::Relaxed);
        let needed = async {
            if !is_slow {
                std::future::pending::<()>().await;
            }
            staging.shortage().await;
        };
        if tokio::time::timeout(LIMIT, needed).await.is_ok() {
            return;
        }
        is_slow = taken.load(Ordering::Relaxed) - before < LEAST;
    }
}

#[cfg(test)]
mod tests {
    use tokio::{
        io::{AsyncReadExt as _, AsyncWriteExt as _},
        time::Instant,
    };

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn only_a_slow_download_gives_way_and_only_to_others() {
        use crab_remote_git::PackSpace as _;

        for (bytes, is_needed, gives_way) in [
            (LEAST - 1, true, true),
            (LEAST - 1, false, false),
            (LEAST, true, false),
        ] {
            let staging = LocalStaging::for_test();
            let taken = Arc::new(AtomicU64::new(0));
            let client = async {
                for minute in 0..3 {
                    tokio::time::sleep(LIMIT / 2).await;
                    taken.fetch_add(bytes, Ordering::Relaxed);
                    // In the first minute, nobody knows yet how slow this client is.
                    if is_needed || minute == 0 {
                        assert!(!staging.try_acquire(u64::MAX));
                    }
                    tokio::time::sleep(LIMIT / 2).await;
                }
            };
            let ended = tokio::select! {
                () = give_way(Arc::clone(&taken), &staging) => true,
                () = client => false,
            };
            assert_eq!(ended, gives_way, "{bytes} bytes in a minute, {is_needed}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_that_stops_reading_ends_its_download() {
        let (writer, mut reader) = tokio::io::duplex(16);
        let started = Instant::now();
        let download =
            tokio::spawn(async move { StallLimit::new(writer).write_all(&[0; 64]).await });
        reader.read_exact(&mut [0; 20]).await.unwrap();
        let error = download.await.unwrap().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(started.elapsed().as_secs(), LIMIT.as_secs());
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_client_gets_its_whole_download() {
        let (writer, mut reader) = tokio::io::duplex(16);
        let download =
            tokio::spawn(async move { StallLimit::new(writer).write_all(&[1; 64]).await });
        for _ in 0..64 {
            tokio::time::sleep(LIMIT - Duration::from_secs(1)).await;
            assert_eq!(reader.read_u8().await.unwrap(), 1);
        }
        download.await.unwrap().unwrap();
    }
}
