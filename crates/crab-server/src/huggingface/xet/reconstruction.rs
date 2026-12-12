use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ops::Range,
    sync::Arc,
    time::Duration,
};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Extension, Path, Query, RawQuery, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use crab_metadata::capsule_protocol::{MAX_CATALOG_BYTES, PointerCatalog, PointerCatalogLookup};
use crab_read::capsule_protocol::CapsuleRepositoryView;
use crab_storage::Store;
use crab_xet::{
    hash::MerkleHash,
    shard::FileDataSequenceEntry,
    xorb::{format::ChunkMeta, frames},
};
use futures_util::{Stream, StreamExt as _, stream};
use object_store::path::Path as ObjectPath;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Grant, Hub, HubError, Scope, authorize, file_hash, mac, now, repository, signing_key};
use crate::{
    api::{artifact_content::Capture, read_admission},
    repository::Repository,
    server::http::owner::Admission,
};

/// Keeps signed URLs and multipart Range headers below common proxy limits.
const RANGES_PER_FETCH: usize = 64;

pub(super) fn routes() -> Router<Hub> {
    Router::new()
        .route(
            "/xet/{repository}/v1/reconstructions",
            get(legacy_batch).post(batch),
        )
        .route(
            "/xet/{repository}/v1/reconstructions/{file}",
            get(reconstruction).layer(Extension(ReconstructionVersion::V1)),
        )
        .route(
            "/xet/{repository}/v2/reconstructions/{file}",
            get(reconstruction).layer(Extension(ReconstructionVersion::V2)),
        )
        .route(
            "/xet/{repository}/v2/chunks/{xorb}/{ranges}",
            get(multirange_chunks),
        )
        .route("/xet/{repository}/chunks/{xorb}/{first}/{end}", get(chunks))
}

#[derive(Serialize)]
struct ChunkRange {
    start: u32,
    end: u32,
}

#[derive(Serialize)]
struct Term {
    hash: String,
    unpacked_length: u32,
    range: ChunkRange,
}

#[derive(Clone, Copy, Serialize)]
struct ByteRange {
    start: u64,
    /// Inclusive, as Xet `url_range` values are.
    end: u64,
}

#[derive(Serialize)]
struct Fetch {
    range: ChunkRange,
    url: String,
    url_range: ByteRange,
}

#[derive(Serialize)]
struct RangeDescriptor {
    chunks: ChunkRange,
    bytes: ByteRange,
}

#[derive(Serialize)]
struct MultirangeFetch {
    url: String,
    ranges: Vec<RangeDescriptor>,
}

