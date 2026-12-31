//! Repository-local chunk reuse for negotiated Git LFS uploads.
use super::*;
use crab_xet::{chunker::GearChunker, hash::compute_data_hash};
use std::{
    collections::HashMap,
    io::{Seek, SeekFrom, Write},
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub(super) const MAX_SIZE: u64 = 4 << 30;
const MAX_BATCH: usize = 8 << 20;
type Chunk = (String, u32);

#[derive(Default)]
pub(crate) struct Sessions(Arc<Mutex<HashMap<Uuid, Arc<Session>>>>);

struct Session {
    repository: Uuid,
    grant: (Uuid, u64),
    pointer: LfsPointer,
    stage: Mutex<Option<Stage>>,
    finished: CancellationToken,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.finished.cancel();
    }
}

enum Stage {
    Local(LocalStage),
    Direct(direct::Incoming),
}

struct LocalStage {
    directory: crate::local_disk::StagingDirectory,
    plan: Plan,
}

#[derive(Deserialize)]
struct Recipe {
    #[serde(default)]
    direct: bool,
    repository: Uuid,
    oid: String,
    size: u64,
    chunks: Vec<Chunk>,
    base: Option<Object>,
    resume: Option<Uuid>,
}

struct Plan {
    chunks: Vec<Chunk>,
    offsets: HashMap<Chunk, Vec<u64>>,
    missing: Vec<usize>,
}

impl Plan {
    fn new(chunks: Vec<Chunk>, size: u64) -> Result<Self> {
        if !(1..=MAX_SIZE).contains(&size) || chunks.len() > 131072 {
            return Err(Error::TooLarge);
        }
        let mut offsets = HashMap::<Chunk, Vec<u64>>::new();
        let mut missing = Vec::new();
        let mut position = 0;
        for (index, key @ (hash, length)) in chunks.iter().enumerate() {
            if !(1..=1024 * 1024).contains(length)
                || hash.len() != 64
                || !hash
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            {
                return Err(Error::Request("Invalid Xet chunk"));
            }
            let positions = offsets.entry(key.clone()).or_default();
            if positions.is_empty() {
                missing.push(index);
            }
            positions.push(position);
            position += u64::from(*length);
        }
        if position != size {
            return Err(Error::Request("Xet recipe does not cover object"));
        }
        Ok(Self {
            chunks,
            offsets,
            missing,
        })
    }

    fn write(file: &mut std::fs::File, offsets: &[u64], bytes: &[u8]) -> Result<()> {
        for offset in offsets {
            file.seek(SeekFrom::Start(*offset))?;
            file.write_all(bytes)?;
        }
        Ok(())
    }

    fn append(&mut self, file: &mut std::fs::File, first: usize, mut bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() || self.missing.first() != Some(&first) {
            return Err(Error::Request("Unexpected Xet batch position"));
        }
        let mut count = 0;
        while !bytes.is_empty() {
            let index = *self
                .missing
                .get(count)
                .ok_or(Error::Request("Extra Xet data"))?;
            let key = &self.chunks[index];
            let (part, rest) = bytes
                .split_at_checked(key.1 as usize)
                .ok_or(Error::Request("Truncated Xet chunk"))?;
            if compute_data_hash(part).hex() != key.0 {
                return Err(Error::Request("Xet chunk hash mismatch"));
            }
            Self::write(file, &self.offsets[key], part)?;
            count += 1;
            bytes = rest;
        }
        // An interrupted or invalid batch cannot advance the resume cursor.
        self.missing.drain(..count);
        Ok(())
    }
}

