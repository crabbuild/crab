//! One sandboxed scan. Only the parent can resolve Git paths or open storage.
use std::{collections::HashMap, path::Path as FsPath, process::Stdio};

use bytes::Bytes;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::{Mutex, OwnedSemaphorePermit, Semaphore, SemaphorePermit},
};

use super::*;
use crate::api::dataset_timing::Phase;
use crate::api::datasets::index::Error;

const MAX_RANGE: u64 = 4 << 20;
const MAX_BYTES: u64 = 16 << 20;
const MAX_IPC: usize = 8 << 20;

pub(in crate::api::datasets) struct Workers {
    global: Semaphore,
    owners: Mutex<HashMap<String, std::sync::Weak<Semaphore>>>,
}

impl Workers {
    pub(in crate::api::datasets) fn new() -> Self {
        Self {
            global: Semaphore::new(4),
            owners: Mutex::default(),
        }
    }

    async fn acquire(
        &self,
        owner: &str,
    ) -> Result<(OwnedSemaphorePermit, SemaphorePermit<'_>), Problem> {
        // Acquire the owner slot first. A burst from one owner must leave
        // a decoder available for another owner, including background jobs.
        let limit = {
            let mut owners = self.owners.lock().await;
            owners.retain(|_, slot| slot.strong_count() != 0);
            let slot = owners.entry(owner.to_ascii_lowercase()).or_default();
            slot.upgrade().unwrap_or_else(|| {
                let limit = Arc::new(Semaphore::new(3));
                *slot = Arc::downgrade(&limit);
                limit
            })
        };
        let local = limit.acquire_owned().await.map_err(|_| Error::Cancelled)?;
        let global = self.global.acquire().await.map_err(|_| Error::Cancelled)?;
        Ok((local, global))
    }
}

#[cfg(target_os = "macos")]
fn sandbox(exe: &FsPath, scratch: &FsPath) -> Result<Command, Problem> {
    let path = |p: &FsPath| serde_json::to_string(p).map_err(Error::from);
    let binary = path(exe)?;
    let directory = path(scratch)?;
    // Lance creates a temporary spill directory when constructing a session,
    // even with spilling disabled. Only directories may be created here.
    let profile = format!(
        r#"(version 1)
        (deny default)
        (import "dyld-support.sb")
        (allow process-exec (literal {binary}))
        (allow sysctl-read)
        (allow file-read* (literal "/dev/urandom") (literal {binary}))
        (allow file-read* (subpath {directory}))
        (allow file-write-create file-write-unlink
            (require-all (subpath {directory}) (vnode-type DIRECTORY)))"#
    );
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command.args(["-p", &profile]).arg(exe);
    Ok(command)
}

#[cfg(target_os = "linux")]
fn sandbox(exe: &FsPath, _: &FsPath) -> Result<Command, Problem> {
    // A reader predating the in-process seccomp filter must reject this
    // invocation before requesting repository bytes.
    let mut command = Command::new(exe);
    command.arg("--sandbox");
    Ok(command)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn sandbox(_: &FsPath, _: &FsPath) -> Result<Command, Problem> {
    Err(Problem::Capability)
}

pub(super) fn relative<'a>(key: &'a str, version: &str) -> Result<&'a str, Problem> {
    let path = key.strip_prefix("table/").ok_or(Error::Invalid)?;
    let (dir, name) = path.split_once('/').ok_or(Error::Invalid)?;
    if !name
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
    {
        return Err(Error::Invalid.into());
    }
    let allowed = match dir {
        "_versions" => {
            let v = version.parse::<u64>().map_err(|_| Error::Invalid)?;
            name == format!("{v}.manifest") || name == format!("{:020}.manifest", u64::MAX - v)
        }
        "data" => name.ends_with(".lance"),
        "_deletions" => name.ends_with(".arrow") || name.ends_with(".bin"),
        _ => false,
    };
    allowed.then_some(path).ok_or(Error::Invalid.into())
}

// Index paths are read-only capabilities for nearest queries. Keeping them
// out of relative() also keeps the transaction writer from accepting segments.
fn index_path(key: &str) -> Option<&str> {
    let path = key.strip_prefix("table/")?;
    let (segment, file) = path.strip_prefix("_indices/")?.split_once('/')?;
    if !matches!(file, "index.idx" | "auxiliary.idx")
        || uuid::Uuid::parse_str(segment).ok()?.to_string() != segment
    {
        return None;
    }
    Some(path)
}

struct File {
    source: sharded::Source,
    tail: Option<Bytes>,
}