#[derive(Clone, Copy)]
enum ReconstructionVersion {
    V1,
    V2,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Fetches {
    V1 {
        fetch_info: BTreeMap<String, Vec<Fetch>>,
    },
    V2 {
        xorbs: BTreeMap<String, Vec<MultirangeFetch>>,
    },
}

#[derive(Serialize)]
struct Reconstruction {
    offset_into_first_range: u64,
    terms: Vec<Term>,
    #[serde(flatten)]
    fetches: Fetches,
}

/// One planned term: its xorb, chunk range, and unpacked bytes.
type PlannedTerm = (MerkleHash, u32, u32, u32);

/// The terms that cover `range` of a file whose segments are `segments`,
/// as Xet's reference server computes them: each segment that overlaps the
/// range contributes the chunks that overlap it, and the first term's
/// leading bytes are skipped with `offset_into_first_range`.
fn plan(
    segments: &[FileDataSequenceEntry],
    chunks: &HashMap<MerkleHash, Arc<[ChunkMeta]>>,
    range: &Range<u64>,
) -> Result<(u64, Vec<PlannedTerm>), HubError> {
    let corrupt = || HubError::internal("A file's recipe does not match its xorbs");
    let mut terms = Vec::new();
    let mut offset = 0;
    let mut position = 0_u64;
    for segment in segments {
        let length = u64::from(segment.unpacked_segment_bytes);
        let (start, end) = (position, position + length);
        position = end;
        if end <= range.start {
            continue;
        }
        if start >= range.end {
            break;
        }
        let metas = chunks.get(&segment.xorb_hash).ok_or_else(corrupt)?;
        let metas = metas
            .get(segment.chunk_index_start as usize..segment.chunk_index_end as usize)
            .filter(|metas| !metas.is_empty())
            .ok_or_else(corrupt)?;
        let lengths: Vec<u64> = metas
            .iter()
            .map(|meta| u64::from(meta.uncompressed_len))
            .collect();
        if lengths.iter().sum::<u64>() != length {
            return Err(corrupt());
        }
        let (mut first, mut last) = (0, lengths.len());
        let (mut head, mut tail) = (start, end);
        while first + 1 < last && head + lengths[first] <= range.start {
            head += lengths[first];
            first += 1;
        }
        while last > first + 1 && tail - lengths[last - 1] >= range.end {
            tail -= lengths[last - 1];
            last -= 1;
        }
        if terms.is_empty() {
            offset = range.start.saturating_sub(head);
        }
        let unpacked = u32::try_from(tail - head).map_err(|_| corrupt())?;
        // The indices lie inside the segment's u32 chunk range.
        let first = segment.chunk_index_start + first as u32;
        let last = segment.chunk_index_start + last as u32;
        terms.push((segment.xorb_hash, first, last, unpacked));
    }
    Ok((offset, terms))
}

/// Merges each xorb's chunk ranges where they touch or overlap.
fn merged<'a>(
    terms: impl IntoIterator<Item = &'a PlannedTerm>,
) -> HashMap<MerkleHash, Vec<(u32, u32)>> {
    let mut ranges: HashMap<MerkleHash, Vec<(u32, u32)>> = HashMap::new();
    for (xorb, first, last, _) in terms {
        ranges.entry(*xorb).or_default().push((*first, *last));
    }
    for list in ranges.values_mut() {
        list.sort_unstable();
        let mut merged: Vec<(u32, u32)> = Vec::with_capacity(list.len());
        for &(first, last) in list.iter() {
            match merged.last_mut() {
                Some(current) if first <= current.1 => current.1 = current.1.max(last),
                _ => merged.push((first, last)),
            }
        }
        *list = merged;
    }
    ranges
}

/// Offsets in the Xet frame stream, including its end.
fn frame_offsets(metas: &[ChunkMeta]) -> Vec<u64> {
    std::iter::once(0)
        .chain(metas.iter().scan(0, |offset, meta| {
            *offset += 8 + u64::from(meta.compressed_len);
            Some(*offset)
        }))
        .collect()
}

fn frame_range(offsets: &[u64], first: u32, end: u32) -> ByteRange {
    ByteRange {
        start: offsets[first as usize],
        end: offsets[end as usize] - 1,
    }
}

fn chunk_mac(
    key: &[u8; 32],
    repository: Uuid,
    xorb: &str,
    first: u32,
    end: u32,
    grant: Grant,
) -> blake3::Hash {
    mac(
        key,
        &[
            b"cas chunks v2",
            repository.as_bytes(),
            xorb.as_bytes(),
            &first.to_le_bytes(),
            &end.to_le_bytes(),
            grant.credential.as_bytes(),
            &grant.expires.to_le_bytes(),
        ],
    )
}

fn multirange_mac(
    key: &[u8; 32],
    repository: Uuid,
    xorb: &str,
    ranges: &str,
    grant: Grant,
) -> blake3::Hash {
    mac(
        key,
        &[
            b"cas multirange",
            repository.as_bytes(),
            xorb.as_bytes(),
            ranges.as_bytes(),
            grant.credential.as_bytes(),
            &grant.expires.to_le_bytes(),
        ],
    )
}

struct FetchSigner<'a> {
    key: &'a [u8; 32],
    base: &'a str,
    repository: Uuid,
    grant: Grant,
}

