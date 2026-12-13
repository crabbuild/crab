use std::fs;

use super::*;

#[test]
fn incremental_repack_preserves_chunk_order_across_read_boundaries() {
    let content: Vec<_> = (0..1_048_579_u32)
        .map(|offset| offset.wrapping_mul(2_654_435_761).rotate_left(offset % 32) as u8)
        .collect();
    let mut chunker = GearChunker::new();
    let mut chunks = chunker.feed(&content);
    chunks.extend(chunker.finalize());
    let expected: Vec<_> = chunks.iter().map(|chunk| chunk.hash).collect();
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&content).unwrap();
    let (_, hashes) = repack_verified_file(
        file,
        XorbBuilder::new(),
        RunId(0),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(hashes, expected);
}

#[test]
fn cancelled_repack_stops_before_reading_content() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = repack_verified_file(
        tempfile::tempfile().unwrap(),
        XorbBuilder::new(),
        RunId(0),
        &cancel,
    );
    assert!(matches!(
        result,
        Err(AuthServerError::Read(source)) if matches!(source.as_ref(), crab_read::ReadError::Cancelled)
    ));
}

struct FakeRewriter;

impl CrabPointerRewriter for FakeRewriter {
    fn rewrite<'a>(
        &'a mut self,
        pointer_bytes: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>>> + 'a>> {
        Box::pin(async move {
            match classify(pointer_bytes) {
                PointerKind::Crab(pointer) => Ok(Pointer {
                    file_hash: pointer.file_hash,
                    size: pointer.size,
                    shard_hint: None,
                }
                .serialize()),
                _ => Err(AuthServerError::AuthFailed {
                    path: "expected crab pointer".into(),
                }),
            }
        })
    }
}

#[tokio::test]
async fn materialize_crab_pointers_rewrites_only_blob_data() {
    let temp = tempfile::tempdir().unwrap();
    let input = temp.path().join("in.fast-export");
    let output = temp.path().join("out.fast-export");
    let pointer = format!(
        "version https://crab.build/spec/v1\nfile-hash {}\nsize 13\n",
        "1".repeat(64)
    );
    let stream = format!(
        "blob\nmark :1\ndata {}\n{}\ncommit refs/heads/main\nmark :2\ndata 5\nblob\n\nM 100644 :1 src/data.bin\n\n",
        pointer.len(),
        pointer
    );
    fs::write(&input, stream).unwrap();

    let mut rewriter = FakeRewriter;
    let rewritten =
        materialize_crab_pointers_in_fast_export(&input, &output, &mut rewriter, &|_, _| Ok(false))
            .await
            .unwrap();
    let out = fs::read(&output).unwrap();
    let text = String::from_utf8_lossy(&out);

    assert_eq!(rewritten.0, 1);
    assert!(text.contains("https://crab.build/spec/v1"));
    assert!(text.contains(&format!(
        "blob\nmark :1\ndata {}\n{}",
        pointer.len(),
        pointer
    )));
    assert!(text.contains("commit refs/heads/main\nmark :2\ndata 5\nblob\n\nM 100644"));
}

fn git(repo: &Path, args: &[&str], input: &[u8]) -> Vec<u8> {
    use std::process::{Command, Stdio};
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn export_modes(mixed: bool) -> (tempfile::TempDir, Vec<u8>, String) {
    let temp = tempfile::tempdir().unwrap();
    git(temp.path(), &["init", "--initial-branch=main"], b"");
    git(temp.path(), &["config", "user.name", "View fixture"], b"");
    git(
        temp.path(),
        &["config", "user.email", "view@example.invalid"],
        b"",
    );
    let pointer = Pointer {
        file_hash: [7; 32],
        size: 13,
        shard_hint: Some([9; 32]),
    }
    .serialize();
    let oid = String::from_utf8(git(
        temp.path(),
        &["hash-object", "-w", "--stdin"],
        &pointer,
    ))
    .unwrap()
    .trim()
    .to_owned();
    let mode = if mixed { "100644" } else { "120000" };
    // Raw paths are arguments, not parsed/re-encoded by the export prepass.
    git(
        temp.path(),
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("{mode},{oid},odd \"path\nname"),
        ],
        b"",
    );
    git(temp.path(), &["commit", "-m", "first"], b"");
    if mixed {
        git(
            temp.path(),
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("120000,{oid},link"),
            ],
            b"",
        );
    } else {
        fs::write(temp.path().join("ordinary"), b"delta history\n").unwrap();
        git(temp.path(), &["add", "ordinary"], b"");
    }
    git(
        temp.path(),
        &["commit", "-m", "inherited tree and mode use"],
        b"",
    );
    let export = git(temp.path(), &["fast-export", "--all"], b"");
    fs::write(temp.path().join("input.export"), export).unwrap();
    (temp, pointer, oid)
}

#[tokio::test]
async fn stock_export_symlink_only_pointer_bytes_survive_delta_history_and_raw_paths() {
    let (temp, pointer, oid) = export_modes(false);
    let output = temp.path().join("output.export");
    let (count, literals) = materialize_crab_pointers_in_fast_export(
        &temp.path().join("input.export"),
        &output,
        &mut FakeRewriter,
        &|_, _| Ok(false),
    )
    .await
    .unwrap();
    assert_eq!(count, 0);
    assert_eq!(literals, BTreeMap::from([(oid, pointer.len() as u64)]));
    let destination = tempfile::tempdir().unwrap();
    git(destination.path(), &["init", "--bare"], b"");
    git(
        destination.path(),
        &["fast-import"],
        &fs::read(output).unwrap(),
    );
    let restored = git(
        destination.path(),
        &["show", "refs/heads/main:odd \"path\nname"],
        b"",
    );
    assert_eq!(restored, pointer);
}

#[tokio::test]
async fn stock_export_mixed_mode_native_blob_needs_exact_captured_literal_authority() {
    let (temp, pointer, oid) = export_modes(true);
    let input = temp.path().join("input.export");
    let output = temp.path().join("output.export");
    assert!(
        materialize_crab_pointers_in_fast_export(&input, &output, &mut FakeRewriter, &|_, _| Ok(
            false
        ))
        .await
        .is_err()
    );
    let (count, literals) = materialize_crab_pointers_in_fast_export(
        &input,
        &output,
        &mut FakeRewriter,
        &|actual, size| Ok(actual == oid && size == pointer.len() as u64),
    )
    .await
    .unwrap();
    assert_eq!(count, 0);
    assert_eq!(literals.get(&oid), Some(&(pointer.len() as u64)));
    let destination = tempfile::tempdir().unwrap();
    git(destination.path(), &["init", "--bare"], b"");
    git(
        destination.path(),
        &["fast-import"],
        &fs::read(output).unwrap(),
    );
    assert_eq!(
        git(destination.path(), &["show", "refs/heads/main:link"], b""),
        pointer
    );
}

#[tokio::test]
async fn export_rejects_unmarked_blob_references_and_does_not_parse_payload_as_commands() {
    let temp = tempfile::tempdir().unwrap();
    let input = temp.path().join("input.export");
    fs::write(
        &input,
        b"blob\nmark :1\ndata 8\nM fake!\n\nM 100644 deadbeef file\n",
    )
    .unwrap();
    assert!(
        materialize_crab_pointers_in_fast_export(
            &input,
            &temp.path().join("out"),
            &mut FakeRewriter,
            &|_, _| Ok(false)
        )
        .await
        .is_err()
    );
}
