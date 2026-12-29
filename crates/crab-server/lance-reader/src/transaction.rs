//! Check one immutable LanceDB delta against its exact predecessor.
use std::collections::BTreeSet;

use lance::Dataset;
use lance_table::{
    format::{Manifest, ManifestBuildConfig, pb},
    io::deletion::relative_deletion_file_path,
    transaction::{Operation, Transaction, validate_operation},
};
use prost::Message;

use super::{GetOptions, Path, Result, read};

fn dependencies(manifest: &Manifest) -> BTreeSet<String> {
    let mut paths = BTreeSet::new();
    for fragment in manifest.fragments.iter() {
        paths.extend(
            fragment
                .files
                .iter()
                .map(|file| format!("data/{}", file.path)),
        );
        if let Some(deletion) = &fragment.deletion_file {
            paths.insert(relative_deletion_file_path(fragment.id, deletion));
        }
    }
    paths
}

pub(super) async fn validate(dataset: &Dataset) -> Result<Vec<u8>> {
    let next = dataset.manifest();
    if next.version <= 1 || next.index_section.is_some() {
        return Err("expected an unindexed successor".into());
    }
    let previous = dataset.checkout_version(next.version - 1).await?;
    let parent = previous.manifest();
    if parent.index_section.is_some() || !parent.base_paths.is_empty() || parent.branch.is_some() {
        return Err("unsupported parent".into());
    }
    let transaction = dataset
        .read_transaction()
        .await?
        .ok_or("missing transaction")?;
    if transaction.read_version != parent.version
        || !matches!(
            transaction.operation,
            Operation::Append { .. } | Operation::Delete { .. } | Operation::Update { .. }
        )
    {
        return Err("expected one append, delete or update at the parent version".into());
    }
    let name = next
        .transaction_file
        .as_deref()
        .ok_or("missing transaction file")?;
    if name != format!("{}-{}.txn", parent.version, transaction.uuid) {
        return Err("wrong transaction identity".into());
    }
    let path = format!("_transactions/{name}");
    let body = read(Path::from(format!("table/{path}")), GetOptions::default())?
        .bytes()
        .await?;
    if Transaction::try_from(pb::Transaction::decode(body)?)? != transaction {
        return Err("transaction file differs from manifest".into());
    }
    // Replaying the operation binds reused fragments to the declared parent.
    // Checking just version numbers would admit an unrelated table at version N.
    validate_operation(Some(parent), &transaction.operation)?;
    let config = ManifestBuildConfig {
        auto_set_feature_flags: true,
        timestamp_nanos: next.timestamp_nanos,
        use_stable_row_ids: false,
        use_legacy_format: None,
        storage_format: None,
        disable_transaction_file: false,
        migration_next_row_id: None,
    };
    let (expected, _) = transaction.build_manifest(Some(parent), vec![], name, &config)?;
    if next.fragments != expected.fragments
        || next.schema != expected.schema
        || next.config != expected.config
        || next.table_metadata != expected.table_metadata
        || next.data_storage_format != expected.data_storage_format
        || next.max_fragment_id != expected.max_fragment_id
        || next.reader_feature_flags != expected.reader_feature_flags
        || next.writer_feature_flags != expected.writer_feature_flags
    {
        return Err("transaction does not produce this manifest".into());
    }
    dataset.validate().await?;
    Ok(serde_json::to_vec(&introduced(parent, dataset)?)?)
}

// Preview and validation must agree on exactly which immutable files travel
// with the request. Mutable version hints and parent bytes stay out of Git.
pub(super) fn introduced(parent: &Manifest, dataset: &Dataset) -> Result<BTreeSet<String>> {
    let next = dataset.manifest();
    let mut added = dependencies(next);
    let existing = dependencies(parent);
    added.retain(|key| !existing.contains(key));
    let name = next
        .transaction_file
        .as_ref()
        .ok_or("missing transaction file")?;
    added.insert(format!("_transactions/{name}"));
    let manifest = dataset
        .manifest_location()
        .path
        .as_ref()
        .strip_prefix("table/")
        .ok_or("unexpected manifest location")?;
    added.insert(manifest.to_owned());
    Ok(added)
}
