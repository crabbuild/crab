//! Worker-to-server hints. SQL always evaluates the original expressions.
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

// A worker asks for the next group of an input (low bit) and a cursor
// (second bit for a self-join). BOUNDS prefixes the first fetch with two
// little-endian i64s from the completed build scan. DONE switches to IPC.
pub(crate) const BOUNDS: u8 = 4;
pub(crate) const DONE: u8 = 255;
pub(crate) const MAX_TRANSFER: usize = 32 << 20;
pub(crate) const MAX_SCAN_ROWS: usize = 1_000_000;

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScanPlan {
    pub columns: BTreeSet<String>,
    pub filters: Vec<(String, Predicate)>,
    pub join: bool,
    pub join_key: Option<String>,
    pub prefetch: bool,
    pub additive: bool,
    pub exchange: Option<String>,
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

pub(crate) const BUCKET_BYTES: usize = 256 * 1024;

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
