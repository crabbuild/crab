//! Upload-only Git LFS custom transfer adapter for Crab Server.
use super::{Error, Result, ServerLogin, client, git};
use base64::{Engine, engine::general_purpose::STANDARD};
use crab_xet::chunker::GearChunker;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use uuid::Uuid;

const MAX_BATCH: usize = 8 << 20;
const TRANSFER_TIMEOUT: Duration = Duration::from_mins(30);

#[derive(Deserialize)]
struct Upload {
    oid: String,
    size: u64,
    path: PathBuf,
    action: Action,
}

#[derive(Deserialize)]
struct Action {
    href: String,
}

#[derive(Deserialize)]
struct Session {
    session: Uuid,
    missing: Option<Vec<usize>>,
    upload: Option<Action>,
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    repository: Uuid,
    oid: String,
    size: u64,
    samples: Vec<Chunk>,
    uploaded: u64,
    batches: usize,
}

type Chunk = (String, u32);

fn recipe(upload: &Upload) -> Result<(Vec<Chunk>, [u8; 32])> {
    if !(1..=4_u64 << 30).contains(&upload.size) || upload.oid.len() != 64 {
        return Err(Error::Git("Invalid LFS object"));
    }
    let mut file = fs::File::open(&upload.path)?;
    if file.metadata()?.len() != upload.size {
        return Err(Error::Git("LFS object size changed"));
    }
    let mut buf = vec![0; 1024 * 1024];
    let mut digest = Sha256::new();
    let mut gear = GearChunker::new();
    let mut chunks = Vec::new();
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        digest.update(&buf[..n]);
        for chunk in gear.feed(&buf[..n]) {
            chunks.push((chunk.hash.hex(), chunk.data.len() as u32));
        }
    }
    if let Some(chunk) = gear.finalize() {
        chunks.push((chunk.hash.hex(), chunk.data.len() as u32));
    }
    let digest = digest.finalize().into();
    if crab_git::lfs_pointer::hex_encode(&digest) != upload.oid {
        return Err(Error::Git("LFS object SHA-256 changed"));
    }
    Ok((chunks, digest))
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::File::open(path) {
        Ok(file) => Ok(Some(serde_json::from_reader(file.take(16384))?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn save(path: &Path, value: &impl Serialize) -> Result<()> {
    let parent = path
        .parent()
        .ok_or(Error::Git("Invalid Xet receipt location"))?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut temp, value)?;
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn emit(event: Value) -> Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, &event)?;
    writeln!(out)?;
    out.flush()?;
    Ok(())
}

async fn send(request: reqwest::RequestBuilder, login: &ServerLogin) -> Result<reqwest::Response> {
    let response = request
        .basic_auth(&login.login, Some(&login.token))
        .timeout(TRANSFER_TIMEOUT)
        .send()
        .await?;
    if !response.status().is_success() {
        return Err(Error::Rejected(
            response.status().as_u16(),
            "Xet transfer refused",
        ));
    }
    Ok(response)
}

fn requested(chunks: &[Chunk], missing: &[usize]) -> Result<Vec<(u64, usize)>> {
    let mut offset = 0u64;
    let mut ranges = Vec::with_capacity(missing.len());
    for (i, (_, len)) in chunks.iter().enumerate() {
        if missing.get(ranges.len()) == Some(&i) {
            ranges.push((offset, *len as usize));
        }
        offset += u64::from(*len);
    }
    if ranges.len() != missing.len() {
        return Err(Error::Invalid("Invalid Xet chunk request"));
    }
    Ok(ranges)
}

async fn transfer(
    http: &reqwest::Client,
    login: &ServerLogin,
    lfs: &str,
    root: &Path,
    upload: &Upload,
) -> Result<()> {
    // The LFS action is untrusted. Never attach credentials to its URL.
    let prefix = format!(
        "{lfs}/objects/{}?size={}&repository=",
        upload.oid, upload.size
    );
    let repository = upload
        .action
        .href
        .strip_prefix(&prefix)
        .and_then(|id| Uuid::parse_str(id).ok())
        .ok_or(Error::Invalid("Unexpected Crab Server transfer action"))?;
    let (chunks, digest) = tokio::task::block_in_place(|| recipe(upload))?;
    let scope = blake3::hash(format!("{lfs}/{repository}/{}", login.generation).as_bytes());
    let dir = root.join(scope.to_hex().as_str());
    let pending = dir.join(&upload.oid);
    let last = dir.join("last.json");
    let (resume, previous) = tokio::task::block_in_place(|| -> Result<_> {
        Ok((read::<Uuid>(&pending)?, read::<Receipt>(&last)?))
    })?;
    let base = previous.filter(|r| {
        r.repository == repository
            && r.size <= upload.size.saturating_mul(2)
            && chunks.iter().any(|key| r.samples.contains(key))
    });
    let url = format!("{lfs}/crab-xet");
    let request = http.post(&url).json(&json!({
        "repository":repository,"oid":upload.oid,"size":upload.size,"chunks":chunks,
        "direct":true,"resume":resume,"base":base.map(|r|json!({"oid":r.oid,"size":r.size}))
    }));
    let mut response = send(request, login).await?;
    let mut bytes = Vec::new();
    while let Some(part) = response.chunk().await? {
        if bytes.len() + part.len() > 1024 * 1024 {
            return Err(Error::Invalid("Oversized Xet transfer response"));
        }
        bytes.extend_from_slice(&part);
    }
    let session: Session = serde_json::from_slice(&bytes)?;
    let endpoint = format!("{url}/{}", session.session);
    let (uploaded, batches) = match (session.missing, session.upload) {
        (None, Some(action)) => {
            // The storage capability is the only credential for this request.
            // Never follow redirects, log the URL or use the server auth helper.
            let url = reqwest::Url::parse(&action.href)
                .map_err(|_| Error::Invalid("Invalid storage transfer URL"))?;
            if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
                return Err(Error::Invalid("Expected HTTPS storage transfer URL"));
            }
            let file = tokio::fs::File::open(&upload.path).await?;
            let response = http
                .put(url)
                .header(reqwest::header::IF_NONE_MATCH, "*")
                .header(reqwest::header::CONTENT_LENGTH, upload.size)
                .header("x-amz-checksum-sha256", STANDARD.encode(digest))
                .body(reqwest::Body::wrap_stream(
                    tokio_util::io::ReaderStream::with_capacity(file.take(upload.size), 256 * 1024),
                ))
                .timeout(TRANSFER_TIMEOUT)
                .send()
                .await
                .map_err(reqwest::Error::without_url)?;
            if !response.status().is_success() {
                return Err(Error::Rejected(
                    response.status().as_u16(),
                    "Storage rejected staged upload",
                ));
            }
            emit(
                json!({"event":"progress","oid":upload.oid,"bytesSoFar":upload.size,"bytesSinceLast":upload.size}),
            )?;
            (upload.size, 1)
        }
        (Some(missing), None) => {
            let session = session.session;
            let ranges = requested(&chunks, &missing)?;
            tokio::task::block_in_place(|| save(&pending, &session))?;
            let mut file = tokio::fs::File::open(&upload.path).await?;
            let mut uploaded = 0u64;
            let mut batches = 0;
            let mut index = 0;
            while index < missing.len() {
                let first = missing[index];
                let mut data = Vec::with_capacity(MAX_BATCH);
                while let Some(&(offset, size)) = ranges.get(index) {
                    if data.len() + size > MAX_BATCH {
                        break;
                    }
                    file.seek(io::SeekFrom::Start(offset)).await?;
                    let start = data.len();
                    data.resize(start + size, 0);
                    file.read_exact(&mut data[start..]).await?;
                    index += 1;
                }
                let len = data.len() as u64;
                send(
                    http.put(format!("{endpoint}?first={first}")).body(data),
                    login,
                )
                .await?;
                batches += 1;
                uploaded += len;
                emit(
                    json!({"event":"progress","oid":upload.oid,"bytesSoFar":uploaded,"bytesSinceLast":len}),
                )?;
            }
            (uploaded, batches)
        }
        _ => return Err(Error::Invalid("Invalid Xet session")),
    };
    send(http.post(endpoint), login).await?;
    if uploaded < upload.size {
        emit(
            json!({"event":"progress","oid":upload.oid,"bytesSoFar":upload.size,"bytesSinceLast":upload.size-uploaded}),
        )?;
    }
    let samples = chunks
        .iter()
        .take(2)
        .chain(
            chunks
                .iter()
                .skip(2)
                .step_by(chunks.len().div_ceil(16).max(1)),
        )
        .cloned()
        .collect();
    let receipt = Receipt {
        repository,
        oid: upload.oid.clone(),
        size: upload.size,
        samples,
        uploaded,
        batches,
    };
    tokio::task::block_in_place(|| {
        save(&last, &receipt)?;
        match fs::remove_file(pending) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    })
}

