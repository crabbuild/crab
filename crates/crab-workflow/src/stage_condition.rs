//! Workflow stage condition contracts.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Condition that gates whether a stage executes.
///
/// Evaluated at execution time, not parse time. When false, upper runtime
/// adapters treat the stage as skipped for that run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum StageCondition {
    /// Stage runs only if the named environment variable is set and non-empty.
    Env(String),
    /// Stage runs only if the file at the given path exists.
    FileExists(PathBuf),
    /// Simple equality expression, e.g. `"${param} == 'production'"`.
    Expr(String),
}

impl StageCondition {
    /// Evaluate the condition against the current environment and filesystem.
    #[must_use]
    pub fn evaluate(&self, repo_root: &Path) -> bool {
        match self {
            StageCondition::Env(var) => std::env::var(var).ok().is_some_and(|v| !v.is_empty()),
            StageCondition::FileExists(path) => {
                let effective = if path.is_absolute() {
                    path.clone()
                } else {
                    repo_root.join(path)
                };
                effective.exists()
            }
            StageCondition::Expr(expr) => evaluate_expr(expr),
        }
    }
}

/// Evaluate a simple equality expression of the form `LHS == 'RHS'` or
/// `LHS != 'RHS'`.
///
/// The left-hand side is treated as a literal because template substitution has
/// already resolved `${...}` before evaluation.
#[must_use]
pub fn evaluate_expr(expr: &str) -> bool {
    if let Some((lhs, rhs)) = expr.split_once("!=") {
        let lhs = lhs.trim().trim_matches('\'').trim_matches('"');
        let rhs = rhs.trim().trim_matches('\'').trim_matches('"');
        lhs != rhs
    } else if let Some((lhs, rhs)) = expr.split_once("==") {
        let lhs = lhs.trim().trim_matches('\'').trim_matches('"');
        let rhs = rhs.trim().trim_matches('\'').trim_matches('"');
        lhs == rhs
    } else {
        !expr.trim().is_empty()
    }
}

#[cfg(test)]
#[path = "stage_condition_tests.rs"]
mod tests;
