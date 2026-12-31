//! Isolated Lance reader. The parent owns authorization and all bytes.
use std::{
    collections::HashMap,
    fmt,
    io::{self, Read, Write},
    sync::{Arc, Mutex},
};

use arrow_ipc::writer::StreamWriter;
use futures_util::stream::{self, BoxStream};
use lance::{dataset::builder::DatasetBuilder, session::Session};
use lance_io::object_store::{
    ObjectStoreParams, ObjectStoreRegistry, WrappingObjectStore,
    providers::memory::MemoryStoreProvider,
};
use object_store::{
    CopyOptions, Error, GetOptions, GetResult, GetResultPayload, ListResult, MultipartUpload,
    ObjectMeta, ObjectStore, PutMultipartOptions, PutOptions, PutPayload, PutResult,
    Result as StoreResult, path::Path,
};
use serde_json::json;

mod edit;
#[cfg(target_os = "linux")]
mod linux;
mod nearest;
mod partition;
#[path = "../../crates/sql-worker/src/policy.rs"]
mod policy;
mod sql;
#[path = "../../crates/sql-worker/src/sum.rs"]
mod sum;
mod transaction;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Debug, Default, Clone)]
struct Pipe {
    index_sizes: Arc<Mutex<HashMap<String, u64>>>,
}

impl fmt::Display for Pipe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Crab pipe")
    }
}

impl WrappingObjectStore for Pipe {
    fn wrap(&self, _: &str, _: Arc<dyn ObjectStore>) -> Arc<dyn ObjectStore> {
        Arc::new(self.clone())
    }
}

fn denied() -> Error {
    Error::NotSupported {
        source: "read-only dataset".into(),
    }
}

