//! Worker-to-server hints. SQL always evaluates the original expressions.
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScanPlan {
    pub columns: Option<BTreeSet<String>>,
    pub filters: Vec<(String, Comparison, i64)>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) enum Comparison {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}
