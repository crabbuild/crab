//! Catalog state in a ref's Git tree, and table storage locations.
//!
//! ```text
//! .iceberg/<namespace>/.namespace.json   namespace marker and properties
//! .iceberg/<namespace>/<table>.json      table pointer
//! .iceberg/<namespace>/<view>.view       view pointer
//! ```
//!
//! Pointers in history are never rewritten, so the pointer and marker
//! formats are permanent once released: every later reader must accept them.
//! Writers emit one canonical form with each field on its own line, so a
//! table that changed on both sides of a merge conflicts on its
//! `metadata-location` line.

use std::collections::BTreeMap;

pub(crate) use crab_server_iceberg_metadata::location::{bucket, bucket_repository};
use crab_server_iceberg_metadata::location::{metadata_version, table_from_location};
pub(super) use crab_server_iceberg_metadata::location::{storage_key, table_location};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    error::CatalogError,
    names::{Namespace, TableName},
};

/// The tree folder that holds catalog state.
pub(super) const ROOT: &str = ".iceberg";
/// The file that makes a folder below [`ROOT`] a namespace.
pub(super) const MARKER: &str = ".namespace.json";
const TABLE_SUFFIX: &str = ".json";
const VIEW_SUFFIX: &str = ".view";
const POINTER_FORMAT: &str = "iceberg";
const MARKER_FORMAT: &str = "iceberg-namespace";

/// The folder of a namespace.
pub(super) fn namespace_folder(namespace: &Namespace) -> String {
    format!("{ROOT}/{}", namespace.levels().join("/"))
}

pub(super) fn marker_path(namespace: &Namespace) -> String {
    format!("{}/{MARKER}", namespace_folder(namespace))
}

pub(super) fn pointer_path(table: &TableName) -> String {
    format!(
        "{}/{}{TABLE_SUFFIX}",
        namespace_folder(&table.namespace),
        table.name
    )
}

/// The table name a file in a namespace folder points for, if it is one.
pub(super) fn table_file_name(file: &str) -> Option<&str> {
    (file != MARKER).then(|| file.strip_suffix(TABLE_SUFFIX))?
}

pub(super) fn view_path(view: &TableName) -> String {
    format!(
        "{}/{}{VIEW_SUFFIX}",
        namespace_folder(&view.namespace),
        view.name
    )
}

pub(super) fn view_file_name(file: &str) -> Option<&str> {
    file.strip_suffix(VIEW_SUFFIX)
}

/// A table pointer: the table and its current metadata file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(super) struct Pointer {
    format: String,
    pub(super) table_uuid: Uuid,
    pub(super) metadata_location: String,
}

impl Pointer {
    pub(super) fn new(table_uuid: Uuid, metadata_location: String) -> Self {
        Self {
            format: POINTER_FORMAT.to_owned(),
            table_uuid,
            metadata_location,
        }
    }

    pub(super) fn to_bytes(&self) -> Result<Vec<u8>, CatalogError> {
        canonical(self)
    }

    pub(super) fn from_location(repository: Uuid, location: &str) -> Option<Self> {
        let table = table_from_location(repository, location)?;
        Some(Self::new(table, location.to_owned()))
    }

    /// Reads and validates the pointer at `path` for `repository`. A pointer
    /// that fails makes its table unavailable, with an error naming the path.
    pub(super) fn parse(repository: Uuid, path: &str, bytes: &[u8]) -> Result<Self, CatalogError> {
        let unavailable = |reason: &str| {
            CatalogError::NoSuchTable(format!(
                "The table pointer at {path} is unavailable: {reason}"
            ))
        };
        let pointer: Self =
            serde_json::from_slice(bytes).map_err(|_| unavailable("it is not a valid pointer"))?;
        if pointer.format != POINTER_FORMAT {
            return Err(unavailable("its format is unknown"));
        }
        if storage_key(repository, &pointer.metadata_location).is_none() {
            return Err(unavailable("it names another repository's table storage"));
        }
        if Self::from_location(repository, &pointer.metadata_location).as_ref() != Some(&pointer) {
            return Err(unavailable(
                "it does not name a metadata file in this table's storage",
            ));
        }
        Ok(pointer)
    }

    /// The metadata file's key in table storage. Valid after [`Self::parse`]
    /// or for a pointer this catalog built.
    pub(super) fn metadata_key(&self, repository: Uuid) -> Option<String> {
        storage_key(repository, &self.metadata_location)
    }
}