impl FetchSigner<'_> {
    fn plan<'a>(
        &self,
        version: ReconstructionVersion,
        terms: impl IntoIterator<Item = &'a PlannedTerm>,
        chunks: &HashMap<MerkleHash, Arc<[ChunkMeta]>>,
    ) -> Fetches {
        let Self {
            key,
            base,
            repository,
            grant,
        } = *self;
        let expires = grant.expires;
        let credential = grant.credential.simple();
        let ranges = merged(terms);
        match version {
            ReconstructionVersion::V1 => Fetches::V1 {
                fetch_info: ranges.into_iter().map(|(xorb, ranges)| {
                    let offsets = frame_offsets(&chunks[&xorb]);
                    let name = xorb.hex();
                    let fetches = ranges.into_iter().map(|(first, end)| {
                        let signature = chunk_mac(key, repository, &name, first, end, grant).to_hex();
                        Fetch {
                            range: ChunkRange { start: first, end },
                            url: format!(
                                "{base}/xet/{repository}/chunks/{name}/{first}/{end}?expires={expires}&credential={credential}&signature={signature}"
                            ),
                            url_range: frame_range(&offsets, first, end),
                        }
                    }).collect();
                    (name, fetches)
                }).collect(),
            },
            ReconstructionVersion::V2 => Fetches::V2 {
                xorbs: ranges.into_iter().map(|(xorb, ranges)| {
                    let offsets = frame_offsets(&chunks[&xorb]);
                    let name = xorb.hex();
                    let fetches = ranges.chunks(RANGES_PER_FETCH).map(|group| {
                        let signed = group.iter().map(|(first, end)| format!("{first}-{end}"))
                            .collect::<Vec<_>>().join(",");
                        let signature = multirange_mac(key, repository, &name, &signed, grant).to_hex();
                        let ranges = group.iter().map(|&(first, end)| RangeDescriptor {
                            chunks: ChunkRange { start: first, end },
                            bytes: frame_range(&offsets, first, end),
                        }).collect();
                        MultirangeFetch {
                            url: format!(
                                "{base}/xet/{repository}/v2/chunks/{name}/{signed}?expires={expires}&credential={credential}&signature={signature}"
                            ),
                            ranges,
                        }
                    }).collect();
                    (name, fetches)
                }).collect(),
            },
        }
    }
}

struct ReconstructionCatalog {
    capture: Capture,
    view: CapsuleRepositoryView,
    lookup: PointerCatalogLookup,
    entries: PointerCatalog,
}

impl ReconstructionCatalog {
    async fn capture(
        hub: &Hub,
        repository: &Repository,
        files: &[String],
    ) -> Result<Self, HubError> {
        let capture = Capture::observe(&hub.server, &repository.layout)
            .await
            .map_err(HubError::content)?;
        let view = repository
            .open_git_view()
            .await
            .map_err(HubError::service)?;
        let lookup = view
            .pointer_catalog_lookup(&repository.layout, MAX_CATALOG_BYTES)
            .map_err(HubError::content)?;
        let entries = lookup
            .files(repository.layout.store(), files)
            .await
            .map_err(HubError::content)?;
        Ok(Self {
            capture,
            view,
            lookup,
            entries,
        })
    }

    async fn hold(self, hub: &Hub, repository: &Repository, expires: u64) -> Result<(), HubError> {
        // Signed URLs remain usable after the reconstruction response finishes.
        let retained = self
            .capture
            .retain(&repository.layout, &self.view, &self.lookup)
            .await
            .map_err(HubError::content)?;
        let shutdown = hub.server.cancellation.clone();
        let remaining = Duration::from_secs(expires.saturating_sub(now()));
        tokio::spawn(async move {
            let _retained = retained;
            tokio::select! {
                () = shutdown.cancelled() => {}
                () = tokio::time::sleep(remaining) => {}
            }
        });
        Ok(())
    }

