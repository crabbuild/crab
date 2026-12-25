use super::*;
use std::io::Cursor;
use tokio::io::BufReader;

fn packet(data: &[u8]) -> Vec<u8> {
    let mut bytes = format!("{:04x}", data.len() + 4).into_bytes();
    bytes.extend_from_slice(data);
    bytes
}

#[test]
fn wait_for_done_allows_negotiation_but_never_a_wantless_pack() {
    let wait = "wait-for-done".to_owned();
    let have = format!("have {}", "a".repeat(40));
    let want = format!("want {}", "b".repeat(40));
    let request = parse_fetch(&[wait.clone(), have.clone()]).unwrap();
    assert!(request.wait_for_done && !request.done && request.wants.is_empty());
    assert!(
        parse_fetch(&[wait.clone(), want, "done".into()])
            .unwrap()
            .done
    );
    for invalid in [
        vec![have.clone()],
        vec![wait.clone(), have.clone(), "done".into()],
        vec![wait.clone(), wait, have.clone()],
        vec!["wait-for-done true".into(), have],
    ] {
        assert!(parse_fetch(&invalid).is_err(), "{invalid:?}");
    }
}

#[tokio::test]
async fn negotiation_only_acknowledges_visible_haves_once_without_ready_or_pack() {
    let visible = "a".repeat(40);
    let hidden = "b".repeat(40);
    let index = GitVisibilityIndex::new(
        1,
        "a".repeat(64),
        "b".repeat(64),
        [
            ("refs/heads/main".into(), vec![visible.clone()]),
            ("refs/heads/hidden".into(), vec![hidden.clone()]),
        ]
        .into(),
    )
    .unwrap();
    let request = parse_fetch(&[
        "wait-for-done".into(),
        format!("have {hidden}"),
        format!("have {visible}"),
        format!("have {visible}"),
        format!("have {}", "c".repeat(40)),
    ])
    .unwrap();
    for (refs, line) in [
        (
            vec!["refs/heads/main".to_owned()],
            format!("ACK {visible}\n"),
        ),
        (Vec::new(), "NAK\n".into()),
    ] {
        let common = request.visible_haves(&index, &refs);
        let mut output = Vec::new();
        write_acknowledgments(&mut output, &common, None, &CancellationToken::new())
            .await
            .unwrap();
        let mut expected = packet(b"acknowledgments\n");
        expected.extend(packet(line.as_bytes()));
        expected.extend_from_slice(b"0000");
        assert_eq!(output, expected);
    }
}

#[test]
fn combines_repeated_fetch_filters() {
    let request = parse_fetch(&[
        "want aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
        "filter blob:none".to_owned(),
        "filter tree:1".to_owned(),
    ])
    .expect("repeated filters should use intersection semantics");
    assert_eq!(request.filter.canonical_spec(), "combine:blob:none+tree:1");
}

#[test]
fn accepts_supported_filter_grammar_before_planning() {
    for filter in [
        "blob:limit=1m",
        "tree:1",
        "object:type=blob",
        "sparse:oid=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "combine:blob%3Anone+tree%3A1",
    ] {
        parse_fetch(&[
            format!("want {}", "a".repeat(40)),
            format!("filter {filter}"),
        ])
        .expect("supported filters must parse before planning");
    }
}

#[test]
fn rejects_unsupported_filter_before_planning() {
    let error = parse_fetch(&[
        format!("want {}", "a".repeat(40)),
        "filter blob:depth=1".to_owned(),
    ])
    .expect_err("unsupported filters must fail in the wire parser");
    assert!(error.to_string().contains("unsupported filter"));
}

#[test]
fn parses_ref_prefix_arguments_with_inline_values() {
    let request = parse_ls_refs(&[
        "symrefs".to_owned(),
        "ref-prefix refs/heads/".to_owned(),
        "ref-prefix refs/tags/".to_owned(),
    ])
    .expect("inline ref-prefix values should parse");
    assert!(request.symrefs);
    assert_eq!(request.prefixes, ["refs/heads/", "refs/tags/"]);
}

#[tokio::test]
async fn command_request_requires_capability_delimiter() {
    let mut bytes = packet(b"command=ls-refs\n");
    bytes.extend_from_slice(b"0000");
    let mut reader = BufReader::new(Cursor::new(bytes));
    let cancellation = CancellationToken::new();

    let error = read_command_request(&mut reader, &cancellation)
        .await
        .expect_err("missing delimiter must be rejected");
    assert!(error.to_string().contains("missing its delimiter"));
}

#[tokio::test]
async fn closed_v2_session_is_not_an_early_eof_error() {
    let mut reader = BufReader::new(Cursor::new(Vec::<u8>::new()));
    let cancellation = CancellationToken::new();
    assert!(
        read_command_request(&mut reader, &cancellation)
            .await
            .expect("clean close should be accepted")
            .is_none()
    );
}

