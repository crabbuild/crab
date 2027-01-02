//! Keeps a quiet Git connection open while a long publication or pack is in progress.
//!
//! Load balancers drop a connection that carries no data for their idle timeout,
//! commonly one minute. Stock Git sends empty sideband packets to prevent that.
use std::{future::Future, pin::Pin, time::Duration};

use axum::{
    body::{Body, BodyDataStream, Bytes},
    http::HeaderMap,
    response::Response,
};
use crab_read::upload_pack_wire as wire;
use futures_util::{StreamExt as _, stream};
use tokio::io::AsyncWrite;
use tokio_util::sync::CancellationToken;

/// Quiet time before an empty packet, as in stock Git.
pub(super) const INTERVAL: Duration = Duration::from_secs(5);
/// Limit of a failure message carried inside a started reply.
const MAX_MESSAGE: usize = 1024;

/// Empty data packet, valid wherever a client expects sideband data.
pub(super) const DATA: &[u8] = b"0005\x01";
/// Empty progress packet, valid anywhere in a reply that is sideband throughout.
pub(super) const PROGRESS: &[u8] = b"0005\x02";

type Work = Pin<Box<dyn Future<Output = Response> + Send>>;

enum Phase {
    Working(Work),
    Replying(BodyDataStream),
}

/// Answer with the response of `work`, or start the reply first when it takes long.
///
/// `waiting` resolves to true once the client only waits for this reply and can
/// skip empty packets. A started reply is always successful at the HTTP level, so
/// a later failure ends it with a fatal sideband message.
pub(super) async fn reply(
    work: impl Future<Output = Response> + Send + 'static,
    waiting: impl Future<Output = bool>,
    packet: &'static [u8],
    headers: HeaderMap,
) -> Response {
    let mut work: Work = Box::pin(work);
    let quiet = async {
        if !waiting.await {
            std::future::pending::<()>().await;
        }
        tokio::time::sleep(INTERVAL).await;
    };
    tokio::select! {
        biased;
        response = &mut work => return response,
        () = quiet => {}
    }
    let packet = Bytes::from_static(packet);
    // Some proxies also limit the time to the first byte.
    let first = stream::once(std::future::ready(Ok(packet.clone())));
    let rest = stream::unfold(Phase::Working(work), move |phase| {
        let packet = packet.clone();
        async move {
            match phase {
                Phase::Working(mut work) => {
                    let next = tokio::select! {
                        biased;
                        response = &mut work => Phase::Replying(replying(response).await),
                        () = tokio::time::sleep(INTERVAL) => Phase::Working(work),
                    };
                    Some((Ok(packet), next))
                }
                Phase::Replying(mut body) => body
                    .next()
                    .await
                    .map(|chunk| (chunk, Phase::Replying(body))),
            }
        }
    });
    let mut response = Response::new(Body::from_stream(first.chain(rest)));
    *response.headers_mut() = headers;
    response
}

async fn replying(response: Response) -> BodyDataStream {
    let failed = !response.status().is_success();
    let mut body = response.into_body();
    if failed {
        let message = axum::body::to_bytes(body, MAX_MESSAGE)
            .await
            .unwrap_or_else(|_| Bytes::from_static(b"Request failed; inspect server logs"));
        let length = format!("{:04x}\x03", message.len() + 5);
        body = Body::from([length.as_bytes(), &message].concat());
    }
    body.into_data_stream()
}

/// Wait for `work` and meanwhile send `opening` into the reply that it belongs to, then
/// `packet` again and again.
///
/// Other clients can wait for the same work, so it goes on while this one reads slowly.
/// Call this only between packets. `None` waits in silence.
pub(super) async fn during<T>(
    writer: &mut (impl AsyncWrite + Unpin),
    opening: &[u8],
    packet: Option<&[u8]>,
    cancel: &CancellationToken,
    work: impl Future<Output = T>,
) -> Result<T, wire::WireError> {
    let done = CancellationToken::new();
    let work = async {
        let result = work.await;
        done.cancel();
        result
    };
    let packets = async {
        wire::write_all_cancellable(writer, opening, cancel).await?;
        let Some(packet) = packet else {
            return Ok(());
        };
        loop {
            let quiet = tokio::time::timeout(INTERVAL, done.cancelled());
            if quiet.await.is_ok() {
                return Ok(());
            }
            wire::write_all_cancellable(writer, packet, cancel).await?;
        }
    };
    // A broken reply requests cancellation. Dropping the elected build here
    // would release its transfer slot and source pin before storage drains.
    let sending = async {
        let result = packets.await;
        if result.is_err() {
            cancel.cancel();
        }
        result
    };
    let (result, sent) = tokio::join!(work, sending);
    sent.map(|()| result)
}

#[cfg(test)]
#[path = "keepalive_tests.rs"]
mod tests;
