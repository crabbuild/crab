//! Worker-to-server hints. SQL always evaluates the original expressions.
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

// The server selects the binding rules. Parquet or Iceberg metadata must
// never opt into name-based resolution or a different result format.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum InputKind {
    Iceberg,
    BackgroundIceberg,
    Dataset,
    FullDataset { rows: u64 },
}

impl InputKind {
    pub(crate) fn transfer_limit(self) -> usize {
        match self {
            // One projected group plus the verified footer and frame headers.
            Self::FullDataset { .. } => FULL_GROUP_BYTES + (4 << 20) + 1024,
            _ => MAX_TRANSFER,
        }
    }
}

pub(crate) const SPILL_BYTES: u64 = 512 << 20;
pub(crate) const FULL_GROUP_BYTES: usize = 128 << 20;

// A worker asks for the next group of an input (low bit) and a cursor
// (second bit for a self-join). BOUNDS prefixes the first fetch with two
// little-endian i64s from the completed build scan. DONE switches to IPC.
pub(crate) const BOUNDS: u8 = 4;
pub(crate) const DONE: u8 = 255;
pub(crate) const MAX_TRANSFER: usize = 32 << 20;
// Decimal128 SUM leaves ten digits for accumulation. Streaming removes
// the memory-based row cap, but a scan must still fit that arithmetic proof.
pub(crate) const MAX_SUM_ROWS: u64 = 10_000_000_000;

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScanPlan {
    pub columns: BTreeSet<String>,
    pub filters: Vec<(String, Predicate)>,
    pub join: bool,
    pub join_key: Option<String>,
    pub prefetch: bool,
    pub additive: bool,
    pub reductions: Vec<(String, Reduction)>,
    pub exchange: Option<String>,
    // The partial IPC schema differs from raw rows. Include the key index
    // in the persisted plan fingerprint so attempts cannot mix encodings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grouped_key: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Reduction {
    Add,
    Min,
    Max,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum Predicate {
    Compare(Comparison, Literal),
    In(Vec<Literal>),
    IsNull(bool),
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Literal {
    Integer(i64),
    String(String),
    Boolean(bool),
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) enum Comparison {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

// Scalar slots store a single additive row. Exchange has quadratic
// fan-out and keeps a separate limit for its map and reducer buffers.
pub(crate) const SCALAR_SLOTS: usize = 16;
pub(crate) const EXCHANGE_SLOTS: usize = 4;
pub(crate) const BUCKET_BYTES: usize = 8 << 20;

#[derive(Serialize, Deserialize)]
pub(crate) enum Operation {
    Execute,
    Map {
        partitions: usize,
        directory: std::path::PathBuf,
    },
    Reduce {
        partitions: usize,
        bucket: usize,
    },
    Merge {
        partitions: usize,
    },
}
