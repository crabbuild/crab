use super::*;
use proptest::prelude::*;
use std::process::{Command, Stdio};

fn git(root: &Path, args: &[&str], input: &[u8]) -> Vec<u8> {
    let mut command = Command::new("git");
    command
        .current_dir(root)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        command.env_remove(name);
    }
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let output = std::thread::scope(|scope| {
        scope.spawn(move || stdin.write_all(input).unwrap());
        child.wait_with_output().unwrap()
    });
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

#[test]
fn checkout_matches_git_for_global_text_and_ident_rules() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("gitconfig"), "").unwrap();
    git(root.path(), &["init", "--template="], b"");
    let mut long = vec![b'x'; BLOCK_BYTES - 2];
    long.extend_from_slice(b"$Id:");
    long.extend(std::iter::repeat_n(b'x', BLOCK_BYTES + 9));
    long.extend_from_slice(b"$\n$Id$\n");
    let mut foreign = b"$Id: ".to_vec();
    foreign.extend(std::iter::repeat_n(b'x', BLOCK_BYTES + 5));
    foreign.extend_from_slice(b" foreign $\n$Id$\n");
    let bodies: &[&[u8]] = &[
        b"",
        b"a\nb\n",
        b"a\r\nb\n",
        b"a\rb\n",
        b"\0\na\n",
        b"a\n\x1a",
        b"$Id$\n",
        b"$Id: old $\n",
        b"$Id:foreign$\n",
        b"$Id: foreign value $\n",
        b"$Id: \0$\n",
        b"$Id: line\nbreak $ $Id$\n",
        b"$I$Id$ $Id:unfinished",
        &long,
        &foreign,
    ];
    for body in bodies {
        let (objects, oid) = super::super::tests::fixture(body);
        let stored = git(
            root.path(),
            &["hash-object", "--no-filters", "-w", "--stdin"],
            body,
        );
        assert_eq!(String::from_utf8(stored).unwrap().trim(), oid);
        let scratch = ScratchSpace::new(objects.path(), 4 * body.len() as u64 + 4096);
        for eol in [
            CheckoutEol::Preserve,
            CheckoutEol::CrLf,
            CheckoutEol::AutoCrLf,
        ] {
            for ident in [false, true] {
                let text = match eol {
                    CheckoutEol::Preserve => "-text",
                    CheckoutEol::CrLf => "text eol=crlf",
                    CheckoutEol::AutoCrLf => "text=auto eol=crlf",
                };
                let attribute = if ident { "ident" } else { "-ident" };
                std::fs::write(
                    root.path().join(".gitattributes"),
                    format!("*.txt {text} {attribute}\n"),
                )
                .unwrap();
                let expected = git(
                    root.path(),
                    &["cat-file", "--filters", "--path=data.txt", &oid],
                    b"",
                );
                let mut converted = Vec::new();
                assert!(
                    copy_local_checkout(
                        objects.path(),
                        &oid,
                        body.len() as u64,
                        &mut converted,
                        Checkout { eol, ident },
                        || Ok(scratch.clone()),
                        &|| false,
                    )
                    .unwrap()
                );
                assert_eq!(
                    converted,
                    expected,
                    "{eol:?}, ident={ident}, input={} bytes",
                    body.len()
                );
            }
        }
    }
}

#[test]
fn linear_checkout_does_not_require_capture_storage() {
    let body = b"a\r\nb\n";
    let (objects, oid) = super::super::tests::fixture(body);
    for eol in [CheckoutEol::Preserve, CheckoutEol::CrLf] {
        let checkout = Checkout { eol, ident: false };
        assert!(
            copy_local_checkout(
                objects.path(),
                &oid,
                body.len() as u64,
                &mut io::sink(),
                checkout,
                || Err(io::Error::other("capture storage unavailable")),
                &|| false,
            )
            .unwrap()
        );
    }
}

#[test]
fn converted_output_rejects_corrupt_owned_bytes_and_interruption() {
    let bytes = vec![b'\n'; BLOCK_BYTES + 9];
    let (root, oid) = super::super::tests::fixture(&bytes);
    let scratch = ScratchSpace::new(root.path(), 4 * BLOCK_BYTES as u64);
    let mut blob = capture_blob(root.path(), &oid, bytes.len() as u64, &scratch, &|| false)
        .unwrap()
        .unwrap();
    let checkout = Checkout {
        eol: CheckoutEol::CrLf,
        ident: true,
    };
    assert_eq!(
        blob.copy_checkout(checkout, &mut io::sink(), &|| true)
            .unwrap_err()
            .kind(),
        io::ErrorKind::Interrupted
    );
    blob.file.seek(SeekFrom::Start(0)).unwrap();
    blob.file.write_all(b"x").unwrap();
    let error = blob
        .copy_checkout(checkout, &mut io::sink(), &|| false)
        .unwrap_err();
    assert!(error.to_string().contains("block checksum differs"));
}

