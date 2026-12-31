//! Canonical warehouse paths shared by metadata validation and the Git catalog.

use uuid::Uuid;

/// Table storage buckets end with this; account and organization handles
/// never contain `--`.
const BUCKET_SUFFIX: &str = "--tables";

/// The table storage bucket of a repository: `<repository id>--tables`.
pub fn bucket(repository: Uuid) -> String {
    format!("{}{BUCKET_SUFFIX}", repository.simple())
}

/// The repository a table storage bucket belongs to, if `bucket` is one.
pub fn bucket_repository(bucket: &str) -> Option<Uuid> {
    let id = bucket.strip_suffix(BUCKET_SUFFIX)?;
    let repository = Uuid::try_parse(id).ok()?;
    (repository.simple().to_string() == id).then_some(repository)
}

/// The location the catalog assigns a table.
pub fn table_location(repository: Uuid, table: Uuid) -> String {
    format!("s3://{}/{table}", bucket(repository))
}

/// The key a location names inside this repository's table storage.
pub fn storage_key(repository: Uuid, location: &str) -> Option<String> {
    let key = location
        .strip_prefix("s3://")?
        .strip_prefix(&bucket(repository))?
        .strip_prefix('/')?;
    (!key.is_empty()).then(|| key.to_owned())
}

/// A metadata file name: `<5+ digit version>-<uuid>.metadata.json`.
fn metadata_file_name(file: &str) -> bool {
    file.strip_suffix(".metadata.json")
        .and_then(|stem| stem.split_once('-'))
        .is_some_and(|(version, id)| {
            version.len() >= 5
                && version.bytes().all(|byte| byte.is_ascii_digit())
                && Uuid::try_parse(id).is_ok_and(|parsed| parsed.hyphenated().to_string() == id)
        })
}

/// The version a metadata location carries, if this catalog wrote it.
pub fn metadata_version(location: &str) -> Option<u64> {
    let file = location.rsplit('/').next()?;
    if !metadata_file_name(file) {
        return None;
    }
    file.split_once('-')?.0.parse().ok()
}

/// Identifies the table only for a canonical metadata file in this repository.
pub fn table_from_location(repository: Uuid, location: &str) -> Option<Uuid> {
    let key = storage_key(repository, location)?;
    let (id, file) = key.split_once("/metadata/")?;
    let table = Uuid::try_parse(id).ok()?;
    if table.hyphenated().to_string() != id
        || metadata_version(file).is_none()
        || file.contains('/')
    {
        return None;
    }
    Some(table)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_locations_are_scoped_to_one_repository_and_table() {
        let repository = Uuid::now_v7();
        let table = Uuid::now_v7();
        let root = table_location(repository, table);
        let file = format!("00001-{}.metadata.json", Uuid::now_v7());
        let path = format!("{root}/metadata/{file}");
        for (owner, location, expected) in [
            (repository, path.clone(), Some(table)),
            (Uuid::now_v7(), path, None),
            (repository, format!("{root}/metadata/extra/{file}"), None),
            (repository, format!("{root}/metadata/1-{file}"), None),
        ] {
            assert_eq!(
                table_from_location(owner, &location),
                expected,
                "{location}"
            );
        }
    }
}
