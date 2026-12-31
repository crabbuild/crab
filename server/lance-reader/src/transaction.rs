//! Check one immutable LanceDB delta against its exact predecessor.
use std::collections::BTreeSet;

use lance::{Dataset, index::DatasetIndexExt};
use lance_table::{
    format::{IndexMetadata, Manifest, ManifestBuildConfig, pb},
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

// Read the raw index section too. Lance can filter unknown index versions or
// infer legacy metadata on load. Neither should silently change on a row edit.
pub(super) async fn indices(dataset: &Dataset) -> Result<Vec<IndexMetadata>> {
    let manifest = dataset.manifest();
    if manifest.index_section.is_none() {
        return Ok(Vec::new());
    }
    let store = dataset.object_store(None).await?;
    let indices = lance_table::io::manifest::read_manifest_indexes(
        &store,
        dataset.manifest_location(),
        manifest,
    )
    .await?;
    if indices
        .iter()
        .any(|index| index.base_id.is_some() || index.fragment_bitmap.is_none())
        || dataset.load_indices().await?.as_ref() != &indices
    {
        return Err("unsupported Lance index metadata".into());
    }
    Ok(indices)
}

pub(super) async fn validate(dataset: &Dataset, append_only: bool) -> Result<Vec<u8>> {
    let next = dataset.manifest();
    if next.version <= 1 {
        return Err("expected a successor".into());
    }
    let previous = dataset.checkout_version(next.version - 1).await?;
    let parent = previous.manifest();
    if !parent.base_paths.is_empty() || parent.branch.is_some() {
        return Err("unsupported parent".into());
    }
    let transaction = dataset
        .read_transaction()
        .await?
        .ok_or("missing transaction")?;
    if append_only
        && (parent.index_section.is_some()
            || next.index_section.is_some()
            || !matches!(transaction.operation, Operation::Append { .. })
            || next.fragments.len() <= parent.fragments.len()
            || next
                .fragments
                .iter()
                .any(|fragment| fragment.deletion_file.is_some())
            || next
                .fragments
                .iter()
                .skip(parent.fragments.len())
                .flat_map(|fragment| &fragment.files)
                .any(|file| {
                    parent
                        .fragments
                        .iter()
                        .any(|fragment| fragment.files.iter().any(|old| old.path == file.path))
                }))
    {
        return Err("expected new immutable append fragments".into());
    }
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
    // Existing scalar and vector segments cover their original fragments.
    // Never accept replacement metadata, or coverage of freshly written rows.
    let original = indices(&previous).await?;
    if !original.is_empty() {
        // An indexed row address cannot acquire different values in place.
        // The native writer masks old rows and puts replacements in new fragments.
        let previous_files = parent
            .fragments
            .iter()
            .map(|f| (f.id, &f.files))
            .collect::<std::collections::BTreeMap<_, _>>();
        if next.fragments.iter().any(|f| {
            previous_files
                .get(&f.id)
                .is_some_and(|old| *old != &f.files)
        }) {
            return Err("indexed fragments must retain their data files".into());
        }
    }
    let (expected, expected_indices) =
        transaction.build_manifest(Some(parent), original, name, &config)?;
    if indices(dataset).await? != expected_indices {
        return Err("index metadata differs from transaction replay".into());
    }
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