async fn stage(
    server: &Server,
    entry: &Repository,
    cancel: &CancellationToken,
    recipe: Recipe,
    mut plan: Plan,
) -> Result<LocalStage> {
    let directory = server.stage_upload(entry, recipe.size, cancel).await?;
    let path = directory.path().join("lfs");
    tokio::fs::File::create(&path).await?;
    if let Some(base) = recipe.base {
        if base.size > recipe.size * 2 {
            return Err(Error::TooLarge);
        }
        let base = pointer(&base.oid, base.size, &entry.store)?;
        // Only read one known object through this repository's own store.
        // An expired base just leaves the full recipe missing.
        let store = LfsObjectStore::new(entry.store.clone(), &entry.config.prefix);
        let mut stream = match store.get_stream(&base.oid, base.size, None).await {
            Ok((_, _, stream)) => stream,
            Err(LfsError::ObjectMissing { .. }) => return Ok(LocalStage { directory, plan }),
            Err(e) => return Err(e.into()),
        };
        let runtime = tokio::runtime::Handle::current();
        let cancel = cancel.clone();
        return tokio::task::spawn_blocking(move || {
            let mut file = std::fs::OpenOptions::new().write(true).open(path)?;
            let mut gear = GearChunker::new();
            let mut reuse = |chunk: crab_xet::chunker::Chunk| -> Result<()> {
                if let Some(offsets) = plan
                    .offsets
                    .remove(&(chunk.hash.hex(), chunk.data.len() as u32))
                {
                    Plan::write(&mut file, &offsets, &chunk.data)?;
                }
                Ok(())
            };
            loop {
                let next = runtime.block_on(async {
                    tokio::select! {
                        ()=cancel.cancelled()=>Err(Error::Cancelled),
                        item=stream.next()=>Ok(item),
                    }
                })?;
                let Some(part) = next else { break };
                for chunk in gear.feed_bytes(&part?) {
                    reuse(chunk)?;
                }
            }
            if let Some(chunk) = gear.finalize() {
                reuse(chunk)?;
            }
            plan.missing
                .retain(|index| plan.offsets.contains_key(&plan.chunks[*index]));
            Ok(LocalStage { directory, plan })
        })
        .await?;
    }
    Ok(LocalStage { directory, plan })
}

async fn authorize(
    server: &Server,
    principal: &Principal,
    owner: &str,
    name: &str,
) -> Result<(Arc<Repository>, (Uuid, u64))> {
    let entry = repository(server, principal, owner, name, true)?;
    let grant = principal
        .personal_token()
        .ok_or(Error::Forbidden)?
        .grant_identity();
    ensure_active(server, principal, &entry).await?;
    Ok((entry, grant))
}

async fn body(request: Request, limit: usize) -> Result<axum::body::Bytes> {
    tokio::time::timeout(
        Duration::from_secs(60),
        axum::body::to_bytes(request.into_body(), limit),
    )
    .await
    .map_err(|_| Error::Cancelled)?
    .map_err(|_| Error::TooLarge)
}

fn response(id: Uuid, plan: &Plan) -> Response {
    Json(json!({"session":id,"missing":plan.missing})).into_response()
}

pub(crate) async fn begin(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response> {
    let (entry, grant) = authorize(&server, &principal, &owner, &name).await?;
    let cancel = server.cancellation.child_token();
    let _guard = cancel.clone().drop_guard();
    let _permit = server.acquire_transfer(&cancel).await?;
    let mut recipe: Recipe = serde_json::from_slice(&body(request, 12 << 20).await?)
        .map_err(|_| Error::Request("Invalid Xet recipe"))?;
    if recipe.repository != entry.id {
        return Err(Error::NotFound);
    }
    let pointer = pointer(&recipe.oid, recipe.size, &entry.store)?;
    let sessions = &server.xet_uploads.0;
    if let Some(id) = recipe.resume
        && let Some(session) = sessions.lock().await.get(&id).cloned()
    {
        if session.repository != entry.id || session.grant != grant || session.pointer != pointer {
            return Err(Error::NotFound);
        }
        let stage = session.stage.try_lock().map_err(|_| Error::Busy)?;
        let Some(Stage::Local(stage)) = stage.as_ref() else {
            return Err(Error::NotFound);
        };
        if stage.plan.chunks != recipe.chunks {
            return Err(Error::Request("Xet recipe changed"));
        }
        return Ok(response(id, &stage.plan));
    }
    let check_capacity = |map: &HashMap<Uuid, Arc<Session>>| -> Result<()> {
        if map.len() >= 16 || map.values().filter(|s| s.grant == grant).count() >= 4 {
            return Err(Error::Busy);
        }
        Ok(())
    };
    check_capacity(&*sessions.lock().await)?;
    let id = Uuid::now_v7();
    let plan = Plan::new(std::mem::take(&mut recipe.chunks), recipe.size)?;
    // A direct whole-object PUT must not undo local or base-chunk reuse.
    let (stage, result) = if recipe.direct
        && recipe.base.is_none()
        && recipe.size >= direct::MIN_SIZE
        && plan.missing.len() == plan.chunks.len()
        && let Some(transfers) = super::Transfers::for_repository(&server, &entry, &principal)
    {
        let (incoming, action) =
            direct::Incoming::begin(transfers, &server, &entry, &pointer, id).await?;
        let result = (
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"session":id,"upload":action})),
        )
            .into_response();
        (Stage::Direct(incoming), result)
    } else {
        let stage = tokio::time::timeout(BUDGET, stage(&server, &entry, &cancel, recipe, plan))
            .await
            .map_err(|_| Error::Cancelled)??;
        let result = response(id, &stage.plan);
        (Stage::Local(stage), result)
    };
    let finished = server.cancellation.child_token();
    {
        let mut map = sessions.lock().await;
        check_capacity(&map)?;
        map.insert(
            id,
            Arc::new(Session {
                repository: entry.id,
                grant,
                pointer,
                stage: Mutex::new(Some(stage)),
                finished: finished.clone(),
            }),
        );
    }
    let sessions = Arc::clone(sessions);
    server.receives.spawn(async move {
        tokio::select! {
            ()=finished.cancelled()=>{},
            ()=tokio::time::sleep(BUDGET)=>{},
        }
        sessions.lock().await.remove(&id);
    });
    Ok(result)
}

