use std::path::Path;

use futures_util::{Stream, StreamExt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use uuid::Uuid;

use super::super::Client;
use super::{Error, Repository, Result, field, receipt, uuid};

const MAX_SIZE: u64 = 512 * 1024 * 1024;

pub(super) fn find<'a>(release: &'a Value, name: &str) -> Result<&'a Value> {
    release["assets"]
        .as_array()
        .and_then(|rows| rows.iter().find(|asset| asset["name"] == name))
        .ok_or(Error::Input("No attached asset with that exact name"))
}

fn validate_name(name: &str) -> Result<()> {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let device = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix)
            .is_some_and(|n| matches!(n.as_bytes(), [b'1'..=b'9']))
    });
    if device
        || name.is_empty()
        || name.len() > 255
        || !name.is_ascii()
        || name.trim() != name
        || name.starts_with('.')
        || name.ends_with('.')
        || name.contains(['/', '\\', ':', '"', '*', '?', '<', '>', '|'])
        || name.chars().any(char::is_control)
    {
        return Err(Error::Input(
            "Expected a safe asset filename without a path",
        ));
    }
    Ok(())
}

pub(super) async fn upload(
    repo: &Repository<'_>,
    path: &str,
    file: &Path,
    name: &str,
    media: &str,
    id: Uuid,
) -> Result<Value> {
    validate_name(name)?;
    if media.is_empty()
        || media.len() > 255
        || reqwest::header::HeaderValue::from_str(media).is_err()
        || !media.is_ascii()
    {
        return Err(Error::Input("Invalid asset content type"));
    }
    // Hash the same open file we send. Native staging checks the declaration
    // again, so a concurrent edit cannot publish unverified bytes.
    let mut file = tokio::fs::File::open(file).await?;
    let meta = file.metadata().await?;
    if !meta.is_file() || meta.len() > MAX_SIZE {
        return Err(Error::Input("Choose a regular file up to 512 MiB"));
    }
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 128 * 1024];
    let mut size = 0u64;
    loop {
        let n = file.read(&mut buffer).await?;
        if n == 0 {
            break;
        }
        size += n as u64;
        if size > meta.len() {
            return Err(Error::Input("Asset changed during hashing"));
        }
        hash.update(&buffer[..n]);
    }
    if size != meta.len() {
        return Err(Error::Input("Asset changed during hashing"));
    }
    file.rewind().await?;
    let digest = crab_types::pointer::hex_encode(&hash.finalize().into());
    let params = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("name", name)
        .finish();
    let path = format!("{path}&{params}&size={size}&sha256={digest}&request_id={id}");
    repo.before_write().await?;
    let result = repo
        .client
        .upload(&path, file, size, media)
        .await
        .and_then(|row| {
            let asset = find(&row, name)?;
            if uuid(asset, "id")? != id
                || asset["size"] != size
                || asset["digest"] != format!("sha256:{digest}")
            {
                return Err(Error::Invalid("Asset receipt does not match upload"));
            }
            Ok(row)
        });
    receipt(repo, result, Some(id))
}

pub(super) async fn download(
    client: &Client<'_>,
    path: &str,
    asset: &Value,
    dir: &Path,
    expected: Option<&str>,
) -> Result<Value> {
    let name = field(asset, "name")?;
    validate_name(name)?;
    let destination = dir.join(name);
    let size = asset["size"]
        .as_u64()
        .filter(|n| *n <= MAX_SIZE)
        .ok_or(Error::Invalid("Invalid asset size"))?;
    let digest = field(asset, "digest")?
        .strip_prefix("sha256:")
        .ok_or(Error::Invalid("Missing SHA-256"))?;
    if expected.is_some_and(|value| value != digest) {
        return Err(Error::Input("Asset does not match --sha256"));
    }
    if tokio::fs::try_exists(&destination).await? {
        return Err(Error::Input("Destination already exists"));
    }
    let response = client.download(path).await?;
    if response.content_length() != Some(size) {
        return Err(Error::Invalid("Unexpected asset length"));
    }
    publish(client, response.bytes_stream(), &destination, size, digest).await?;
    Ok(
        json!({"path":destination.to_string_lossy(),"name":name,"id":asset["id"],"size":size,"digest":asset["digest"]}),
    )
}

async fn publish(
    client: &Client<'_>,
    mut chunks: impl Stream<Item = reqwest::Result<bytes::Bytes>> + Unpin,
    destination: &Path,
    size: u64,
    digest: &str,
) -> Result<()> {
    let dir = destination
        .parent()
        .ok_or(Error::Input("Invalid destination"))?;
    let (file, temp) =
        tokio::task::block_in_place(|| tempfile::NamedTempFile::new_in(dir))?.into_parts();
    let mut file = tokio::fs::File::from_std(file);
    let mut remaining = size;
    let mut hash = Sha256::new();
    let mut pending = Vec::new();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk?;
        remaining = remaining
            .checked_sub(chunk.len() as u64)
            .ok_or(Error::Invalid("Asset too large"))?;
        hash.update(&chunk);
        pending.extend_from_slice(&chunk);
        let ready = client.verified_prefix(&pending)?;
        file.write_all(&pending[..ready]).await?;
        pending.drain(..ready);
    }
    if remaining != 0 || crab_types::pointer::hex_encode(&hash.finalize().into()) != digest {
        return Err(Error::Invalid(
            "Download failed size or SHA-256 verification",
        ));
    }
    file.write_all(&pending).await?;
    file.flush().await?;
    drop(file);
    // Check again atomically. Another writer can create the name mid-stream.
    tokio::task::block_in_place(|| temp.persist_noclobber(destination)).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_paths_hidden_files_and_device_aliases() {
        for name in [
            "", "..", "../build", "dir/file", "C:build", "x\\a", "NUL.bin", "com1.txt", "raw.",
            ".env", "x ", "hi\n",
        ] {
            assert!(validate_name(name).is_err(), "{name}");
        }
        assert!(validate_name("build 1+2.zip").is_ok());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_verification_or_racing_writers_leave_no_partial_download() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("build.bin");
        let client = Client::new("example.org", "secret").unwrap();
        let digest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        for (bytes, size) in [("bad", 3), ("ab", 3), ("abcd", 3), ("secret", 6)] {
            let chunks =
                futures_util::stream::iter(bytes.bytes().map(|b| Ok(bytes::Bytes::from(vec![b]))));
            assert!(publish(&client, chunks, &dest, size, digest).await.is_err());
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        }
        std::fs::write(&dest, b"keep").unwrap();
        let chunks = futures_util::stream::iter([Ok(bytes::Bytes::from_static(b"abc"))]);
        assert!(publish(&client, chunks, &dest, 3, digest).await.is_err());
        assert_eq!(std::fs::read(dest).unwrap(), b"keep");
    }
}
