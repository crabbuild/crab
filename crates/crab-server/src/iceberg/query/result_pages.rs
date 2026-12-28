//! Independent Arrow streams for background results and authenticated cursor reads.
use super::history::load;
use super::*;
use crate::cells::repository::{
    iceberg_history::{BLOCK, IcebergRun},
    iceberg_outputs::Stored,
    iceberg_results::Fetch,
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};

const PAGE_ROWS: usize = 1000;

// Encode every page at publication or just one page for a result without
// an index. A new IPC writer carries schema, lineage and dictionary state.
pub(super) async fn pages(
    bytes: Vec<u8>,
    selected: Option<usize>,
) -> Result<(Vec<Vec<u8>>, bool), CatalogError> {
    tokio::task::spawn_blocking(move || encode(bytes, selected))
        .await
        .map_err(|_| busy())?
}

fn encode(bytes: Vec<u8>, selected: Option<usize>) -> Result<(Vec<Vec<u8>>, bool), CatalogError> {
    use datafusion::arrow::ipc::{reader::StreamReader, writer::StreamWriter};
    let reader = StreamReader::try_new(bytes.as_slice(), None).map_err(|_| busy())?;
    let schema = reader.schema();
    let batches = reader.collect::<Result<Vec<_>, _>>().map_err(|_| busy())?;
    let rows: usize = batches.iter().map(|b| b.num_rows()).sum();
    let count = rows.div_ceil(PAGE_ROWS).max(1);
    if selected.is_some_and(|i| i >= count) {
        return Err(invalid_page());
    }
    if count == 1 {
        return Ok((
            if selected.is_some() {
                vec![bytes]
            } else {
                Vec::new()
            },
            false,
        ));
    }
    let mut pages = Vec::new();
    let mut remaining = super::super::scan_plan::DIFF_BYTES;
    for i in 0..count {
        if selected.is_some_and(|n| n != i) {
            continue;
        }
        let mut page = Vec::new();
        let mut writer = StreamWriter::try_new(&mut page, &schema).map_err(|_| busy())?;
        let mut skip = i * PAGE_ROWS;
        let mut free = PAGE_ROWS;
        for batch in &batches {
            if skip >= batch.num_rows() {
                skip -= batch.num_rows();
                continue;
            }
            let take = free.min(batch.num_rows() - skip);
            writer.write(&batch.slice(skip, take)).map_err(|_| busy())?;
            skip = 0;
            free -= take;
            if free == 0 {
                break;
            }
        }
        writer.finish().map_err(|_| busy())?;
        drop(writer);
        let Some(left) = remaining.checked_sub(page.len()) else {
            if selected.is_some() {
                return Err(CatalogError::Worker(WorkerFailure::ResultLimit));
            }
            // A dictionary can repeat on every page. Leave this export unindexed.
            return Ok((Vec::new(), false));
        };
        remaining = left;
        pages.push(page);
    }
    Ok((pages, selected.is_some_and(|i| i + 1 < count)))
}

pub(super) fn invalid_page() -> CatalogError {
    CatalogError::BadRequest("Invalid SQL result page".into())
}

fn signature(key: &[u8; 32], owner: &str, id: Uuid, page: u8) -> blake3::Hash {
    let mut mac = blake3::Hasher::new_keyed(key);
    mac.update(b"iceberg/result/v1");
    mac.update(owner.as_bytes());
    mac.update(id.as_bytes());
    mac.update(&[page]);
    mac.finalize()
}

pub(super) async fn load_page(
    server: &Server,
    repo: &Repository,
    owner: &str,
    run: &IcebergRun,
    ipc: Option<Stored>,
    token: &str,
) -> Result<(Vec<u8>, Option<String>), CatalogError> {
    // The winning run ID is immutable, even across coordinator replacement.
    let sign = |page| signature(&server.cursor_key, owner, run.id, page);
    let page = if token == "first" {
        0
    } else {
        let mut raw = [0u8; 33];
        if token.len() != 44
            || URL_SAFE_NO_PAD.decode_slice(token, &mut raw) != Ok(33)
            || !(1..10).contains(&raw[0])
            || blake3::Hash::from_bytes(raw[1..].try_into().map_err(|_| invalid_page())?)
                != sign(raw[0])
        {
            return Err(invalid_page());
        }
        raw[0]
    };
    let (data, more) = if let Some(Stored::Object(manifest)) = &ipc
        && manifest.streams.len() > 1
    {
        if manifest.run != run.id {
            return Err(busy());
        }
        let ordinal = usize::from(page) + 1;
        let data = output::fetch(server, repo, owner, manifest, ordinal).await?;
        (data, ordinal + 1 < manifest.streams.len())
    } else {
        let mut data = Vec::new();
        let mut offset = 0;
        let more = loop {
            let chunk =
                super::read::<Fetch>(server, repo, (owner.to_owned(), run.id, page, offset))
                    .await?;
            let Some(chunk) = chunk else {
                history::check_result(run)?;
                if offset != 0 {
                    return Err(busy());
                }
                // Single-page results share the existing export. Older exports
                // have no index, so split those from their sealed bytes on demand.
                let export = load(server, repo, owner, run, ipc).await?;
                let (mut split, more) = pages(export, Some(usize::from(page))).await?;
                data = split.pop().ok_or_else(invalid_page)?;
                break more;
            };
            offset += chunk.blocks.len();
            for block in chunk.blocks {
                STANDARD.decode_vec(block, &mut data).map_err(|_| busy())?;
            }
            if offset == chunk.bytes.div_ceil(BLOCK) {
                if data.len() != chunk.bytes
                    || blake3::hash(&data).to_hex().as_str() != chunk.digest
                {
                    return Err(busy());
                }
                break chunk.more;
            }
        };
        (data, more)
    };
    let next = more.then(|| {
        let mut token = vec![page + 1];
        token.extend_from_slice(sign(page + 1).as_bytes());
        URL_SAFE_NO_PAD.encode(token)
    });
    Ok((data, next))
}