    async fn terms(
        &self,
        hub: &Hub,
        repository: &Repository,
        file: MerkleHash,
        range: Range<u64>,
        chunks: &mut HashMap<MerkleHash, Arc<[ChunkMeta]>>,
    ) -> Result<(u64, Vec<PlannedTerm>), HubError> {
        if range.is_empty() {
            return Ok((0, Vec::new()));
        }
        let missing =
            || HubError::internal("A published file's content is missing from its catalog");
        let entry = self.entries.files().get(&file.hex()).ok_or_else(missing)?;
        let shard_key = entry.shard_hash();
        let shard_size = self
            .entries
            .shards()
            .get(shard_key)
            .map(|shard| shard.encoded_size())
            .ok_or_else(missing)?;
        let store = repository.layout.store();
        let shard = hub
            .cas
            .shard(
                store,
                &file_hash(shard_key)?,
                shard_size,
                &repository.layout.shard_path(shard_key),
            )
            .await?;
        let info = shard
            .get_file_info(&file)
            .map_err(HubError::corrupt)?
            .ok_or_else(missing)?;
        if info.file_size() != entry.size() {
            return Err(missing());
        }
        let mut position = 0_u64;
        for segment in &info.segments {
            let start = position;
            position = position
                .checked_add(u64::from(segment.unpacked_segment_bytes))
                .ok_or_else(missing)?;
            if position <= range.start {
                continue;
            }
            if start >= range.end {
                break;
            }
            if chunks.contains_key(&segment.xorb_hash) {
                continue;
            }
            let xorb = segment.xorb_hash.hex();
            let encoded = self
                .entries
                .xorbs()
                .get(&xorb)
                .map(|entry| entry.encoded_size())
                .ok_or_else(missing)?;
            let metas = hub
                .cas
                .chunks(
                    store,
                    &segment.xorb_hash,
                    Some(encoded),
                    &repository.layout.xorb_path(&xorb),
                )
                .await?;
            chunks.insert(segment.xorb_hash, metas);
        }
        plan(&info.segments, chunks, &range)
    }
}

impl From<PlannedTerm> for Term {
    fn from((xorb, start, end, unpacked_length): PlannedTerm) -> Self {
        Self {
            hash: xorb.hex(),
            unpacked_length,
            range: ChunkRange { start, end },
        }
    }
}

/// The terms and signed URLs for a complete file or requested range.
async fn reconstruction(
    State(hub): State<Hub>,
    Path((id, file)): Path<(Uuid, String)>,
    Extension(version): Extension<ReconstructionVersion>,
    headers: HeaderMap,
    owner: Option<Extension<Arc<Admission>>>,
) -> Result<Response, HubError> {
    let (repository, grant) =
        authorize(&hub, &headers, id, owner.map(|value| value.0), Scope::Read).await?;
    let _admission =
        read_admission::acquire_metadata(&hub.server).map_err(|_| HubError::unavailable())?;
    let file = file_hash(&file)?;
    let key = file.hex();
    let catalog =
        ReconstructionCatalog::capture(&hub, &repository, std::slice::from_ref(&key)).await?;
    let size = catalog
        .entries
        .files()
        .get(&key)
        .ok_or_else(HubError::entry_not_found)?
        .size();
    let range = match crate::git::lfs::requested_range(&headers, size, "") {
        Ok(range) => range.unwrap_or(0..size),
        Err(_) => {
            return Ok((
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{size}"))],
            )
                .into_response());
        }
    };
    let mut chunks = HashMap::new();
    let (offset, terms) = catalog
        .terms(&hub, &repository, file, range, &mut chunks)
        .await?;
    let signer = FetchSigner {
        key: signing_key(&hub)?,
        base: &hub.base(&headers),
        repository: id,
        grant,
    };
    let fetches = signer.plan(version, &terms, &chunks);
    if !terms.is_empty() {
        catalog.hold(&hub, &repository, grant.expires).await?;
    }
    Ok(Json(Reconstruction {
        offset_into_first_range: offset,
        terms: terms.into_iter().map(Term::from).collect(),
        fetches,
    })
    .into_response())
}

#[derive(Deserialize)]
struct BatchKey {
    prefix: String,
    hash: String,
}

#[derive(Serialize)]
struct BatchReconstruction {
    files: BTreeMap<String, Vec<Term>>,
    #[serde(flatten)]
    fetches: Fetches,
}

