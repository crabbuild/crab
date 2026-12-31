//! Worker-to-server hints. SQL always evaluates the original expressions.
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

// Both ends are built from this module. Reject a different wire version
// before sending SQL, schemas or data to a child.
pub(crate) const WORKER_HELLO: &[u8; 8] = b"CRABSQL\x07";

// Only these fixed codes cross the process boundary. DataFusion errors
// can contain SQL literals, file names and row values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[repr(u8)]
pub(crate) enum WorkerFailure {
    #[error("The SQL statement or projection is unsupported")]
    UnsupportedSql = 2,
    #[error("The SQL result exceeds the row or byte limit")]
    ResultLimit = 3,
    #[error("The SQL worker exhausted its execution resources")]
    ResourceLimit = 4,
    #[error("The SQL worker exceeded its shuffle scratch budget")]
    SpillLimit = 5,
    #[error("The SQL worker could not execute the query")]
    ExecutionFailed = 6,
}

// The server selects the binding rules. Parquet or Iceberg metadata must
// never opt into name-based resolution or a different result format.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum InputKind {
    Iceberg,
    Compare,
    BackgroundIceberg,
    BackgroundCompare,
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

// Leave one minute between the worker CPU, peer wall and coordinator
// limits. The outer limit fits inside a fresh UUID's 15-minute retry pin.
pub(crate) const BACKGROUND_SECONDS: u64 = 12 * 60;
pub(crate) const SPILL_BYTES: u64 = 512 << 20;
pub(crate) const DIFF_BYTES: usize = 16 << 20;
pub(crate) const DIFF_ROWS: usize = 250_000;
pub(crate) const DIFF_ROW_BYTES: usize = 64 << 10;
pub(crate) const FULL_GROUP_BYTES: usize = 128 << 20;

// A worker asks for the next group of an input (low bit) and a cursor
// (second bit for a self-join). BOUNDS prefixes the first fetch with two
// little-endian i64s from the completed build scan. DONE switches to IPC.
pub(crate) const BOUNDS: u8 = 4;
pub(crate) const DONE: u8 = 255;
pub(crate) const PAGE: u8 = 254;
pub(crate) const MERGE_PROGRESS: u8 = 253;
pub(crate) const MERGE_READY: u8 = 252;
pub(crate) const PAGE_ROWS: usize = 1000;
pub(crate) const FRAME_BYTES: usize = 4 << 20;
pub(crate) const MAX_PAGES: usize = 4096;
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
    // These output positions consume two checkpoint columns. Persist the
    // layout in the fingerprint so incompatible workers cannot mix states.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub averages: Vec<usize>,
    pub reductions: Vec<(String, Reduction)>,
    pub exchange: Option<String>,
    // Single-table maps emit partials. Joins only emit them after
    // reduction. Bind the projected key position in both fingerprints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grouped_key: Option<usize>,
    // Ordered candidates must never be mistaken for concatenable rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_n: Option<usize>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ordered: bool,
}

impl ScanPlan {
    pub(crate) fn join_group(plans: &[Self]) -> Option<usize> {
        match plans {
            [a, b] if a.grouped_key == b.grouped_key => a.grouped_key,
            _ => None,
        }
    }

    pub(crate) fn independent(&self) -> bool {
        self.exchange.is_none() && (self.scalar() || self.top_n.is_some() || self.ordered)
    }

    pub(crate) fn scalar(&self) -> bool {
        self.additive || !self.averages.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Reduction {
    Order {
        limit: Option<usize>,
        integer: bool,
        asc: bool,
        nulls_first: bool,
    },
    Project,
    Group,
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

pub(crate) const MAX_SLOTS: usize = 16;

// Only the server chooses the private working directory. Never accept a
// path or a table name from a query as a merge input.
pub(crate) fn run_name(slot: usize) -> String {
    format!("run-{slot}.arrow")
}

// Buckets borrow from a single mapper allowance. Width changes the
// number of streams and never multiplies the mapper's working set.
pub(crate) const MAP_BYTES: usize = 32 << 20;

pub(crate) const MERGE_FAN_IN: usize = 4;

// Each intermediate group of k runs frees k - 1 inputs in the final merge.
// Only rewrite enough of the smallest runs to fit the final fan-in.
pub(crate) fn intermediate_runs(partitions: usize) -> usize {
    // More levels would need separate scratch accounting for live files.
    const { assert!(MAX_SLOTS <= MERGE_FAN_IN * MERGE_FAN_IN) }
    let excess = partitions.saturating_sub(MERGE_FAN_IN);
    excess + excess.div_ceil(MERGE_FAN_IN - 1)
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) struct JoinSplit {
    pub hot: usize,
    pub side: usize,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Operation {
    Explain,
    Stream,
    Execute,
    DatasetSlice,
    Partial,
    Map {
        partitions: usize,
        directory: std::path::PathBuf,
    },
    Reduce {
        split: Option<JoinSplit>,
        stream: bool,
        partitions: usize,
        bucket: usize,
    },
    MergeGroups {
        partitions: usize,
        stream: bool,
    },
    MergeSorted {
        partitions: usize,
        intermediate_bytes: usize,
    },
    Merge {
        partitions: usize,
    },
}