async fn lookup(
    server: &Server,
    principal: &Principal,
    owner: &str,
    name: &str,
    id: Uuid,
) -> Result<(Arc<Repository>, Arc<Session>)> {
    let (entry, grant) = authorize(server, principal, owner, name).await?;
    let session = server
        .xet_uploads
        .0
        .lock()
        .await
        .get(&id)
        .filter(|s| s.repository == entry.id && s.grant == grant)
        .cloned()
        .ok_or(Error::NotFound)?;
    Ok((entry, session))
}

#[derive(Deserialize)]
pub(crate) struct BatchPosition {
    first: usize,
}

pub(crate) async fn append(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
    Query(position): Query<BatchPosition>,
    request: Request,
) -> Result<StatusCode> {
    let (_, session) = lookup(&server, &principal, &owner, &name, id).await?;
    let permit = server.acquire_transfer(&server.cancellation).await?;
    let bytes = body(request, MAX_BATCH).await?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let mut stage = session.stage.try_lock().map_err(|_| Error::Busy)?;
        let Some(Stage::Local(stage)) = stage.as_mut() else {
            return Err(Error::NotFound);
        };
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(stage.directory.path().join("lfs"))?;
        stage.plan.append(&mut file, position.first, &bytes)?;
        Ok(StatusCode::OK)
    })
    .await?
}

pub(crate) async fn complete(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
) -> Result<Response> {
    let (entry, session) = lookup(&server, &principal, &owner, &name, id).await?;
    let stage = {
        let mut guard = session.stage.try_lock().map_err(|_| Error::Busy)?;
        let stage = guard.as_ref().ok_or(Error::NotFound)?;
        if let Stage::Local(local) = stage
            && !local.plan.missing.is_empty()
        {
            return Err(Error::Request("Xet chunks missing"));
        }
        guard.take().ok_or(Error::NotFound)?
    };
    server.xet_uploads.0.lock().await.remove(&id);
    publish_upload(
        &server,
        principal,
        entry,
        session.pointer.clone(),
        Upload::Prepared(match stage {
            Stage::Local(local) => Payload::Local(local.directory),
            Stage::Direct(incoming) => Payload::Direct(incoming),
        }),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(data: &[u8]) -> Chunk {
        (compute_data_hash(data).hex(), data.len() as u32)
    }

    #[test]
    fn repeated_chunks_fill_each_position_once() {
        let mut file = tempfile::tempfile().unwrap();
        let mut plan = Plan::new(vec![key(b"one"), key(b"two"), key(b"one")], 9).unwrap();
        assert_eq!(plan.missing, [0, 1]);
        plan.append(&mut file, 0, b"onetwo").unwrap();
        file.rewind().unwrap();
        assert_eq!(std::io::read_to_string(file).unwrap(), "onetwoone");
    }

    #[test]
    fn malformed_batch_preserves_verified_cursor() {
        let mut file = tempfile::tempfile().unwrap();
        let mut plan = Plan::new(vec![key(b"a"), key(b"b"), key(b"cd")], 4).unwrap();
        plan.append(&mut file, 0, b"a").unwrap();
        for bad in [b"bc".as_slice(), b"bce", b"bcde", b""] {
            assert!(plan.append(&mut file, 1, bad).is_err());
            assert_eq!(plan.missing, [1, 2]);
        }
        assert!(plan.append(&mut file, 0, b"abcd").is_err());
        plan.append(&mut file, 1, b"bcd").unwrap();
        assert!(plan.missing.is_empty());
    }
}
