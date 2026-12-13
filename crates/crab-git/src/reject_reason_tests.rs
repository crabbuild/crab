use super::*;

#[test]
fn fetch_reject_protocol_tags_are_stable() {
    assert_eq!(
        FetchRejectReason::NotReachable {
            sha: "deadbeef".into()
        }
        .protocol_tag(),
        "not-reachable"
    );
    assert_eq!(
        FetchRejectReason::NotAtTip {
            sha: "deadbeef".into()
        }
        .protocol_tag(),
        "not-at-tip"
    );
    assert_eq!(
        FetchRejectReason::NotAllowed {
            sha: "deadbeef".into(),
            reason: "hidden ref".into(),
        }
        .protocol_tag(),
        "not-allowed"
    );
    assert_eq!(
        FetchRejectReason::EgressTooLarge {
            size_bytes: 1_000,
            limit_bytes: 500,
        }
        .protocol_tag(),
        "egress-too-large"
    );
    assert_eq!(
        FetchRejectReason::MalformedObject {
            pack_id: "abc".into(),
            oid: "deadbeef".into(),
            kind: "tree".into(),
            detail: "bad entry".into(),
        }
        .protocol_tag(),
        "malformed-object"
    );
    assert_eq!(
        FetchRejectReason::Internal("oops".into()).protocol_tag(),
        "internal"
    );
}

#[test]
fn fetch_reject_display_formats_as_expected() {
    assert_eq!(
        FetchRejectReason::NotReachable {
            sha: "abc123".into()
        }
        .to_string(),
        "requested sha abc123 is not reachable from any advertised ref"
    );
    assert_eq!(
        FetchRejectReason::NotAtTip {
            sha: "abc123".into()
        }
        .to_string(),
        "requested sha abc123 is not a ref tip"
    );
    assert_eq!(
        FetchRejectReason::NotAllowed {
            sha: "abc123".into(),
            reason: "hidden ref".into(),
        }
        .to_string(),
        "requested sha abc123 not allowed: hidden ref"
    );
    assert_eq!(
        FetchRejectReason::EgressTooLarge {
            size_bytes: 2_048,
            limit_bytes: 1_024,
        }
        .to_string(),
        "fetch size 2048 bytes exceeds 1024 byte limit"
    );
    assert_eq!(
        FetchRejectReason::MalformedObject {
            pack_id: "pack-abc".into(),
            oid: "deadbeef".into(),
            kind: "tree".into(),
            detail: "bad entry order".into(),
        }
        .to_string(),
        "malformed tree deadbeef in pack pack-abc: bad entry order"
    );
    assert_eq!(
        FetchRejectReason::Internal("kaboom".into()).to_string(),
        "internal error: kaboom"
    );
}
