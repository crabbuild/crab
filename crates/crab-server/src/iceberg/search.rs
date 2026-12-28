//! Incremental, disposable name indexes over immutable catalog trees.
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, PoisonError},
};

use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

use super::{
    CatalogError, Failure, Namespace, Reader,
    pagination::{Item, Token},
};

const INDEXES: usize = 4;
const INDEX_BYTES: usize = 8 * 1024 * 1024;
const BUILD_PAGES: usize = 8;
pub(super) const PAGE_SIZE: usize = 100;

type Key = (Uuid, String);
type Slot = Arc<AsyncMutex<Index>>;

#[derive(Default)]
pub(super) struct Catalogs(Mutex<VecDeque<(Key, Slot)>>);

impl Catalogs {
    pub(super) fn acquire(&self, repo: Uuid, commit: &str) -> Result<Slot, CatalogError> {
        let mut entries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let key = (repo, commit.to_owned());
        let existing = entries.iter().position(|(id, _)| id == &key);
        let slot = if let Some((_, slot)) = existing.and_then(|i| entries.remove(i)) {
            slot
        } else {
            // Never evict an active builder. Two copies would break the memory bound.
            if entries.len() == INDEXES {
                let free = entries
                    .iter()
                    .position(|(_, slot)| Arc::strong_count(slot) == 1)
                    .ok_or_else(|| {
                        CatalogError::Unavailable("Table search is busy. Retry shortly.".into())
                    })?;
                entries.remove(free);
            }
            Arc::new(AsyncMutex::new(Index::default()))
        };
        entries.push_back((key, Arc::clone(&slot)));
        Ok(slot)
    }
}

pub(super) struct Index {
    pending: VecDeque<Option<Namespace>>,
    next: Option<Token>,
    pages: Vec<Box<[String]>>,
    bytes: usize,
}

impl Default for Index {
    fn default() -> Self {
        Self {
            pending: VecDeque::from([None]),
            next: None,
            pages: Vec::new(),
            bytes: 0,
        }
    }
}

impl Index {
    // Only advance the frontier after a complete page. Cancellation, a failed
    // marker read or a retry cannot skip a folder or duplicate its entries.
    async fn extend(&mut self, reader: &Reader) -> Result<(), Failure> {
        let Some(parent) = self.pending.front() else {
            return Ok(());
        };
        let (items, next) = reader
            .catalog_page(parent.as_ref(), self.next.as_ref())
            .await?;
        let mut names = Vec::new();
        let mut children = Vec::new();
        let mut bytes = size_of::<Box<[String]>>();
        for item in items {
            match item {
                Item::Namespace(child) => {
                    bytes += size_of::<Namespace>()
                        + child
                            .levels()
                            .iter()
                            .map(|s| size_of::<String>() + s.capacity())
                            .sum::<usize>();
                    children.push(Some(child));
                }
                Item::Table(table) => {
                    let name = table.to_string();
                    bytes += size_of::<String>() + name.capacity();
                    names.push(name);
                }
            }
        }
        if self.bytes + bytes > INDEX_BYTES {
            return Err(CatalogError::BadRequest(
                "This catalog exceeds the search index limit. Browse an individual namespace."
                    .into(),
            )
            .into());
        }
        self.bytes += bytes;
        self.pages.push(names.into_boxed_slice());
        self.next = next;
        if self.next.is_none() {
            self.pending.pop_front();
        }
        self.pending.extend(children);
        Ok(())
    }

    pub(super) async fn find(
        &mut self,
        reader: &Reader,
        query: &str,
        mut offset: usize,
        limit: usize,
    ) -> Result<(Vec<String>, Option<usize>), Failure> {
        let end = self.pages.len() + BUILD_PAGES;
        let mut matches = Vec::new();
        loop {
            // Each catalog page owns a fixed range even when it contains only
            // namespaces. An empty partial page still gets a distinct cursor.
            let page = offset / PAGE_SIZE;
            if page > self.pages.len()
                || (page == self.pages.len() && !offset.is_multiple_of(PAGE_SIZE))
            {
                return Err(CatalogError::BadRequest(
                    "Search index expired. Restart the search.".into(),
                )
                .into());
            }
            if page == self.pages.len() {
                if self.pending.is_empty() {
                    return Ok((matches, None));
                }
                if page == end || matches.len() == limit {
                    return Ok((matches, Some(offset)));
                }
                self.extend(reader).await?;
            }
            for (i, name) in self.pages[page].iter().enumerate().skip(offset % PAGE_SIZE) {
                if name.contains(query) {
                    if matches.len() == limit {
                        return Ok((matches, Some(page * PAGE_SIZE + i)));
                    }
                    matches.push(name.clone());
                }
            }
            offset = (page + 1) * PAGE_SIZE;
        }
    }
}
