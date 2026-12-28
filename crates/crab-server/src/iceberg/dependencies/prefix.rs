//! Fold an unchanged v2 history once. The receipt covers Avro interpretation
//! only. A current data inventory remains mandatory on every publication.
use super::*;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Prefix {
    pub count: usize,
    digest: [u8; 32],
    pages: Vec<[u8; 32]>,
    tail: Page,
    #[serde(skip)]
    retained: Page,
}

// Small histories fit in the root. Larger ones keep the last partial page
// inline, so an append can reuse unchanged full pages.
const PAGE_SIZE: usize = 512;
const MAX_ENTRIES: usize = 16_384;

#[derive(Clone, Default, Serialize, Deserialize)]
struct Page {
    versions: Vec<(String, u64, String)>,
    manifests: BTreeMap<String, Manifest>,
    files: Files,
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
                cache.enabled()
                    && table.format_version == 2
                    && (1..=MAX_ENTRIES).contains(&table.snapshots.len())
            })
        else {
            return Ok((None, Self::default()));
        };
        let id = manifest_cache::key(
            b"v2-history-pages-v1",
            (repository, target, root, prefix.as_ref()),
        )
        .ok();
        let Ok(Some(receipt)) = cache.run(move |db| Self::restore(db?, &id?)).await else {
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
        let valid = stream::iter(&receipt.retained.versions)
            .map(|(path, size, version)| async move {
                let object = key(repository, layout, root, path)?;
                let current = layout
                    .store()
                    .head(&object)
                    .await
                    .map_err(|e| load_error(path, e))?;
                Ok::<_, CatalogError>(
                    current.size == *size && current.version.as_ref() == Some(version),
                )
            })
            .buffer_unordered(HEAD_CONCURRENCY)
            .try_all(std::future::ready)
            .await?;
        if !valid {
            return Ok((id, Self::default()));
        }
        // Even a suffix that only reuses old manifests can exceed the
        // receipt budget. Use the verified prefix without extending it.
        let total =
            table.snapshots.len() + receipt.retained.manifests.len() + receipt.retained.files.len();
        Ok((id.filter(|_| total <= MAX_ENTRIES), receipt))
    }

    pub fn take_inventory(&mut self) -> (Files, BTreeMap<String, Manifest>) {
        let retained = std::mem::take(&mut self.retained);
        (retained.files, retained.manifests)
    }

    fn restore(db: &rusqlite::Connection, id: &[u8; 32]) -> Option<Self> {
        let mut receipt: Self = manifest_cache::lookup(db, id)?;
        // Keep the inline tail for the next append. Full pages are read for
        // verification but never serialized again, even if new paths sort first.
        receipt.retained = receipt.tail.clone();
        for key in &receipt.pages {
            // Missing or damaged pages invalidate the entire prefix.
            let page: Page = manifest_cache::lookup(db, key)?;
            receipt.retained.versions.extend(page.versions);
            receipt.retained.files.extend(page.files);
            receipt.retained.manifests.extend(page.manifests);
        }
        Some(receipt)
    }

    fn persist(mut self, db: &mut rusqlite::Connection, id: &[u8; 32]) {
        if self.tail.versions.len() <= PAGE_SIZE
            && self.tail.files.len() <= PAGE_SIZE
            && self.tail.manifests.len() <= PAGE_SIZE
        {
            manifest_cache::save(db, id, &self);
            return;
        }
        let mut versions = self.tail.versions.into_iter();
        let mut files = self.tail.files.into_iter();
        let mut manifests = self.tail.manifests.into_iter();
        while versions.len().max(files.len()).max(manifests.len()) > PAGE_SIZE {
            let page = Page {
                versions: versions.by_ref().take(PAGE_SIZE).collect(),
                files: files.by_ref().take(PAGE_SIZE).collect(),
                manifests: manifests.by_ref().take(PAGE_SIZE).collect(),
            };
            let Ok(key) = manifest_cache::key(id, &page) else {
                return;
            };
            if !manifest_cache::save(db, &key, &page) {
                return;
            }
            self.pages.push(key);
        }
        self.tail = Page {
            versions: versions.collect(),
            files: files.collect(),
            manifests: manifests.collect(),
        };
        manifest_cache::save(db, id, &self);
    }

    pub fn observe(&mut self, id: &mut Option<[u8; 32]>, location: &str, refs: &mut References) {
        if id.is_some() {
            if let Some(version) = refs.version.take() {
                self.tail
                    .versions
                    .push((location.to_owned(), refs.encoded_bytes, version));
            } else {
                *id = None;
            }
        }
    }

    // Bound the optional receipt separately from publication limits. A
    // reference already in the inventory still gets its size checked by insert.
    pub fn extend(
        &mut self,
        path: &str,
        descriptor: Manifest,
        descriptors: usize,
        files: &Files,
        additions: &Files,
    ) -> bool {
        let mut total = descriptors + files.len();
        if total > MAX_ENTRIES {
            return false;
        }
        self.tail.manifests.insert(path.to_owned(), descriptor);
        for (path, &size) in additions {
            if files.contains_key(path) {
                continue;
            }
            total += 1;
            if total > MAX_ENTRIES {
                return false;
            }
            self.tail.files.insert(path.clone(), size);
        }
        true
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
                    self.persist(db, &id);
                }
            })
            .await;
    }
}