impl File {
    async fn range(
        &mut self,
        reader: &sharded::Reader<'_>,
        start: u64,
        end: u64,
        suffix: u64,
        budget: &mut u64,
    ) -> Result<Bytes, Problem> {
        let size = self.source.size;
        if end > size || start >= end || end - start > MAX_RANGE {
            return Err(Error::Invalid.into());
        }
        // Coalesce nearby footer and column requests within this snapshot only.
        let tail = size.saturating_sub(suffix);
        if start < tail {
            *budget = budget.checked_sub(end - start).ok_or(Problem::Budget)?;
            return self.source.read(reader, start..end).await;
        }
        if self.tail.is_none() {
            *budget = budget.checked_sub(size - tail).ok_or(Problem::Budget)?;
            self.tail = Some(self.source.read(reader, tail..size).await?);
        }
        let bytes = self.tail.as_ref().ok_or(Error::Invalid)?;
        Ok(bytes.slice((start - tail) as usize..(end - tail) as usize))
    }
}

pub(in crate::api::datasets) async fn scan(
    reader: &sharded::Reader<'_>,
    table: Option<&Declaration>,
    scan: Scan<'_>,
) -> Result<(u64, Vec<u8>), Problem> {
    run(
        reader.server,
        reader.repo,
        reader.cancel,
        Some(reader),
        table,
        scan,
    )
    .await
}

pub(in crate::api::datasets) async fn partition(
    server: &Server,
    repo: &Repository,
    scan: Scan<'_>,
) -> Result<(u64, Vec<u8>), Problem> {
    run(server, repo, &server.cancellation, None, None, scan).await
}

async fn run(
    server: &Server,
    repo: &Repository,
    cancel: &CancellationToken,
    reader: Option<&sharded::Reader<'_>>,
    table: Option<&Declaration>,
    scan: Scan<'_>,
) -> Result<(u64, Vec<u8>), Problem> {
    let timing = reader.and_then(|r| r.timing);
    let workers = &server.dataset_indexes.lance_workers;
    let permit = Phase::LanceQueue.measure(timing, async {
        tokio::time::timeout(Duration::from_secs(2), workers.acquire(&repo.config.owner)).await
    });
    let _slot = tokio::select! {
        _ = cancel.cancelled() => return Err(Error::Cancelled.into()),
        result = permit => result.map_err(|_| Problem::Capacity("lance_worker"))??,
    };
    // Include startup, both pipe directions and exit in the deadline. Dropping
    // the exchange kills the child even while it is blocked on a partial frame.
    let _elapsed = Phase::LanceWorker.start(timing);
    tokio::select! {
        _ = cancel.cancelled() => Err(Error::Cancelled.into()),
        result = tokio::time::timeout(Duration::from_secs(20), exchange(server,cancel,reader, table, scan)) =>
            result.map_err(|_| Problem::Timeout)?,
    }
}