async fn batch(
    State(hub): State<Hub>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    owner: Option<Extension<Arc<Admission>>>,
    body: Result<Json<Vec<BatchKey>>, JsonRejection>,
) -> Result<Json<BatchReconstruction>, HubError> {
    let (repository, grant) =
        authorize(&hub, &headers, id, owner.map(|value| value.0), Scope::Read).await?;
    let Json(keys) =
        body.map_err(|_| HubError::bad_request("The reconstruction batch is invalid"))?;
    if keys.iter().any(|key| key.prefix != "default") {
        return Err(HubError::bad_request(
            "The reconstruction key prefix is invalid",
        ));
    }
    let files = keys.into_iter().map(|key| key.hash).collect();
    batch_response(&hub, &repository, grant, &headers, files, true).await
}

async fn legacy_batch(
    State(hub): State<Hub>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    owner: Option<Extension<Arc<Admission>>>,
    RawQuery(query): RawQuery,
) -> Result<Json<BatchReconstruction>, HubError> {
    let (repository, grant) =
        authorize(&hub, &headers, id, owner.map(|value| value.0), Scope::Read).await?;
    let query = query.as_deref().unwrap_or_default();
    // Released Xet clients send repeated file_id parameters and accept a
    // result containing only the files present in the repository.
    let files = url::form_urlencoded::parse(query.as_bytes())
        .filter(|(key, _)| key == "file_id")
        .map(|(_, value)| value.into_owned())
        .collect::<Vec<_>>();
    batch_response(&hub, &repository, grant, &headers, files, false).await
}

async fn batch_response(
    hub: &Hub,
    repository: &Repository,
    grant: Grant,
    headers: &HeaderMap,
    files: Vec<String>,
    require_all: bool,
) -> Result<Json<BatchReconstruction>, HubError> {
    let mut requested = BTreeSet::new();
    for file in files {
        requested.insert(file_hash(&file)?.hex());
        if requested.len() > crate::git::receive::MAX_POINTER_DEPENDENCIES {
            return Err(HubError::bad_request(
                "Too many files in the reconstruction batch",
            ));
        }
    }
    if requested.is_empty() {
        return Err(HubError::bad_request("The reconstruction batch is empty"));
    }
    let _admission =
        read_admission::acquire_metadata(&hub.server).map_err(|_| HubError::unavailable())?;
    let requested: Vec<_> = requested.into_iter().collect();
    let catalog = ReconstructionCatalog::capture(hub, repository, &requested).await?;
    if require_all && catalog.entries.files().len() != requested.len() {
        return Err(HubError::entry_not_found());
    }
    let mut chunks = HashMap::new();
    let mut plans = BTreeMap::new();
    let mut term_count = 0;
    for (file, entry) in catalog.entries.files() {
        let (_, terms) = catalog
            .terms(
                hub,
                repository,
                file_hash(file)?,
                0..entry.size(),
                &mut chunks,
            )
            .await?;
        term_count += terms.len();
        if term_count > crab_xet::shard_parse::MAX_SHARD_CHUNK_ENTRIES {
            return Err(HubError::bad_request(
                "The reconstruction batch contains too many terms",
            ));
        }
        plans.insert(file.clone(), terms);
    }
    let signer = FetchSigner {
        key: signing_key(hub)?,
        base: &hub.base(headers),
        repository: repository.id,
        grant,
    };
    let fetches = signer.plan(ReconstructionVersion::V1, plans.values().flatten(), &chunks);
    if term_count != 0 {
        catalog.hold(hub, repository, grant.expires).await?;
    }
    let files = plans
        .into_iter()
        .map(|(name, terms)| (name, terms.into_iter().map(Term::from).collect()))
        .collect();
    Ok(Json(BatchReconstruction { files, fetches }))
}

#[derive(Deserialize)]
struct Signed {
    expires: u64,
    credential: String,
    signature: String,
}