fn transport(source: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Error {
    Error::Generic {
        store: "Crab pipe",
        source: source.into(),
    }
}

fn read(location: Path, options: GetOptions) -> StoreResult<GetResult> {
    read_from_pipe(location, options, None)
}

fn read_from_pipe(
    location: Path,
    options: GetOptions,
    pipe: Option<&Pipe>,
) -> StoreResult<GetResult> {
    // One transaction owns the pipe through the final byte, including concurrent scans.
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let path = location.as_ref();
    // Every partition uses the same immutable index files. Register each once
    // with this scan's broker so repeated size queries don't exhaust its frame cap.
    let mut sizes = pipe
        .filter(|_| path.starts_with("table/_indices/"))
        .map(|p| p.index_sizes.lock().map_err(|_| denied()))
        .transpose()?;
    let size = if let Some(size) = sizes.as_ref().and_then(|sizes| sizes.get(path)) {
        *size
    } else {
        writeln!(output, "{}", json!(["size", path])).map_err(transport)?;
        output.flush().map_err(transport)?;
        let mut size = [0; 8];
        input.read_exact(&mut size).map_err(transport)?;
        let size = u64::from_le_bytes(size);
        if size == 0 {
            return Err(Error::NotFound {
                path: path.into(),
                source: "outside inventory".into(),
            });
        }
        if let Some(sizes) = sizes.as_mut() {
            sizes.insert(path.to_string(), size);
        }
        size
    };
    let meta = ObjectMeta {
        location: location.clone(),
        size,
        last_modified: Default::default(),
        e_tag: None,
        version: None,
    };
    options.check_preconditions(&meta)?;
    let range = match options.range {
        Some(r) => r.as_range(size).map_err(transport)?,
        None => 0..size,
    };
    let mut data = Vec::new();
    if !options.head {
        let length = range.end - range.start;
        if !(1..=4 << 20).contains(&length) {
            return Err(denied());
        }
        writeln!(output, "{}", json!(["read", path, range.start, range.end])).map_err(transport)?;
        output.flush().map_err(transport)?;
        data.resize(length as usize, 0);
        input.read_exact(&mut data).map_err(transport)?;
    }
    Ok(GetResult {
        meta,
        range,
        attributes: Default::default(),
        payload: GetResultPayload::Stream(Box::pin(stream::iter([Ok(data.into())]))),
    })
}

#[async_trait::async_trait]
impl ObjectStore for Pipe {
    async fn get_opts(&self, path: &Path, options: GetOptions) -> StoreResult<GetResult> {
        let path = path.clone();
        let pipe = self.clone();
        tokio::task::spawn_blocking(move || read_from_pipe(path, options, Some(&pipe)))
            .await
            .map_err(transport)?
    }

    async fn put_opts(&self, _: &Path, _: PutPayload, _: PutOptions) -> StoreResult<PutResult> {
        Err(denied())
    }

    async fn put_multipart_opts(
        &self,
        _: &Path,
        _: PutMultipartOptions,
    ) -> StoreResult<Box<dyn MultipartUpload>> {
        Err(denied())
    }

    fn delete_stream(
        &self,
        _: BoxStream<'static, StoreResult<Path>>,
    ) -> BoxStream<'static, StoreResult<Path>> {
        Box::pin(stream::iter([Err(denied())]))
    }

    fn list(&self, _: Option<&Path>) -> BoxStream<'static, StoreResult<ObjectMeta>> {
        Box::pin(stream::iter([Err(denied())]))
    }

    async fn list_with_delimiter(&self, _: Option<&Path>) -> StoreResult<ListResult> {
        Err(denied())
    }

    async fn copy_opts(&self, _: &Path, _: &Path, _: CopyOptions) -> StoreResult<()> {
        Err(denied())
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1).peekable();
    #[cfg(target_os = "linux")]
    if args.next().as_deref() != Some("--sandbox") {
        return Err("missing sandbox handshake".into());
    }
    let version = args.next().ok_or("missing version")?.parse::<u64>()?;
    let offset = args.next().ok_or("missing offset")?.parse::<i64>()?;
    let length = args.next().ok_or("missing length")?.parse::<usize>()?;
    let segment = args.peek().is_some_and(|mode| mode == "--segment");
    if segment {
        args.next();
    }
    let limit = if segment { 16_384 } else { 100 };
    if offset < 0 || length > limit || version == 0 || version > i64::MAX as u64 {
        return Err("invalid request".into());
    }
    #[cfg(unix)]
    {
        use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
        let limit = |resource, bound| {
            let max = Some(getrlimit(resource).current.unwrap_or(bound).min(bound));
            setrlimit(
                resource,
                Rlimit {
                    current: max,
                    maximum: max,
                },
            )
        };
        limit(Resource::Core, 0)?;
        limit(Resource::Cpu, 15)?;
        limit(Resource::Nofile, 128)?;
        // All edits use an in-memory object store and SQL spilling is disabled.
        limit(Resource::Fsize, 0)?;
        #[cfg(target_os = "linux")]
        limit(Resource::As, 1 << 30)?;
    }
    // Lance creates an empty spill directory per session. Allocate these under
    // parent-owned scratch before seccomp denies filesystem access. The parent
    // removes the directories even if this process exits during a scan.
    let reader = session(if args.peek().is_some_and(|mode| mode == "--nearest") {
        8 << 20
    } else {
        0
    });
    let writer = args
        .peek()
        .is_some_and(|arg| arg == "--edit")
        .then(|| session(0));
    #[cfg(target_os = "linux")]
    linux::confine()?;
    // Fail closed if the launcher accidentally runs this probe without confinement.
    #[cfg(target_os = "macos")]
    {
        let outside = std::fs::File::open("/etc/hosts");
        let socket = std::net::TcpListener::bind(("127.0.0.1", 0));
        if !outside.is_err_and(|err| err.kind() == io::ErrorKind::PermissionDenied)
            || !socket.is_err_and(|err| err.kind() == io::ErrorKind::PermissionDenied)
        {
            return Err("expected file and network denials".into());
        }
    }
    // The parent must verify the protocol before sending private input.
    io::stdout().write_all(b"crab-lance/1\n")?;
    io::stdout().flush()?;
    if args.peek().is_some_and(|arg| arg == "--probe") {
        return Ok(());
    }
    if args.peek().is_some_and(|arg| arg == "--normalize") {
        return partition::normalize();
    }
    if let Some(mode @ ("--seal" | "--unseal")) = args.peek().map(String::as_str) {
        return partition::process(mode == "--seal").await;
    }
    if args.peek().is_some_and(|mode| mode == "--parquet") {
        let batch = partition::parquet()?;
        return emit(&batch, batch.num_rows());
    }
    // Read private inputs before the first object request. Never expose them in argv.
    let payload = match args.peek().map(String::as_str) {
        Some("--edit") => Some(read_input(4 << 20)?),
        Some("--nearest") => Some(read_input(128 << 10)?),
        Some("--sql") => Some(read_input(16384)?),
        _ => None,
    };
    let dataset = open(Arc::new(Pipe::default()), version, reader).await?;
    let manifest = dataset.manifest();
    if manifest.version != version
        || manifest.branch.is_some()
        || manifest.reader_feature_flags & !lance_table::feature_flags::FLAG_DELETION_FILES != 0
        || !manifest.base_paths.is_empty()
        || manifest.fragments.len() > 1000
        || manifest.schema.fields.is_empty()
        || manifest.schema.fields.len() > 64
        || manifest
            .schema
            .fields_pre_order()
            .any(|field| field.is_blob() || field.is_blob_v2())
    {
        return Err("unsupported manifest".into());
    }
    let mut rows = 0usize;
    for fragment in manifest.fragments.iter() {
        if !fragment.overlays.is_empty()
            || fragment.files.iter().any(|file| {
                file.base_id.is_some()
                    || file.path.contains(['/', '\\', ':'])
                    || !file.path.ends_with(".lance")
            })
        {
            return Err("unsupported fragment".into());
        }
        let deleted = match &fragment.deletion_file {
            Some(file) => file.num_deleted_rows.ok_or("unknown deletion count")?,
            None => 0,
        };
        let live = fragment
            .physical_rows
            .and_then(|n| n.checked_sub(deleted))
            .ok_or("unknown row count")?;
        rows = rows.checked_add(live).ok_or("row count overflow")?;
    }
    if let Some(mode @ ("--validate" | "--append")) = args.peek().map(String::as_str) {
        let result = transaction::validate(&dataset, mode == "--append").await?;
        let mut output = io::stdout().lock();
        writeln!(output, "{}", json!(["files", result.len(), rows]))?;
        output.write_all(&result)?;
        return Ok(());
    }
    if let Some(input) = payload {
        if let Some(writer) = writer {
            return edit::process(&dataset, rows, &input, writer).await;
        }
        if args.peek().is_some_and(|mode| mode == "--nearest") {
            return nearest::process(&dataset, rows, &input).await;
        }
        let query = String::from_utf8(input)?;
        let result = sql::query(dataset, &query).await?;
        let mut output = io::stdout().lock();
        writeln!(output, "{}", json!(["json", result.len(), rows]))?;
        output.write_all(&result)?;
        return Ok(());
    }
    let length = if args.peek().is_some_and(|arg| arg == "--profile") {
        args.next();
        if rows > 16_384 {
            return Err("profile exceeds budget".into());
        }
        rows
    } else {
        length
    };
    let mut columns = Vec::new();
    for id in args {
        let index = id
            .parse::<usize>()?
            .checked_sub(1)
            .ok_or("invalid column")?;
        let field = manifest.schema.fields.get(index).ok_or("invalid column")?;
        columns.push(field.name.as_str());
    }
    let batch = if length == 0 {
        arrow_array::RecordBatch::new_empty(Arc::new((&manifest.schema).into()))
    } else {
        let mut scan = dataset.scan();
        scan.use_index(false).use_scalar_index(false);
        if !columns.is_empty() {
            scan.project(&columns)?;
        }
        scan.limit(Some(length as i64), Some(offset))?
            .try_into_batch()
            .await?
    };
    emit(&batch, rows)
}

