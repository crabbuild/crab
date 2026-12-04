use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::future::Future;
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, Write};
use std::path::Path;
use std::pin::Pin;

use crab_git::{PointerKind, classify};
use crab_read::ShardHydrator;
use crab_types::pointer::Pointer;
use crab_xet::chunker::GearChunker;
use crab_xet::hash::MerkleHash;
use crab_xet::xorb::builder::{RunId, XorbBuilder, XorbResult};
use tokio_util::sync::CancellationToken;

use crate::error::{AuthServerError, Result};

pub(super) trait CrabPointerRewriter {
    fn rewrite<'a>(
        &'a mut self,
        pointer_bytes: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>>> + 'a>>;
}

pub(super) struct RepackedFile {
    pub(super) file_hash: MerkleHash,
    pub(super) size: u64,
    pub(super) chunk_hashes: Vec<MerkleHash>,
}

pub(super) struct ViewCrabObjects {
    pub(super) files: Vec<RepackedFile>,
    pub(super) xorbs: Vec<XorbResult>,
}

pub(super) struct ViewCrabRepacker {
    hydrator: ShardHydrator,
    builder: XorbBuilder,
    files: Vec<RepackedFile>,
    seen_files: HashMap<MerkleHash, usize>,
    next_run_id: u64,
}

impl ViewCrabRepacker {
    pub(super) fn new(hydrator: ShardHydrator) -> Self {
        Self {
            hydrator,
            builder: XorbBuilder::new(),
            files: Vec::new(),
            seen_files: HashMap::new(),
            next_run_id: 0,
        }
    }

    pub(super) fn finish(self) -> Result<ViewCrabObjects> {
        Ok(ViewCrabObjects {
            files: self.files,
            xorbs: self.builder.finalize()?,
        })
    }
}

impl CrabPointerRewriter for ViewCrabRepacker {
    fn rewrite<'a>(
        &'a mut self,
        pointer_bytes: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>>> + 'a>> {
        Box::pin(async move {
            let pointer = Pointer::parse(pointer_bytes)?;
            let file_hash = MerkleHash::from(pointer.file_hash);
            if self.seen_files.contains_key(&file_hash) {
                return Ok(Pointer {
                    file_hash: pointer.file_hash,
                    size: pointer.size,
                    shard_hint: None,
                }
                .serialize());
            }

            // Keep unverified output operation-owned. The anonymous file is
            // released with its handles, including failed/cancelled reads.
            let cancel = CancellationToken::new();
            let _cancel_on_drop = cancel.clone().drop_guard();
            let content = tempfile::tempfile()?;
            self.hydrator
                .reconstruct_to_writer_with_cancel(&pointer, content.try_clone()?, None, &cancel)
                .await
                .map_err(AuthServerError::from)?;
            let run_id = RunId(self.next_run_id);
            self.next_run_id = self.next_run_id.saturating_add(1);
            // Chunking/compression and temporary-file I/O must not block the
            // runtime. A failure aborts view creation before publication.
            let builder = std::mem::take(&mut self.builder);
            let (builder, chunk_hashes) = tokio::task::spawn_blocking(move || {
                repack_verified_file(content, builder, run_id, &cancel)
            })
            .await
            .map_err(|source| AuthServerError::ViewRepackJoin { source })??;
            self.builder = builder;

            self.seen_files.insert(file_hash, self.files.len());
            self.files.push(RepackedFile {
                file_hash,
                size: pointer.size,
                chunk_hashes,
            });

            Ok(Pointer {
                file_hash: pointer.file_hash,
                size: pointer.size,
                shard_hint: None,
            }
            .serialize())
        })
    }
}

fn repack_verified_file(
    mut content: File,
    mut builder: XorbBuilder,
    run_id: RunId,
    cancel: &CancellationToken,
) -> Result<(XorbBuilder, Vec<MerkleHash>)> {
    content.rewind()?;
    let mut buffer = [0; 64 * 1024];
    let mut chunker = GearChunker::new();
    let mut hashes = Vec::new();
    loop {
        if cancel.is_cancelled() {
            return Err(AuthServerError::from(crab_read::ReadError::Cancelled));
        }
        let len = content.read(&mut buffer)?;
        if len == 0 {
            break;
        }
        for chunk in chunker.feed(&buffer[..len]) {
            hashes.push(chunk.hash);
            builder.push(&chunk, run_id)?;
        }
    }
    if let Some(chunk) = chunker.finalize() {
        hashes.push(chunk.hash);
        builder.push(&chunk, run_id)?;
    }
    Ok((builder, hashes))
}