fn invalid_chunk_url() -> HubError {
    // Xet clients request a new reconstruction on 403.
    HubError::new(StatusCode::FORBIDDEN, "The chunk URL is invalid or expired")
}

impl Signed {
    fn grant(&self) -> Result<Grant, HubError> {
        if self.expires <= now() {
            return Err(invalid_chunk_url());
        }
        Ok(Grant {
            credential: Uuid::try_parse(&self.credential).map_err(|_| invalid_chunk_url())?,
            expires: self.expires,
        })
    }

    fn verify(&self, expected: blake3::Hash) -> Result<(), HubError> {
        let given = blake3::Hash::from_hex(&self.signature).map_err(|_| invalid_chunk_url())?;
        if given != expected {
            return Err(invalid_chunk_url());
        }
        Ok(())
    }
}

/// Serves chunks `first..end` of a published xorb as Xet frames, for the
/// signed URL a reconstruction issued.
async fn chunks(
    State(hub): State<Hub>,
    Path((id, xorb, first, end)): Path<(Uuid, String, u32, u32)>,
    Query(signed): Query<Signed>,
    owner: Option<Extension<Arc<Admission>>>,
) -> Result<Response, HubError> {
    let grant = signed.grant()?;
    let key = signing_key(&hub)?;
    signed.verify(chunk_mac(key, id, &xorb, first, end, grant))?;
    let admission =
        read_admission::acquire_bulk(&hub.server).map_err(|_| HubError::unavailable())?;
    let repository = repository(&hub, id)?;
    grant
        .admit(
            &hub,
            &repository,
            owner.map(|value| value.0),
            invalid_chunk_url,
        )
        .await?;
    let hash = file_hash(&xorb)?;
    let path = repository.layout.xorb_path(&xorb);
    let store = repository.layout.store();
    let metas = hub.cas.chunks(store, &hash, None, &path).await?;
    let range = first as usize..end as usize;
    let selected = metas
        .get(range.clone())
        .filter(|selected| !selected.is_empty())
        .ok_or_else(invalid_chunk_url)?;
    let length = selected
        .iter()
        .map(|meta| 8 + u64::from(meta.compressed_len))
        .sum::<u64>();
    let response = (
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (header::CONTENT_LENGTH, length.to_string()),
        ],
        Body::from_stream(chunk_frames(store.clone(), path, metas, range)),
    )
        .into_response();
    Ok(read_admission::retain(response, admission))
}