#[tokio::test]
async fn command_request_keeps_pkt_line_bytes_after_terminal_request() {
    let mut bytes = packet(b"command=ls-refs\n");
    bytes.extend_from_slice(b"0001");
    bytes.extend_from_slice(&packet(b"symrefs\n"));
    bytes.extend_from_slice(b"0000tail");
    let mut reader = BufReader::new(Cursor::new(bytes));
    let cancellation = CancellationToken::new();

    let request = read_command_request(&mut reader, &cancellation)
        .await
        .expect("request should parse")
        .expect("request should be present");
    assert_eq!(request.command, "ls-refs");
    assert!(request.capabilities.is_empty());
    assert_eq!(request.args, ["symrefs"]);

    let mut tail = Vec::new();
    reader
        .read_to_end(&mut tail)
        .await
        .expect("tail should remain readable");
    assert_eq!(tail, b"tail");
}

#[tokio::test]
async fn command_request_accepts_large_promisor_want_batch() {
    let mut bytes = packet(b"command=fetch\n");
    bytes.extend_from_slice(b"0001");
    for index in 0..10_000 {
        bytes.extend_from_slice(&packet(format!("want {index:040x}\n").as_bytes()));
    }
    bytes.extend_from_slice(&packet(b"filter blob:none\n"));
    bytes.extend_from_slice(&packet(b"done\n"));
    bytes.extend_from_slice(b"0000");
    let mut reader = BufReader::new(Cursor::new(bytes));
    let cancellation = CancellationToken::new();

    let request = read_command_request(&mut reader, &cancellation)
        .await
        .expect("large promisor request should stay within the byte bound")
        .expect("request should be present");
    assert_eq!(request.args.len(), 10_002);
}

#[tokio::test]
async fn request_byte_limit_is_enforced_before_flush() {
    let mut bytes = packet(b"command=ls-refs\n");
    bytes.extend_from_slice(b"0001");
    let oversized = vec![b'a'; MAX_PACKET_BYTES - 4];
    for _ in 0..65 {
        bytes.extend_from_slice(&packet(&oversized));
    }
    bytes.extend_from_slice(b"0000");
    let mut reader = BufReader::new(Cursor::new(bytes));
    let cancellation = CancellationToken::new();

    let error = read_command_request(&mut reader, &cancellation)
        .await
        .expect_err("oversized requests must fail before the flush packet");
    assert!(error.to_string().contains("exceeds bounds"));
}

#[test]
fn fetch_done_must_be_the_final_argument() {
    let error = parse_fetch(&[
        format!("want {}", "a".repeat(40)),
        "done".to_owned(),
        "no-progress".to_owned(),
    ])
    .expect_err("arguments after done must be rejected");
    assert!(error.to_string().contains("follow done"));
}

#[test]
fn relative_deepen_requires_a_depth() {
    let error = parse_fetch(&[
        format!("want {}", "a".repeat(40)),
        "deepen-relative".to_owned(),
    ])
    .expect_err("relative deepen without depth must be rejected");
    assert!(error.to_string().contains("requires deepen"));
}

#[test]
fn parses_timestamp_and_excluded_ref_shallow_selectors() {
    let request = parse_fetch(&[
        format!("want {}", "a".repeat(40)),
        "deepen-since 1700000000".to_owned(),
        "deepen-not refs/heads/archive".to_owned(),
        "deepen-not refs/heads/archive".to_owned(),
    ])
    .expect("supported shallow selectors should parse");
    assert_eq!(request.deepen_since, Some(1_700_000_000));
    assert_eq!(request.deepen_not, ["refs/heads/archive"]);
}

#[test]
fn rejects_conflicting_shallow_selectors() {
    let error = parse_fetch(&[
        format!("want {}", "a".repeat(40)),
        "deepen 2".to_owned(),
        "deepen-since 1700000000".to_owned(),
    ])
    .expect_err("depth and timestamp selectors must not be combined");
    assert!(error.to_string().contains("cannot be combined"));
}

#[test]
fn rejects_duplicate_or_malformed_timestamp_selector() {
    for args in [
        vec![
            format!("want {}", "a".repeat(40)),
            "deepen-since nope".to_owned(),
        ],
        vec![
            format!("want {}", "a".repeat(40)),
            "deepen-since 1".to_owned(),
            "deepen-since 2".to_owned(),
        ],
    ] {
        assert!(parse_fetch(&args).is_err());
    }
}

#[test]
fn parses_object_id_strictly() {
    assert!(parse_oid(&"a".repeat(40)).is_ok());
    assert!(parse_oid(&"a".repeat(39)).is_err());
    assert!(parse_oid(&format!("{}z", "a".repeat(39))).is_err());
}

#[test]
fn accepts_optional_terminal_line_feed_and_rejects_embedded_lf() {
    assert_eq!(
        text_line(b"want aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
            .expect("a packet line without a terminal line feed should be accepted"),
        "want aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    );
    assert!(text_line(b"want aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nextra\n").is_err());
    assert_eq!(
        text_line(b"want aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n")
            .expect("a terminal line feed should be accepted"),
        "want aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    );
}
