use axum::{
    http::{HeaderValue, StatusCode, header},
    response::IntoResponse as _,
};

use super::*;

fn headers() -> HeaderMap {
    HeaderMap::from_iter([(header::CONTENT_TYPE, HeaderValue::from_static("text/git"))])
}

async fn after(seconds: u64, status: StatusCode, body: &'static str) -> Response {
    tokio::time::sleep(Duration::from_secs(seconds)).await;
    (status, body).into_response()
}

async fn text(response: Response) -> String {
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await;
    String::from_utf8(body.unwrap().to_vec()).unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_quick_reply_keeps_its_status() {
    let work = after(4, StatusCode::CONFLICT, "changed");
    let response = reply(work, async { true }, DATA, headers()).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(text(response).await, "changed");
}

#[tokio::test(start_paused = true)]
async fn a_slow_reply_starts_early_and_carries_empty_packets() {
    let started = tokio::time::Instant::now();
    let work = after(12, StatusCode::OK, "report");
    let response = reply(work, async { true }, DATA, headers()).await;
    assert_eq!(started.elapsed(), INTERVAL);
    assert_eq!(response.headers(), &headers());
    // At once, after ten seconds, and right before the report.
    let expected = "0005\u{1}0005\u{1}0005\u{1}report";
    assert_eq!(text(response).await, expected);
}

#[tokio::test(start_paused = true)]
async fn a_late_failure_ends_a_started_reply() {
    let work = after(6, StatusCode::SERVICE_UNAVAILABLE, "retry");
    let response = reply(work, async { true }, PROGRESS, headers()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(text(response).await, "0005\u{2}0005\u{2}000a\u{3}retry");
}

#[tokio::test(start_paused = true)]
async fn a_client_without_a_sideband_waits_for_the_status() {
    let work = after(60, StatusCode::SERVICE_UNAVAILABLE, "retry");
    let response = reply(work, async { false }, DATA, headers()).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test(start_paused = true)]
async fn empty_packets_precede_a_slow_pack() {
    let mut writer = Vec::new();
    let work = tokio::time::sleep(Duration::from_secs(11));
    let cancel = CancellationToken::new();
    let done = during(&mut writer, b"head", Some(DATA), &cancel, work).await;
    done.unwrap();
    assert_eq!(writer, [&b"head"[..], DATA, DATA].concat());
}

#[tokio::test(start_paused = true)]
async fn a_broken_reply_cancels_and_drains_the_build() {
    let (mut writer, reader) = tokio::io::duplex(1);
    drop(reader);
    let cancel = CancellationToken::new();
    let drained = std::cell::Cell::new(false);
    let work = async {
        cancel.cancelled().await;
        tokio::task::yield_now().await;
        drained.set(true);
    };
    let result = during(&mut writer, b"head", Some(DATA), &cancel, work).await;
    assert!(result.is_err() && drained.get());
}

#[tokio::test(start_paused = true)]
async fn a_client_that_does_not_read_holds_up_no_work() {
    let (mut writer, _reader) = tokio::io::duplex(1);
    let built = std::cell::Cell::new(false);
    let work = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        built.set(true);
    };
    let cancel = CancellationToken::new();
    let reply = during(&mut writer, b"head", Some(DATA), &cancel, work);
    let reply = tokio::time::timeout(Duration::from_secs(2), reply).await;
    assert!(reply.is_err() && built.get());
}
