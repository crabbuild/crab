//! Fold an unchanged v2 history once. The receipt covers Avro interpretation
//! only. A current data inventory remains mandatory on every publication.
use super::*;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Prefix {
    pub count: usize,
    digest: [u8; 32],
    versions: Vec<(String, u64, String)>,
    pub manifests: BTreeMap<String, Manifest>,
    pub files: Files,
}

impl Prefix {
    pub async fn open(
        repository: Uuid,
        layout: &StoreLayout<Store>,
        root: &str,
        table: &TableMetadata,
        cache: &Index,
    ) -> Result<(Option<[u8; 32]>, Self), CatalogError> {
        // V3 lineage, deletes and parent rewrites depend on the full context.
        let prefix = layout.table_path(&table.table_uuid.to_string());
        let Some(target) = layout
            .store()
            .read_prefix_target_identity(&prefix)
            .filter(|_| {
                cache.enabled() && table.format_version == 2 && !table.snapshots.is_empty()
            })
        else {
            return Ok((None, Self::default()));
        };
        let id = manifest_cache::key(b"v2-history", (target, root, prefix.as_ref())).ok();
        let Ok(Some(mut receipt)) = cache
            .run(move |db| manifest_cache::lookup::<Self>(db?, &id?))
            .await
        else {
            return Ok((id, Self::default()));
        };
        if table
            .snapshots
            .get(..receipt.count)
            .and_then(|history| manifest_cache::key(&[], history).ok())
            != Some(receipt.digest)
        {
            return Ok((id, Self::default()));
        }
        let mut checks = stream::iter(std::mem::take(&mut receipt.versions))
            .map(|(path, size, version)| async move {
                let object = key(repository, layout, root, &path)?;
                let current = layout
                    .store()
                    .head(&object)
                    .await
                    .map_err(|e| load_error(&path, e))?;
                let valid = current.size == size && current.version.as_ref() == Some(&version);
                Ok::<_, CatalogError>(valid.then_some((path, size, version)))
            })
            .buffer_unordered(HEAD_CONCURRENCY);
        while let Some(check) = checks.try_next().await? {
            let Some(version) = check else {
                return Ok((id, Self::default()));
            };
            receipt.versions.push(version);
        }
        Ok((id, receipt))
    }

    pub fn observe(&mut self, id: &mut Option<[u8; 32]>, location: &str, refs: &mut References) {
        if id.is_some() {
            if let Some(version) = refs.version.take() {
                self.versions
                    .push((location.to_owned(), refs.encoded_bytes, version));
            } else {
                *id = None;
            }
        }
    }

    pub async fn save(mut self, cache: &Index, id: [u8; 32], table: &TableMetadata) {
        self.count = table.snapshots.len();
        let Ok(digest) = manifest_cache::key(&[], &table.snapshots) else {
            return;
        };
        self.digest = digest;
        let _ = cache
            .run(move |db| {
                if let Some(db) = db {
                    manifest_cache::save(db, &id, &self);
                }
            })
            .await;
    }
}
