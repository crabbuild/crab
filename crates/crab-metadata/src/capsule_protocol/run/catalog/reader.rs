//! Captured run roots and exact selected logical-capsule membership.
use super::*;
use crate::pages::{PageCache, PageWork};
use crab_storage::{Store, StoreLayout};
use std::{collections::BTreeSet, sync::Arc};

#[derive(Debug, Clone)]
pub(in crate::capsule_protocol) enum CatalogOrigin {
    Pack {
        path: object_store::path::Path,
        range: std::ops::Range<u64>,
        layer: usize,
    },
    Object(Arc<crate::capsule_protocol::pointer::object::CatalogPages>),
}

pub(in crate::capsule_protocol) struct CatalogValue {
    pub origin: Arc<CatalogOrigin>,
    pub bytes: Vec<u8>,
    pub identity: Option<[u8; 32]>,
    pub rank: usize,
}

/// Authenticated catalog roots and source ranges captured from one immutable run.
///
/// Construction is restricted to verified run footers. The owning repository
/// view must retain this run against GC for the lifetime of its queries.
#[derive(Debug, Clone)]
pub struct RunCatalogSource {
    path: object_store::path::Path,
    range: std::ops::Range<u64>,
    pages: CatalogPages,
    capsules: Vec<(String, Option<std::ops::Range<u64>>)>,
}

impl RunCatalogSource {
    pub(in crate::capsule_protocol) fn retained_members(
        &self,
        ranks: &BTreeMap<String, usize>,
    ) -> (&object_store::path::Path, BTreeMap<String, u64>) {
        let members = self
            .capsules
            .iter()
            .filter_map(|(hash, range)| {
                range.as_ref()?;
                ranks.get(hash).map(|rank| (hash.clone(), *rank as u64))
            })
            .collect();
        (&self.path, members)
    }

    pub(in crate::capsule_protocol::run) fn new(
        layout: &StoreLayout<Store>,
        hash: &str,
        range: &RunSectionLocation,
        pages: CatalogPages,
        capsules: Vec<(String, Option<std::ops::Range<u64>>)>,
    ) -> Result<Self> {
        pages.validate_region(range.length, capsules.len())?;
        let end = range
            .offset
            .checked_add(pages.body_bytes)
            .ok_or_else(|| corrupt("run catalog body range overflows"))?;
        let capsules = capsules
            .into_iter()
            .zip(&pages.capsule_bodies)
            .map(|((hash, range), body)| {
                let range = match (range, body) {
                    (Some(range), Some(body)) => {
                        let end = range
                            .start
                            .checked_add(*body)
                            .filter(|end| *end <= range.end)
                            .ok_or_else(|| {
                                corrupt("run catalog source body escapes its section")
                            })?;
                        Some(range.start..end)
                    }
                    (None, None) => None,
                    _ => return Err(corrupt("run catalog source presence differs")),
                };
                Ok((hash, range))
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            path: layout.capsule_path(hash),
            range: range.offset..end,
            pages,
            capsules,
        })
    }

    pub(in crate::capsule_protocol) async fn member_xorb_keys(
        &self,
        store: &Store,
        cache: &PageCache,
        layer: usize,
        members: &BTreeSet<String>,
        work: &mut PageWork,
    ) -> Result<Vec<Vec<u8>>> {
        if !self
            .capsules
            .iter()
            .any(|(hash, range)| range.is_some() && members.contains(hash))
        {
            return Ok(Vec::new());
        }
        let Some(Some(root)) = self.pages.roots.get(2) else {
            return Ok(Vec::new());
        };
        let rows = cache
            .scan(
                store,
                &self.path,
                layer,
                self.range.clone(),
                root,
                Kind::RunCatalogXorbs,
                work,
            )
            .await?;
        let mut keys = Vec::new();
        for (key, row) in rows {
            if decode_variants(&row, self.capsules.len())?
                .iter()
                .any(|variant| {
                    variant
                        .members
                        .iter()
                        .any(|member| members.contains(&self.capsules[*member as usize].0))
                })
            {
                keys.push(key);
            }
        }
        Ok(keys)
    }

    pub(in crate::capsule_protocol) async fn literal_keys(
        &self,
        store: &Store,
        cache: &PageCache,
        layer: usize,
        ranks: &BTreeMap<String, usize>,
        work: &mut PageWork,
    ) -> Result<Vec<Vec<u8>>> {
        if !self
            .capsules
            .iter()
            .any(|(hash, _)| ranks.contains_key(hash))
        {
            return Ok(Vec::new());
        }
        let Some(Some(root)) = self.pages.roots.get(4) else {
            return Ok(Vec::new());
        };
        Ok(cache
            .scan(
                store,
                &self.path,
                layer,
                self.range.clone(),
                root,
                Kind::RunCatalogLiterals,
                work,
            )
            .await?
            .into_iter()
            .map(|(key, _)| key)
            .collect())
    }

    pub(in crate::capsule_protocol) async fn lookup(
        &self,
        store: &Store,
        cache: &PageCache,
        layer: usize,
        ranks: &BTreeMap<String, usize>,
        kind: Kind,
        keys: &[Vec<u8>],
        work: &mut PageWork,
    ) -> Result<Vec<Vec<CatalogValue>>> {
        let position = match kind {
            Kind::CatalogFiles => 0,
            Kind::CatalogShards => 1,
            Kind::CatalogXorbs => 2,
            Kind::CatalogChunks => 3,
            Kind::CatalogLiterals => 4,
            _ => return Err(corrupt("unsupported run catalog directory")),
        };
        let mut output = (0..keys.len()).map(|_| Vec::new()).collect::<Vec<_>>();
        if !self
            .capsules
            .iter()
            .any(|(hash, _)| ranks.contains_key(hash))
        {
            return Ok(output);
        }
        let Some(Some(root)) = self.pages.roots.get(position) else {
            return Ok(output);
        };
        // Verified catalog footer bounds prove absence, as in object-backed
        // catalogs. Keep this here: Git locator/graph readers require their
        // root pages even for misses, so the shared cache cannot skip them.
        if keys.iter().all(|key| {
            key.len() == KINDS[position].key_bytes() && (*key < root.first || *key > root.last)
        }) {
            return Ok(output);
        }
        let rows = cache
            .lookup(
                store,
                &self.path,
                layer,
                self.range.clone(),
                root,
                KINDS[position],
                keys,
                work,
            )
            .await?;
        for (result, row) in output.iter_mut().zip(rows) {
            let Some(row) = row else {
                continue;
            };
            for variant in decode_variants(&row, self.capsules.len())? {
                let rank = variant
                    .members
                    .iter()
                    .filter_map(|member| ranks.get(&self.capsules[*member as usize].0))
                    .max()
                    .copied();
                let Some(rank) = rank else {
                    continue;
                };
                let range = self.capsules[variant.source as usize]
                    .1
                    .clone()
                    .ok_or_else(|| corrupt("run catalog variant has no physical source"))?;
                // Membership admits logical values, not all capsules in the
                // physical run. Equal variants may reuse an unselected source.
                result.push(CatalogValue {
                    origin: Arc::new(CatalogOrigin::Pack {
                        path: self.path.clone(),
                        range,
                        layer,
                    }),
                    bytes: variant.value,
                    identity: Some(variant.identity),
                    rank,
                });
            }
        }
        Ok(output)
    }
}