async fn exchange(
    server: &Server,
    cancel: &CancellationToken,
    reader: Option<&sharded::Reader<'_>>,
    table: Option<&Declaration>,
    scan: Scan<'_>,
) -> Result<(u64, Vec<u8>), Problem> {
    #[cfg(test)]
    let exe = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("lance-reader/target/debug/crab-lance-reader");
    #[cfg(not(test))]
    let exe = std::env::current_exe()
        .map_err(Error::from)?
        .with_file_name("crab-lance-reader");
    let exe = tokio::fs::canonicalize(exe)
        .await
        .map_err(|_| Problem::Capability)?;
    let staging = server
        .local_staging
        .create(8 << 20, cancel)
        .await
        .map_err(Error::from)?;
    let scratch = tokio::fs::canonicalize(staging.path())
        .await
        .map_err(Error::from)?;
    let mut command = sandbox(&exe, &scratch)?;
    command
        .env_clear()
        .env("RAYON_NUM_THREADS", "2")
        .env("LANCE_CPU_THREADS", "2")
        .env("LANCE_IO_THREADS", "2");
    command.env("TMPDIR", &scratch);
    let (offset, length, columns) = match scan {
        Scan::Page(offset, length, columns) | Scan::Segment(offset, length, columns) => {
            (offset, length, columns)
        }
        Scan::Snapshot(_, offset, length) => (offset, length, &[][..]),
        Scan::Profile(ids) => (0, 0, ids),
        _ => (0, 0, &[][..]),
    };
    command
        .current_dir(&scratch)
        .arg(table.map_or("1", |t| t.table_version.as_str()))
        .arg(offset.to_string())
        .arg(length.to_string());
    let staged = match scan {
        Scan::Validate(files) => Some(files),
        _ => None,
    };
    let mut overlay = match scan {
        Scan::Append(entry) | Scan::Snapshot(entry, ..) => Some(managed::Overlay::new(entry)),
        _ => None,
    };
    let (encoding, args): (_, &[&[u8]]) = match scan {
        Scan::Sql(sql) if sql.is_empty() || sql.len() > 16_384 => return Err(Problem::Budget),
        Scan::Sql(sql) => {
            command.arg("--sql");
            ("json", &[sql.as_bytes()])
        }
        Scan::Nearest(query) => {
            command.arg("--nearest");
            ("nearest", &[query])
        }
        Scan::Edit(changes) => {
            command.arg("--edit");
            ("draft", &[changes])
        }
        Scan::Validate(_) => {
            command.arg("--validate");
            ("files", &[])
        }
        Scan::Append(_) => {
            command.arg("--append");
            ("files", &[])
        }
        Scan::Segment(..) => {
            command.arg("--segment");
            ("ipc", &[])
        }
        Scan::Profile(_) => {
            command.arg("--profile");
            ("ipc", &[])
        }
        Scan::Normalize(body) => {
            command.arg("--normalize");
            ("ipc", &[body])
        }
        Scan::Seal(batch) => {
            command.arg("--seal");
            ("lance", &[batch])
        }
        Scan::Unseal(file) => {
            command.arg("--unseal");
            ("ipc", &[file])
        }
        Scan::Parquet(fields, body) => {
            command.arg("--parquet");
            ("ipc", &[fields, body])
        }
        _ => ("ipc", &[]),
    };
    command.args(columns.iter().map(usize::to_string));
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| Problem::Capability)?;
    let mut output = BufReader::new(child.stdout.take().ok_or(Error::Invalid)?);
    let mut hello = [0; b"crab-lance/1\n".len()];
    output
        .read_exact(&mut hello)
        .await
        .map_err(|_| Problem::Capability)?;
    if &hello != b"crab-lance/1\n" {
        return Err(Problem::Capability);
    }
    let mut input = child.stdin.take().ok_or(Error::Invalid)?;
    for body in args {
        if !(1..=MAX_IPC).contains(&body.len()) {
            return Err(Problem::Budget);
        }
        input
            .write_u32_le(body.len() as u32)
            .await
            .map_err(Error::from)?;
        input.write_all(body).await.map_err(Error::from)?;
    }
    let response_limit = if encoding == "draft" {
        16 << 20
    } else {
        MAX_IPC
    };
    let mut files = HashMap::new();
    let mut remaining = MAX_BYTES;
    let mut transferred = MAX_BYTES;
    for _ in 0..128 {
        let mut line = Vec::new();
        (&mut output)
            .take(512)
            .read_until(b'\n', &mut line)
            .await
            .map_err(Error::from)?;
        if !line.ends_with(b"\n") {
            return Err(Error::Input("Missing or unsupported Lance table data").into());
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Message {
            Size(String, String),
            Read(String, String, u64, u64),
            Batch(String, usize, u64),
        }
        match serde_json::from_slice(&line).map_err(Error::from)? {
            Message::Size(op, code) if op == "invalid" && encoding == "nearest" => {
                return Err(super::input(match code.as_str() {
                    "key" => {
                        "Use a nonempty string or integer key. Comparisons require unique keys on both revisions."
                    }
                    "index" => {
                        "Choose a vector column with one local IVF_FLAT index covering live fragments."
                    }
                    "limit" => "Key verification supports up to 16,384 live rows per revision.",
                    _ => "Check the float32 vector column, dimension and query values.",
                }));
            }
            Message::Size(op, code) if op == "invalid" && encoding == "draft" => {
                return Err(super::input(match code.as_str() {
                    "schema" => {
                        "This table needs supported local indexes and JSON-compatible columns."
                    }
                    "row" => "Choose each existing row only once at this revision.",
                    "values" => {
                        "Check column names, required values, data types and vector lengths. Each update must change a value."
                    }
                    "limit" => {
                        "This edit exceeds the Lance preview limits. Try fewer or smaller rows."
                    }
                    _ => "Unable to prepare this Lance update.",
                }));
            }
            Message::Size(op, key) if op == "size" => {
                let reader = reader.ok_or(Error::Invalid)?;
                let table = table.ok_or(Error::Invalid)?;
                // The validator can read the proposed delta and its exact parent.
                // Never let a staged key fall through to a different commit.
                if let Some(size) = overlay.as_ref().and_then(|o| o.size(&key)) {
                    input.write_u64_le(size).await.map_err(Error::from)?;
                    continue;
                }
                if let Some(file) = staged.and_then(|s| s.get(&key)) {
                    input.write_u64_le(file.size()).await.map_err(Error::from)?;
                    continue;
                }
                if (staged.is_some() || overlay.is_some())
                    && key.starts_with("table/_versions/")
                    && relative(&key, &table.table_version).is_ok()
                {
                    input.write_u64_le(0).await.map_err(Error::from)?;
                    continue;
                }
                let version = if staged.is_some() || overlay.is_some() {
                    (table
                        .table_version
                        .parse::<u64>()
                        .map_err(|_| Error::Invalid)?
                        - 1)
                    .to_string()
                } else {
                    table.table_version.clone()
                };
                let path = if encoding == "nearest" && key.starts_with("table/_indices/") {
                    index_path(&key).ok_or(Error::Invalid)?
                } else {
                    relative(&key, &version)?
                };
                if !files.contains_key(&key) {
                    let path = format!("{}/{path}", table.path);
                    match sharded::Source::open(reader.data, &path).await {
                        Ok(source) => {
                            files.insert(key.clone(), File { source, tail: None });
                        }
                        // Lance probes both manifest naming schemes for an exact version.
                        Err(problem) if missing_manifest(&problem) => {}
                        Err(error) => return Err(error),
                    }
                }
                let size = files.get(&key).map_or(0, |f| f.source.size);
                input.write_u64_le(size).await.map_err(Error::from)?;
            }
            Message::Read(op, key, start, end) if op == "read" => {
                let reader = reader.ok_or(Error::Invalid)?;
                let size = end.checked_sub(start).ok_or(Error::Invalid)?;
                transferred = transferred.checked_sub(size).ok_or(Problem::Budget)?;
                if let Some(overlay) = overlay.as_mut()
                    && let Some(length) = overlay.size(&key)
                {
                    if size == 0 || size > MAX_RANGE || end > length {
                        return Err(Error::Invalid.into());
                    }
                    let bytes = overlay
                        .range(reader.repo, &key, start..end, &mut remaining)
                        .await?;
                    input.write_all(&bytes).await.map_err(Error::from)?;
                    continue;
                }
                if let Some(file) = staged.and_then(|s| s.get(&key)) {
                    if size > MAX_RANGE {
                        return Err(Error::Invalid.into());
                    }
                    let bytes = file.read(start, end).await?;
                    input.write_all(&bytes).await.map_err(Error::from)?;
                    continue;
                }
                let file = files.get_mut(&key).ok_or(Error::Invalid)?;
                let suffix = if key.ends_with(".manifest") {
                    128 << 10
                } else {
                    64 << 10
                };
                let bytes = file
                    .range(reader, start, end, suffix, &mut remaining)
                    .await?;
                input.write_all(&bytes).await.map_err(Error::from)?;
            }
            Message::Batch(op, size, rows)
                if op == encoding && (1..=response_limit).contains(&size) && rows < 1 << 53 =>
            {
                let mut bytes = vec![0; size];
                output.read_exact(&mut bytes).await.map_err(Error::from)?;
                if !child.wait().await.map_err(Error::from)?.success() {
                    return Err(Error::Invalid.into());
                }
                return Ok((rows, bytes));
            }
            _ => return Err(Error::Invalid.into()),
        }
    }
    Err(Problem::Budget)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_reads_only_canonical_index_files_and_never_stages_them() {
        let dir = "table/_indices/01234567-89ab-cdef-0123-456789abcdef";
        for file in ["index.idx", "auxiliary.idx"] {
            let path = format!("{dir}/{file}");
            assert!(index_path(&path).is_some());
            assert!(relative(&path, "1").is_err());
        }
        for key in [
            format!("{dir}/other.idx"),
            format!("{dir}/../index.idx"),
            "table/_indices/../index.idx".into(),
            "table/_indices/0123456789abcdef0123456789abcdef/index.idx".into(),
        ] {
            assert!(index_path(&key).is_none());
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_cancelled_owner_wait_releases_capacity_for_the_next_read() {
        let workers = Workers::new();
        let a = workers.acquire("team").await.unwrap();
        let b = workers.acquire("team").await.unwrap();
        let c = workers.acquire("team").await.unwrap();
        let cancelled =
            tokio::time::timeout(Duration::from_millis(10), workers.acquire("TEAM")).await;
        assert!(cancelled.is_err());
        let other = workers.acquire("another").await.unwrap();
        drop((a, b, c, other));
        assert_eq!(workers.global.available_permits(), 4);
        assert!(workers.acquire("team").await.is_ok());
    }
}
