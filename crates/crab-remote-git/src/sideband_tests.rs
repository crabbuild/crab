use std::io::Write as _;

use super::*;

/// The pack bytes of each packet in a reply that holds nothing else.
pub(crate) fn packets(mut wire: &[u8]) -> Vec<&[u8]> {
    let mut packets = Vec::new();
    while !wire.is_empty() {
        let length = std::str::from_utf8(&wire[..4]).unwrap();
        let length = usize::from_str_radix(length, 16).unwrap();
        assert_eq!(wire[4], 1, "only the pack channel is expected");
        packets.push(&wire[5..length]);
        wire = &wire[length..];
    }
    packets
}

#[tokio::test(start_paused = true)]
async fn a_pack_that_rests_sends_empty_packets() {
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(b"first").unwrap();
    let written = file.reopen().unwrap().into();
    let progress = watch::Sender::new(false);
    let is_complete = progress.subscribe();
    let grow = async {
        tokio::time::sleep(Duration::from_secs(12)).await;
        file.write_all(b"second").unwrap();
        progress.send_replace(true);
    };
    let (mut wire, cancellation) = (Vec::new(), CancellationToken::new());
    let quiet = Duration::from_secs(5);
    let send = send(written, is_complete, quiet, &mut wire, &cancellation);
    let (sent, ()) = tokio::join!(send, grow);
    sent.unwrap();
    assert_eq!(packets(&wire), [&b"first"[..], b"", b"", b"second"]);
}

#[tokio::test]
async fn a_pack_that_nobody_completes_ends_after_a_whole_packet() {
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(b"first").unwrap();
    let written = file.reopen().unwrap().into();
    let is_complete = watch::Sender::new(false).subscribe();
    let (mut wire, cancellation) = (Vec::new(), CancellationToken::new());
    let sent = send(
        written,
        is_complete,
        Duration::MAX,
        &mut wire,
        &cancellation,
    )
    .await;
    sent.unwrap();
    assert_eq!(packets(&wire), [b"first"]);
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_reply_stops_waiting_for_its_pack() {
    let file = NamedTempFile::new().unwrap();
    let written = file.reopen().unwrap().into();
    let progress = watch::Sender::new(false);
    let is_complete = progress.subscribe();
    let (mut wire, cancellation) = (Vec::new(), CancellationToken::new());
    let send = send(
        written,
        is_complete,
        Duration::MAX,
        &mut wire,
        &cancellation,
    );
    let cancel = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        cancellation.cancel();
    };
    let (sent, ()) = tokio::join!(send, cancel);
    assert!(matches!(sent, Err(Error::Cancelled)));
}