pub(super) async fn run(host: &str, full: &str, login: &ServerLogin) -> Result<()> {
    let url = format!("https://{host}/git/{full}.git");
    if crab_cli_hosted_target::remote(&url)
        .as_ref()
        .is_none_or(|(h, r)| h != host || r != full)
    {
        return Err(Error::Input("Invalid Xet repository"));
    }
    let lfs = format!("{url}/info/lfs");
    let root =
        PathBuf::from(git::local(&["rev-parse", "--absolute-git-dir"]).await?).join("crab/xet");
    let http = client::http_client()?;
    let mut ready = false;
    loop {
        let mut line = String::new();
        let n =
            tokio::task::block_in_place(|| io::stdin().lock().take(65536).read_line(&mut line))?;
        if n == 0 {
            return Ok(());
        }
        let event: Value = serde_json::from_str(&line)?;
        match event["event"].as_str() {
            Some("init") if !ready && event["operation"] == "upload" => {
                ready = true;
                emit(json!({}))?;
            }
            Some("terminate") => return Ok(()),
            Some("upload") if ready => {
                let upload: Upload = serde_json::from_value(event)?;
                let mut result = json!({"event":"complete","oid":upload.oid});
                if let Err(error) = transfer(&http, login, &lfs, &root, &upload).await {
                    result["error"] = json!({"code":1,"message":error.to_string()});
                }
                emit(result)?;
            }
            _ => return Err(Error::Input("Invalid Git LFS upload event")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_requested_ranges_are_read_in_recipe_order() {
        let chunks = [("a".into(), 4), ("b".into(), 12), ("c".into(), 3)];
        assert_eq!(requested(&chunks, &[0, 2]).unwrap(), [(0, 4), (16, 3)]);
        for invalid in [&[1, 1][..], &[2, 0], &[3]] {
            assert!(requested(&chunks, invalid).is_err());
        }
    }
}
