//! Registry-wide recovery even after the last live version disappears.

use serde::{Deserialize, Serialize};

use super::{
    CLASS, RESTORE_WINDOW_MS, artifacts::fill_page, now_u64, req_text, req_u64,
    require_active_metadata,
};
use crate::{
    cells::{
        Result,
        application::{Read, SqlValue, Transaction},
    },
    packages::ECOSYSTEM_OCI,
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeletedVersion {
    pub package: String,
    pub version: String,
    pub deleted_at_ms: u64,
    pub expires_at_ms: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeletedPage {
    pub items: Vec<DeletedVersion>,
    pub more: bool,
}

pub(crate) struct ListDeleted;

impl Read for ListDeleted {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 63;
    type Input = Option<(i64, String, String)>;
    type Output = DeletedPage;

    fn execute(context: &mut Transaction<'_>, before: Self::Input) -> Result<Self::Output> {
        const LIMIT: usize = 50;
        let registry = require_active_metadata(context)?;
        let (table, name, version) = if registry.ecosystem == ECOSYSTEM_OCI {
            ("oci_manifests", "image", "digest")
        } else {
            ("pkg_versions", "package", "version")
        };
        let cutoff = now_u64(context.now_ms())?.saturating_sub(RESTORE_WINDOW_MS);
        // A retention batch can delete many versions in the same millisecond.
        let (at, package, reference) = before.unwrap_or((i64::MAX, String::new(), String::new()));
        let rows = context.query(
            &format!(
                "SELECT {name}, {version}, deleted_at_ms FROM {table}
                 WHERE deleted_at_ms >= ? AND (deleted_at_ms, {name}, {version}) < (?, ?, ?)
                 ORDER BY deleted_at_ms DESC, {name} DESC, {version} DESC LIMIT ?"
            ),
            &[
                SqlValue::Integer(cutoff as i64),
                SqlValue::Integer(at),
                SqlValue::Text(package),
                SqlValue::Text(reference),
                SqlValue::Integer((LIMIT + 1) as i64),
            ],
        )?;
        let items = fill_page(rows.rows.iter().take(LIMIT).map(|row| {
            let deleted_at_ms = req_u64(&row[2])?;
            Ok(DeletedVersion {
                package: req_text(&row[0])?,
                version: req_text(&row[1])?,
                deleted_at_ms,
                expires_at_ms: deleted_at_ms + RESTORE_WINDOW_MS,
            })
        }))?;
        Ok(DeletedPage {
            more: rows.rows.len() > items.len(),
            items,
        })
    }
}
