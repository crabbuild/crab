//! Persistent, disposable data-file summaries. Position and equality
//! files are decoded first and never stored as cached data projections.

use super::{CatalogError, Index, Rows, Source, Store, Vector, invalid, manifest_cache};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Serialize, Deserialize)]
struct Entry<T> {
    data: String,
    puffin: Option<String>,
    rows: T,
}

pub(super) struct Receipt<'a> {
    pub cache: &'a Index,
    pub data: &'a Source,
    pub vector: Option<(&'a Source, &'a Vector)>,
    pub location: &'a str,
}

impl Receipt<'_> {
    pub(super) fn key(&self, context: impl Serialize) -> Option<[u8; 32]> {
        if !self.cache.enabled() {
            return None;
        }
        let vector = match self.vector {
            Some((object, vector)) => Some((object.binding()?, vector)),
            None => None,
        };
        manifest_cache::key(
            self.location.as_bytes(),
            ("physical-v2", self.data.binding()?, vector, context),
        )
        .ok()
    }

    pub(super) async fn load(
        &self,
        store: &Store,
        key: [u8; 32],
        upper: i64,
    ) -> Result<Option<Arc<Rows>>, CatalogError> {
        let Ok(Some(hit)) = self
            .cache
            .run(move |db| manifest_cache::lookup::<Entry<Rows>>(db?, &key))
            .await
        else {
            return Ok(None);
        };
        if !self.data.matches(store, self.location, &hit.data).await? {
            return Ok(None);
        }
        match (self.vector, hit.puffin) {
            (None, None) => {}
            (Some((object, vector)), Some(version))
                if object.matches(store, &vector.location, &version).await? => {}
            _ => return Ok(None),
        }
        // Allocation changes with the owning snapshot. Even an immutable
        // file can contain a stored ID outside the new allocation.
        if hit.rows.maximum.is_some_and(|id| id >= upper as u64) {
            return Err(invalid(
                self.location,
                "Parquet or Avro row ID exceeds snapshot allocation",
            ));
        }
        Ok(Some(Arc::new(hit.rows)))
    }

    pub(super) async fn save(&self, key: [u8; 32], rows: Arc<Rows>) {
        let Some(data) = self.data.version().map(str::to_owned) else {
            return;
        };
        let puffin = match self.vector {
            None => None,
            Some((source, _)) => {
                let Some(version) = source.version() else {
                    return;
                };
                Some(version.to_owned())
            }
        };
        if rows.weight() > 4 << 20 {
            return;
        }
        let _ = self
            .cache
            .run(move |db| {
                if let Some(db) = db {
                    manifest_cache::save(
                        db,
                        &key,
                        &Entry {
                            data,
                            puffin,
                            rows: rows.as_ref(),
                        },
                    );
                }
            })
            .await;
    }
}

// Roaring's portable encoding bounds the cost by compressed size even
// for dense ID ranges. The SQLite index stores a checksummed JSON payload.
pub(super) mod bitmap {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use roaring::RoaringTreemap;
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(map: &RoaringTreemap, out: S) -> Result<S::Ok, S::Error> {
        let mut bytes = Vec::with_capacity(map.serialized_size());
        map.serialize_into(&mut bytes)
            .map_err(serde::ser::Error::custom)?;
        out.serialize_str(&STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>, T: From<RoaringTreemap>>(
        input: D,
    ) -> Result<T, D::Error> {
        let encoded = <&str>::deserialize(input)?;
        let bytes = STANDARD.decode(encoded).map_err(D::Error::custom)?;
        let mut rest = &bytes[..];
        let map = RoaringTreemap::deserialize_from(&mut rest).map_err(D::Error::custom)?;
        if !rest.is_empty() {
            return Err(D::Error::custom("excess Iceberg bitmap bytes"));
        }
        Ok(T::from(map))
    }
}