#[derive(Clone, Copy, Default)]
struct BlobModes {
    regular: bool,
    symlink: bool,
}

// Only stock fast-export's marked blob grammar is accepted. A first pass over
// the local stream sees later mode changes without a second pack/provider read.
fn exported_blob_modes(input: &Path) -> Result<BTreeMap<u64, BlobModes>> {
    let mut reader = BufReader::new(File::open(input)?);
    let mut modes = BTreeMap::new();
    let mut blob = false;
    let mut marked = false;
    loop {
        let line = export_line(&mut reader)?;
        if line.is_empty() {
            break;
        }
        if line == b"blob\n" {
            blob = true;
            marked = false;
            continue;
        }
        if let Some(mark) = line.strip_prefix(b"mark ") {
            if blob {
                let mark = parse_mark(mark.strip_suffix(b"\n").unwrap_or(mark))?;
                if modes.insert(mark, BlobModes::default()).is_some()
                    || modes.len() as u64
                        > crab_metadata::git_visibility::MAX_GIT_VISIBILITY_OBJECTS
                {
                    return Err(export_error("duplicate or excessive blob marks"));
                }
                marked = true;
            }
        }
        if let Some(size) = parse_fast_export_data_line(&line)? {
            if blob && !marked {
                return Err(export_error("unmarked blob data"));
            }
            copy_fast_export_data_block(&mut reader, &mut std::io::sink(), size)?;
            blob = false;
        }
        if let Some(change) = line.strip_prefix(b"M ") {
            let mut fields = change.splitn(3, |byte| *byte == b' ');
            let mode = fields
                .next()
                .ok_or_else(|| export_error("missing file mode"))?;
            let reference = fields
                .next()
                .ok_or_else(|| export_error("missing blob reference"))?;
            if fields.next().is_none() {
                return Err(export_error("missing file path"));
            }
            if mode == b"160000" {
                // Gitlinks refer to commits, never blob bodies.
                if gix_hash::ObjectId::from_hex(reference).is_err() {
                    return Err(export_error("unsupported gitlink reference"));
                }
                continue;
            }
            let entry = modes
                .get_mut(&parse_mark(reference)?)
                .ok_or_else(|| export_error("file references an unknown blob mark"))?;
            match mode {
                b"100644" | b"100755" => entry.regular = true,
                b"120000" => entry.symlink = true,
                _ => return Err(export_error("unsupported file mode")),
            }
        }
    }
    Ok(modes)
}

fn export_error(message: &str) -> AuthServerError {
    AuthServerError::invalid(format!("invalid fast-export stream: {message}"))
}

fn parse_mark(bytes: &[u8]) -> Result<u64> {
    let digits = bytes
        .strip_prefix(b":")
        .ok_or_else(|| export_error("expected a marked blob reference"))?;
    let text = std::str::from_utf8(digits).map_err(|_| export_error("invalid mark"))?;
    let mark = text
        .parse::<u64>()
        .map_err(|_| export_error("invalid mark"))?;
    if mark == 0 {
        return Err(export_error("zero mark"));
    }
    Ok(mark)
}

fn export_line(reader: &mut impl BufRead) -> Result<Vec<u8>> {
    let mut line = Vec::new();
    // Paths and metadata are bounded independently from streamed blob payloads.
    reader.take(1024 * 1024 + 1).read_until(b'\n', &mut line)?;
    if line.len() > 1024 * 1024 || (!line.is_empty() && !line.ends_with(b"\n")) {
        return Err(export_error("truncated or excessive metadata line"));
    }
    Ok(line)
}