#[test]
fn checkout_expands_the_captured_sha256_identity() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("gitconfig"), "").unwrap();
    git(
        root.path(),
        &["init", "--template=", "--object-format=sha256"],
        b"",
    );
    let bytes = b"$Id$\n$Id: old $\n";
    let oid = String::from_utf8(git(
        root.path(),
        &["hash-object", "--no-filters", "-w", "--stdin"],
        bytes,
    ))
    .unwrap();
    let oid = oid.trim();
    std::fs::write(
        root.path().join(".gitattributes"),
        "*.txt ident text eol=crlf\n",
    )
    .unwrap();
    let expected = git(
        root.path(),
        &["cat-file", "--filters", "--path=data.txt", oid],
        b"",
    );
    let scratch = ScratchSpace::new(root.path(), 4096_u64);
    let mut blob = capture_blob(
        &root.path().join(".git/objects"),
        oid,
        bytes.len() as u64,
        &scratch,
        &|| false,
    )
    .unwrap()
    .unwrap();
    let mut output = Vec::new();
    blob.copy_checkout(
        Checkout {
            ident: true,
            eol: CheckoutEol::CrLf,
        },
        &mut output,
        &|| false,
    )
    .unwrap();
    assert_eq!(output, expected);
}

#[test]
fn empty_checkout_rejects_changed_owned_size() {
    let (root, oid) = super::super::tests::fixture(b"");
    let scratch = ScratchSpace::new(root.path(), 4096_u64);
    let mut blob = capture_blob(root.path(), &oid, 0, &scratch, &|| false)
        .unwrap()
        .unwrap();
    blob.file.write_all(b"changed").unwrap();
    assert_eq!(
        blob.copy_checkout(
            Checkout {
                eol: CheckoutEol::AutoCrLf,
                ident: false
            },
            &mut io::sink(),
            &|| false,
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn checkout_preserves_interruption_after_reading_has_started() {
    let bytes = vec![b'\n'; BLOCK_BYTES + 9];
    let (root, oid) = super::super::tests::fixture(&bytes);
    let scratch = ScratchSpace::new(root.path(), 4 * BLOCK_BYTES as u64);
    let mut blob = capture_blob(root.path(), &oid, bytes.len() as u64, &scratch, &|| false)
        .unwrap()
        .unwrap();
    let polls = std::cell::Cell::new(0);
    let cancelled = || {
        let next = polls.get() + 1;
        polls.set(next);
        // A bounded pulse also makes an incorrectly retried interruption
        // terminate, so the regression fails without hanging its test process.
        (4..128).contains(&next)
    };
    let error = blob
        .copy_checkout(
            Checkout {
                eol: CheckoutEol::AutoCrLf,
                ident: false,
            },
            &mut io::sink(),
            &cancelled,
        )
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]
    #[test]
    fn checkout_matches_git_for_fragmented_identifier_tokens(
        tokens in proptest::collection::vec(proptest::sample::select(vec![
            &b"$Id$"[..], b"$Id: old $", b"$Id: foreign value $", b"$Id:\n",
            b"$I", b"d$", b"Id$", b"x ", b"\r", b"\n", b"\0", b"\x1a",
        ]), 0..48)
    ) {
        let bytes = tokens.concat();
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("gitconfig"), "").unwrap();
        git(root.path(), &["init", "--template="], b"");
        let stored = git(root.path(), &["hash-object", "--no-filters", "-w", "--stdin"], &bytes);
        let oid = String::from_utf8(stored).unwrap();
        std::fs::write(root.path().join(".gitattributes"), "*.txt ident text=auto eol=crlf\n").unwrap();
        let expected = git(root.path(), &["cat-file", "--filters", "--path=data.txt", oid.trim()], b"");
        let (objects, oid) = super::super::tests::fixture(&bytes);
        let scratch = ScratchSpace::new(objects.path(), bytes.len() as u64 + 4096);
        let mut blob = capture_blob(objects.path(), &oid, bytes.len() as u64, &scratch, &|| false).unwrap().unwrap();
        let mut output = Vec::new();
        blob.copy_checkout(Checkout { ident: true, eol: CheckoutEol::AutoCrLf }, &mut output, &|| false).unwrap();
        prop_assert_eq!(output, expected);
    }
}
