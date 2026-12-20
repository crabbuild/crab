//! Retired fence decoding is confined to explicit, quiesced migration.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Retired {
    schema_version: u32,
    incarnation: Option<String>,
    epoch: u64,
    writer_epoch: u64,
    writers: Vec<serde_json::Value>,
    #[serde(deserialize_with = "required_option")]
    sweep: Option<serde_json::Value>,
    quarantine: Vec<serde_json::Value>,
    #[serde(deserialize_with = "required_option")]
    quarantine_block_until_backend: Option<i64>,
}

/// Validate or upgrade one externally quiesced GC domain using its observed version.
///
/// Before applying, stop all writers/sweepers, including old binaries. Any
/// recorded holder or quarantine blocks migration, even if expired. A conflict
/// requires fresh operator inspection. Restart GC with a fresh plan afterward.
pub async fn upgrade_gc_fence(
    store: &Arc<dyn ObjectStore>,
    domain: &str,
    apply: bool,
) -> Result<bool> {
    let path = gc_fence_path(domain)?;
    let (body, version) = get_with_version(store, &Path::from(path.as_str()))
        .await
        .map_err(|source| store_error(&path, source))?;
    let value: serde_json::Value = decode(&path, &body)?;
    if value["schema_version"] == GC_FENCE_SCHEMA_VERSION
        || value["schema_version"] == INDIVIDUAL_SLOT_SCHEMA
    {
        let control: Control = decode(&path, &body)?;
        control.validate(&path)?;
        if control.ready {
            for key in control.ledgers(&path) {
                load_ledger(store, &key, &control).await?;
            }
            return Ok(false);
        }
        if !apply {
            return Ok(false);
        }
        ready_control(store, &path).await?;
        return Ok(true);
    }
    let retired: Retired = decode(&path, &body)?;
    let valid_shape = match retired.schema_version {
        1 => value.get("incarnation").is_none(),
        2 => retired.incarnation.is_some(),
        _ => false,
    };
    if !valid_shape {
        return Err(malformed(
            &path,
            "migration requires an unmodified schema-1 or schema-2 fence",
        ));
    }
    if !retired.writers.is_empty()
        || retired.sweep.is_some()
        || !retired.quarantine.is_empty()
        || retired.quarantine_block_until_backend.is_some()
        || retired.writer_epoch > retired.epoch
    {
        return Err(malformed(
            &path,
            "migration requires released holders and cleared quarantine; quiesce and recover with the previous binary first",
        ));
    }
    let control = Control {
        schema_version: GC_FENCE_SCHEMA_VERSION,
        incarnation: retired
            .incarnation
            .unwrap_or_else(|| uuid::Uuid::now_v7().to_string()),
        epoch: retired.epoch - retired.writer_epoch,
        writer_epoch: retired.writer_epoch,
        direct_epoch: 0,
        direct_refs: Default::default(),
        ready: true,
        sweep: None,
        acquisition: None,
        publication: None,
    };
    control.validate(&path)?;
    if control.slot_limit() < 2 || control.epoch > u64::MAX - 2 {
        return Err(malformed(&path, "migration requires unexhausted epochs"));
    }
    if !apply {
        return Ok(false);
    }
    // Prepare persistent zero ledgers before publishing the new control. An
    // old writer crossing operator quiescence changes the CAS and aborts this
    // migration; it can never be hidden behind a ready new control record.
    initialize_ledgers(store, &path, &control).await?;
    update(
        store,
        &Path::from(path.as_str()),
        encode(&path, &control)?,
        version,
    )
    .await
    .map_err(|source| store_error(&path, source))?;
    Ok(true)
}

#[cfg(test)]
#[path = "upgrade_tests.rs"]
mod tests;