fn read_input(max: usize) -> Result<Vec<u8>> {
    let mut size = [0; 4];
    io::stdin().read_exact(&mut size)?;
    let size = u32::from_le_bytes(size) as usize;
    if !(1..=max).contains(&size) {
        return Err("invalid input length".into());
    }
    let mut bytes = vec![0; size];
    io::stdin().read_exact(&mut bytes)?;
    Ok(bytes)
}

fn session(index_cache: usize) -> Arc<Session> {
    let registry = ObjectStoreRegistry::empty();
    registry.insert("memory", Arc::new(MemoryStoreProvider));
    Arc::new(Session::new(index_cache, 8 << 20, Arc::new(registry)))
}

async fn open(
    store: Arc<dyn WrappingObjectStore>,
    version: u64,
    session: Arc<Session>,
) -> Result<lance::Dataset> {
    let params = ObjectStoreParams {
        object_store_wrapper: Some(store),
        ..Default::default()
    };
    Ok(DatasetBuilder::from_uri("memory:///table")
        .with_session(session)
        .with_store_params(params)
        .with_version(version)
        .load()
        .await?)
}

fn emit(batch: &arrow_array::RecordBatch, rows: usize) -> Result<()> {
    if batch.get_array_memory_size() > 8 << 20 {
        return Err("oversized result".into());
    }
    let mut bytes = vec![];
    {
        let mut writer = StreamWriter::try_new(&mut bytes, &batch.schema())?;
        writer.write(batch)?;
        writer.finish()?;
    }
    let mut output = io::stdout().lock();
    writeln!(output, "{}", json!(["ipc", bytes.len(), rows]))?;
    output.write_all(&bytes)?;
    Ok(())
}
