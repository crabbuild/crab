//! Tables that released versions filled with a copy of the path-state index.
//!
//! v2.0.0-alpha.2 to v2.0.0-alpha.4 copied the last change of every path into the Cell,
//! and v2.0.0-alpha.1 did so in another layout. Nothing reads these rows any more, and a
//! long history left hundreds of megabytes of them. Remove this once no supported upgrade
//! starts from those versions.

use super::*;

/// Each table follows the ones that refer to it. SQLite can then free its pages at once.
/// It would have to delete the rows of a table that others still refer to one by one.
const TABLES: [&str; 9] = [
    "git_projection_epoch_layers",
    "git_projection_edges",
    "git_projection_commits",
    "git_projection_nodes",
    "git_projection_layers",
    "git_attribution_roots",
    "git_attribution_edges",
    "git_attribution_nodes",
    "git_epoch_commits",
];

/// The next of these tables to drop.
pub(super) fn table(context: &Transaction<'_>) -> crate::cells::Result<Option<&'static str>> {
    let names = TABLES.map(|table| format!("'{table}'")).join(",");
    let found = context.query(
        &format!("SELECT name FROM sqlite_master WHERE type='table' AND name IN ({names})"),
        &[],
    )?;
    Ok(TABLES
        .into_iter()
        .find(|table| found.rows.contains(&vec![text(table)])))
}