pub(super) async fn materialize_crab_pointers_in_fast_export(
    input: &Path,
    output: &Path,
    rewriter: &mut dyn CrabPointerRewriter,
    is_literal: &dyn Fn(&str, u64) -> Result<bool>,
) -> Result<(usize, BTreeMap<String, u64>)> {
    let modes = exported_blob_modes(input)?;
    let mut reader = BufReader::new(File::open(input)?);
    let mut writer = BufWriter::new(File::create(output)?);
    let mut rewritten = 0;
    let mut literals = BTreeMap::new();
    let mut blob = false;
    let mut mark = None;
    loop {
        let line = export_line(&mut reader)?;
        if line.is_empty() {
            break;
        }
        if line == b"blob\n" {
            blob = true;
            mark = None;
        }
        if blob && let Some(value) = line.strip_prefix(b"mark ") {
            mark = Some(parse_mark(value.strip_suffix(b"\n").unwrap_or(value))?);
        }
        let Some(size) = parse_fast_export_data_line(&line)? else {
            writer.write_all(&line)?;
            continue;
        };
        if !blob || size >= crab_git::MAX_LFS_POINTER_SIZE {
            writer.write_all(&line)?;
            copy_fast_export_data_block(&mut reader, &mut writer, size)?;
            blob = false;
            continue;
        }
        let mut data = vec![0; size];
        reader.read_exact(&mut data)?;
        let had_lf = consume_optional_lf(&mut reader)?;
        let mut replacement = None;
        if matches!(classify(&data), PointerKind::Crab(_)) {
            let oid = crab_git::pointer_intent::blob_id(&data)
                .map_err(|source| AuthServerError::Io(std::io::Error::other(source)))?
                .to_string();
            let mode = modes
                .get(&mark.ok_or_else(|| export_error("blob has no mark"))?)
                .ok_or_else(|| export_error("blob mark absent from prepass"))?;
            if is_literal(&oid, size as u64)? || (mode.symlink && !mode.regular) {
                literals.insert(oid, size as u64);
            } else {
                if !mode.regular || mode.symlink {
                    return Err(export_error(
                        "native blob has ambiguous regular/symlink use",
                    ));
                }
                replacement = Some(rewriter.rewrite(&data).await?);
                rewritten += 1;
            }
        }
        if let Some(bytes) = replacement {
            writeln!(writer, "data {}", bytes.len())?;
            writer.write_all(&bytes)?;
            writer.write_all(b"\n")?;
        } else {
            writer.write_all(&line)?;
            writer.write_all(&data)?;
            if had_lf {
                writer.write_all(b"\n")?;
            }
        }
        blob = false;
    }
    writer.flush()?;
    Ok((rewritten, literals))
}

fn copy_fast_export_data_block(
    reader: &mut impl BufRead,
    writer: &mut impl Write,
    size: usize,
) -> Result<()> {
    let copied = std::io::copy(&mut reader.take(size as u64), writer)?;
    if copied != size as u64 {
        return Err(export_error("truncated data block"));
    }
    if consume_optional_lf(reader)? {
        writer.write_all(b"\n")?;
    }
    Ok(())
}

fn consume_optional_lf<R: BufRead>(reader: &mut R) -> Result<bool> {
    let buffer = reader.fill_buf().map_err(AuthServerError::Io)?;
    if buffer.first() == Some(&b'\n') {
        reader.consume(1);
        Ok(true)
    } else {
        Ok(false)
    }
}

fn parse_fast_export_data_line(line: &[u8]) -> Result<Option<usize>> {
    let mut trimmed = line;
    if let Some(without_lf) = trimmed.strip_suffix(b"\n") {
        trimmed = without_lf;
    }
    if let Some(without_cr) = trimmed.strip_suffix(b"\r") {
        trimmed = without_cr;
    }
    let Some(size) = trimmed.strip_prefix(b"data ") else {
        return Ok(None);
    };
    let size = std::str::from_utf8(size)
        .map_err(|e| AuthServerError::AuthFailed {
            path: format!("fast-export data size is not UTF-8: {e}"),
        })?
        .parse::<usize>()
        .map_err(|e| AuthServerError::AuthFailed {
            path: format!("fast-export data size is invalid: {e}"),
        })?;
    Ok(Some(size))
}

#[cfg(test)]
mod tests {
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
            materialize_crab_pointers_in_fast_export(&input, &output, &mut rewriter, &|_, _| {
                Ok(false)
            })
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
            materialize_crab_pointers_in_fast_export(
                &input,
                &output,
                &mut FakeRewriter,
                &|_, _| Ok(false)
            )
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
}
