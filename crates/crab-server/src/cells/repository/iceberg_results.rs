//! Indexed Arrow pages share the original result's lease, blocks and deletion.
use super::{
    CLASS, Read, Transaction,
    iceberg_history::{BLOCK, State, Status, WINDOW, block_key},
};
use crate::cells::{Error, Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
pub(crate) struct Stream {
    pub bytes: usize,
    pub digest: String,
}

pub(super) fn key(id: Uuid) -> String {
    format!("iceberg-pages/{id}")
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Chunk {
    pub blocks: Vec<String>,
    pub bytes: usize,
    pub digest: String,
    pub more: bool,
}

pub(crate) struct Fetch;

impl Read for Fetch {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 531;
    type Input = (String, Uuid, u8, usize);
    type Output = Option<Chunk>;

    fn execute(
        cx: &mut Transaction<'_>,
        (owner, id, page, offset): Self::Input,
    ) -> Result<Self::Output> {
        let Some(run) = Status::execute(cx, (owner, id))?
            .filter(|r| r.state == State::Completed && r.comparison.is_none())
        else {
            return Ok(None);
        };
        let Some(streams) = cx.document::<Vec<Stream>>(&key(id))? else {
            return Ok(None);
        };
        let index = usize::from(page);
        let stream = streams
            .get(index)
            .ok_or(Error::Invalid("Unknown SQL result page"))?;
        // Inline exports occupy no blocks. Every appended page starts on
        // a block boundary so a read never fetches rows from another page.
        let export = if run.result_bytes > BLOCK {
            run.result_bytes.div_ceil(BLOCK)
        } else {
            0
        };
        let start = export
            + streams[..index]
                .iter()
                .map(|s| s.bytes.div_ceil(BLOCK))
                .sum::<usize>();
        let count = stream.bytes.div_ceil(BLOCK);
        if offset >= count {
            return Err(Error::Invalid("Invalid SQL result page offset"));
        }
        let blocks = (offset..count.min(offset + WINDOW))
            .map(|i| {
                cx.document(&block_key(id, start + i))?
                    .ok_or(Error::Unavailable)
            })
            .collect::<Result<_>>()?;
        Ok(Some(Chunk {
            blocks,
            bytes: stream.bytes,
            digest: stream.digest.clone(),
            more: index + 1 < streams.len(),
        }))
    }
}