async fn multirange_chunks(
    State(hub): State<Hub>,
    Path((id, xorb, ranges)): Path<(Uuid, String, String)>,
    Query(signed): Query<Signed>,
    headers: HeaderMap,
    owner: Option<Extension<Arc<Admission>>>,
) -> Result<Response, HubError> {
    let grant = signed.grant()?;
    let key = signing_key(&hub)?;
    signed.verify(multirange_mac(key, id, &xorb, &ranges, grant))?;
    let admission =
        read_admission::acquire_bulk(&hub.server).map_err(|_| HubError::unavailable())?;
    let repository = repository(&hub, id)?;
    grant
        .admit(
            &hub,
            &repository,
            owner.map(|value| value.0),
            invalid_chunk_url,
        )
        .await?;
    let hash = file_hash(&xorb)?;
    let path = repository.layout.xorb_path(&xorb);
    let store = repository.layout.store();
    let metas = hub.cas.chunks(store, &hash, None, &path).await?;
    let offsets = frame_offsets(&metas);
    let total = offsets[metas.len()];
    let ranges = ranges
        .split(',')
        .map(|entry| {
            let (first, end) = entry.split_once('-')?;
            let first: u32 = first.parse().ok()?;
            let end: u32 = end.parse().ok()?;
            if first >= end || end as usize > metas.len() {
                return None;
            }
            Some((
                first as usize..end as usize,
                frame_range(&offsets, first, end),
            ))
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(invalid_chunk_url)?;
    let selected = requested_frames(&headers, ranges).ok_or_else(invalid_chunk_url)?;
    let response = multirange_response(store.clone(), path, metas, selected, total);
    Ok(read_admission::retain(response, admission))
}

fn multirange_response(
    store: Store,
    path: ObjectPath,
    metas: Arc<[ChunkMeta]>,
    selected: Vec<(Range<usize>, ByteRange)>,
    total: u64,
) -> Response {
    let location = move |range: ByteRange| format!("bytes {}-{}/{total}", range.start, range.end);
    if let [(chunks, bytes)] = selected.as_slice() {
        (
            StatusCode::PARTIAL_CONTENT,
            [
                (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
                (
                    header::CONTENT_LENGTH,
                    (bytes.end - bytes.start + 1).to_string(),
                ),
                (header::CONTENT_RANGE, location(*bytes)),
            ],
            Body::from_stream(chunk_frames(store, path, metas, chunks.clone())),
        )
            .into_response()
    } else {
        let boundary = Uuid::now_v7().simple().to_string();
        let content_type = format!("multipart/byteranges; boundary={boundary}");
        let closing = Bytes::from(format!("--{boundary}--\r\n"));
        let parts = stream::iter(selected).flat_map(move |(chunks, bytes)| {
            let content_range = location(bytes);
            let opening = format!(
                "--{boundary}\r\nContent-Type: application/octet-stream\r\nContent-Range: {content_range}\r\n\r\n"
            );
            stream::iter([Ok(Bytes::from(opening))])
                .chain(chunk_frames(store.clone(), path.clone(), Arc::clone(&metas), chunks))
                .chain(stream::iter([Ok(Bytes::from_static(b"\r\n"))]))
        });
        (
            StatusCode::PARTIAL_CONTENT,
            [(header::CONTENT_TYPE, content_type)],
            Body::from_stream(parts.chain(stream::iter([Ok(closing)]))),
        )
            .into_response()
    }
}

fn requested_frames(
    headers: &HeaderMap,
    ranges: Vec<(Range<usize>, ByteRange)>,
) -> Option<Vec<(Range<usize>, ByteRange)>> {
    // Stock clients either request the entire signed group or issue a
    // separate request for an individual advertised range.
    let request = headers
        .get(header::RANGE)?
        .to_str()
        .ok()?
        .strip_prefix("bytes=")?;
    let entire = ranges
        .iter()
        .map(|(_, bytes)| format!("{}-{}", bytes.start, bytes.end))
        .collect::<Vec<_>>()
        .join(",");
    if request == entire {
        Some(ranges)
    } else {
        ranges
            .into_iter()
            .find(|(_, bytes)| request == format!("{}-{}", bytes.start, bytes.end))
            .map(|range| vec![range])
    }
}

fn chunk_frames(
    store: Store,
    path: ObjectPath,
    metas: Arc<[ChunkMeta]>,
    range: Range<usize>,
) -> impl Stream<Item = Result<Bytes, std::io::Error>> {
    stream::try_unfold(
        (store, path, metas, range.start, range.end),
        |(store, path, metas, start, end)| async move {
            if start == end {
                return Ok(None);
            }
            // Keep the active range bounded even when the signed URL names a
            // whole xorb. The response owns its bulk admission until EOF/drop.
            const FRAME_BATCH_BYTES: u64 = 8 * 1024 * 1024;
            let head = &metas[start];
            let offset = u64::from(head.offset);
            let next = (start + 1..end)
                .find(|&index| {
                    let chunk = &metas[index];
                    u64::from(chunk.offset) + u64::from(chunk.compressed_len) - offset
                        > FRAME_BATCH_BYTES
                })
                .unwrap_or(end);
            let last = &metas[next - 1];
            let payload = store
                .range_get(
                    &path,
                    offset..u64::from(last.offset) + u64::from(last.compressed_len),
                )
                .await
                .map_err(|error| {
                    HubError::storage(error);
                    std::io::Error::other("reading a Xet frame range failed")
                })?;
            let chunks = Arc::clone(&metas);
            let framed =
                tokio::task::spawn_blocking(move || frames::frames(&chunks[start..next], &payload))
                    .await
                    .map_err(std::io::Error::other)?
                    .map_err(|error| {
                        HubError::corrupt(error);
                        std::io::Error::other("verifying a Xet frame range failed")
                    })?;
            Ok::<_, std::io::Error>(Some((Bytes::from(framed), (store, path, metas, next, end))))
        },
    )
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;
    use crab_xet::hash::compute_data_hash;

    use super::*;

    fn meta(uncompressed_len: u32) -> ChunkMeta {
        ChunkMeta {
            hash: MerkleHash::default(),
            offset: 0,
            compressed_len: uncompressed_len,
            uncompressed_len,
            scheme: crab_xet::xorb::format::CompressionScheme::None,
        }
    }

    fn segment(xorb: MerkleHash, start: u32, end: u32, bytes: u32) -> FileDataSequenceEntry {
        FileDataSequenceEntry::new(xorb, bytes, start, end)
    }

    #[test]
    fn a_range_keeps_only_the_chunks_it_overlaps() {
        let xorb = compute_data_hash(b"xorb");
        let chunks = HashMap::from([(xorb, Arc::from(vec![meta(10), meta(10), meta(10)]))]);
        let segments = [segment(xorb, 0, 3, 30)];
        let (offset, terms) = plan(&segments, &chunks, &(12..18)).unwrap();
        assert_eq!((offset, terms), (2, vec![(xorb, 1, 2, 10)]));
    }

    #[test]
    fn touching_chunk_ranges_merge_into_one_fetch() {
        let xorb = compute_data_hash(b"xorb");
        let merged = merged(&[(xorb, 0, 2, 0), (xorb, 2, 3, 0), (xorb, 5, 6, 0)]);
        assert_eq!(merged[&xorb], vec![(0, 3), (5, 6)]);
    }

    #[tokio::test]
    async fn v2_streams_disjoint_ranges_as_multipart_and_refuses_unspecified_bytes() {
        let store = Store::new(Arc::new(object_store::memory::InMemory::new()));
        let path = ObjectPath::from("xorb");
        let data = b"abc";
        store.put(&path, Bytes::from_static(data)).await.unwrap();
        let metas: Arc<[ChunkMeta]> = data
            .iter()
            .enumerate()
            .map(|(i, byte)| ChunkMeta {
                hash: compute_data_hash(&[*byte]),
                offset: i as u32,
                ..meta(1)
            })
            .collect::<Vec<_>>()
            .into();
        let offsets = frame_offsets(&metas);
        let advertised = || {
            vec![
                (0..1, frame_range(&offsets, 0, 1)),
                (2..3, frame_range(&offsets, 2, 3)),
            ]
        };
        let mut headers = HeaderMap::new();
        headers.insert(header::RANGE, HeaderValue::from_static("bytes=0-26"));
        assert!(requested_frames(&headers, advertised()).is_none());
        headers.insert(header::RANGE, HeaderValue::from_static("bytes=18-26"));
        let single = requested_frames(&headers, advertised()).unwrap();
        assert_eq!(single[0].0, 2..3);
        headers.insert(header::RANGE, HeaderValue::from_static("bytes=0-8,18-26"));
        let selected = requested_frames(&headers, advertised()).unwrap();
        let response = multirange_response(store, path, Arc::clone(&metas), selected, offsets[3]);
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        let boundary = response.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .strip_prefix("multipart/byteranges; boundary=")
            .unwrap()
            .to_owned();
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        let mut expected = Vec::new();
        for (i, byte) in [(0, b'a'), (2, b'c')] {
            let first = offsets[i];
            let last = offsets[i + 1] - 1;
            expected.extend(format!(
                "--{boundary}\r\nContent-Type: application/octet-stream\r\nContent-Range: bytes {first}-{last}/27\r\n\r\n"
            ).as_bytes());
            expected.extend(frames::frames(&metas[i..i + 1], &[byte]).unwrap());
            expected.extend(b"\r\n");
        }
        expected.extend(format!("--{boundary}--\r\n").as_bytes());
        assert_eq!(body.as_ref(), expected);
    }
}