/// The location of a table's next metadata file.
pub(super) fn next_metadata_location(
    repository: Uuid,
    table: Uuid,
    previous: Option<&str>,
) -> String {
    let version = previous
        .and_then(metadata_version)
        .map_or(0, |version| version.saturating_add(1));
    format!(
        "{}/metadata/{version:05}-{}.metadata.json",
        table_location(repository, table),
        Uuid::now_v7()
    )
}

/// A namespace marker, which holds the namespace's properties.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Marker {
    format: String,
    #[serde(default)]
    pub(super) properties: BTreeMap<String, String>,
}

impl Marker {
    pub(super) fn new(properties: BTreeMap<String, String>) -> Self {
        Self {
            format: MARKER_FORMAT.to_owned(),
            properties,
        }
    }

    pub(super) fn to_bytes(&self) -> Result<Vec<u8>, CatalogError> {
        canonical(self)
    }

    pub(super) fn parse(path: &str, bytes: &[u8]) -> Result<Self, CatalogError> {
        serde_json::from_slice::<Self>(bytes)
            .ok()
            .filter(|marker| marker.format == MARKER_FORMAT)
            .ok_or_else(|| {
                CatalogError::NoSuchNamespace(format!(
                    "The namespace marker at {path} is not a valid marker"
                ))
            })
    }
}

/// Pretty JSON with a final newline: one field per line, in field order.
pub(super) fn canonical(value: &impl Serialize) -> Result<Vec<u8>, CatalogError> {
    let mut bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| CatalogError::Internal(format!("Encoding failed: {error}")))?;
    bytes.push(b'\n');
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> TableName {
        let namespace = Namespace::from_path("analytics\u{1f}daily").unwrap();
        TableName::new(namespace, "events").unwrap()
    }

    #[test]
    fn paths_place_markers_and_pointers_in_namespace_folders() {
        let table = table();
        assert_eq!(
            marker_path(&table.namespace),
            ".iceberg/analytics/daily/.namespace.json"
        );
        assert_eq!(pointer_path(&table), ".iceberg/analytics/daily/events.json");
        assert_eq!(table_file_name("events.json"), Some("events"));
        assert_eq!(table_file_name(MARKER), None);
        assert_eq!(table_file_name("notes.txt"), None);
    }

    #[test]
    fn pointers_are_canonical_and_validated_against_their_repository() {
        let repository = Uuid::now_v7();
        let table = Uuid::now_v7();
        let location = next_metadata_location(repository, table, None);
        assert_eq!(metadata_version(&location), Some(0));
        let next = next_metadata_location(repository, table, Some(&location));
        assert_eq!(metadata_version(&next), Some(1));

        let pointer = Pointer::new(table, location.clone());
        let bytes = pointer.to_bytes().unwrap();
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert_eq!(
            text,
            format!(
                "{{\n  \"format\": \"iceberg\",\n  \"table-uuid\": \"{table}\",\n  \
                 \"metadata-location\": \"{location}\"\n}}\n"
            )
        );
        assert_eq!(Pointer::parse(repository, "p", &bytes).unwrap(), pointer);
        let foreign = Pointer::parse(Uuid::now_v7(), "p", &bytes).unwrap_err();
        assert!(
            foreign
                .to_string()
                .contains("another repository's table storage")
        );
        let other_table = Pointer::new(Uuid::now_v7(), location).to_bytes().unwrap();
        assert!(Pointer::parse(repository, "p", &other_table).is_err());
        assert!(Pointer::parse(repository, "p", b"{}").is_err());
    }

    #[test]
    fn table_buckets_round_trip_only_in_canonical_form() {
        let repository = Uuid::now_v7();
        let bucket = bucket(repository);
        assert_eq!(bucket_repository(&bucket), Some(repository));
        assert_eq!(bucket_repository(&bucket.to_ascii_uppercase()), None);
        assert_eq!(bucket_repository("team--tables"), None);
        let location = table_location(repository, Uuid::nil());
        assert_eq!(
            storage_key(repository, &format!("{location}/data/a.parquet")),
            Some(format!("{}/data/a.parquet", Uuid::nil()))
        );
        assert_eq!(storage_key(repository, "s3://team/private/x"), None);
    }

    #[test]
    fn markers_hold_properties() {
        let marker = Marker::new(BTreeMap::from([("owner".to_owned(), "data".to_owned())]));
        let bytes = marker.to_bytes().unwrap();
        assert_eq!(Marker::parse("m", &bytes).unwrap(), marker);
        assert!(Marker::parse("m", b"{\"format\":\"other\"}").is_err());
    }
}
