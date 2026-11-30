use super::*;
use futures_util::StreamExt;
use std::collections::BTreeMap;

pub(super) async fn load_event(
    store: &CatalogStore,
    key: &str,
    cancel: &CancellationToken,
) -> Result<(AccessAudit, Bytes), CatalogError> {
    check_cancel(cancel)?;
    let suffix = key
        .strip_prefix(&format!(
            "{}/",
            crate::catalog::MEMBERSHIP_AUDIT_RELATIVE_PREFIX
        ))
        .and_then(|value| value.strip_suffix(".json"))
        .and_then(|value| value.split_once('-'))
        .ok_or(CatalogError::Invalid("Catalog audit object key is invalid"))?;
    let position = Position {
        revision: suffix
            .0
            .parse()
            .map_err(|_| CatalogError::Invalid("Catalog audit revision is invalid"))?,
        id: Uuid::parse_str(suffix.1)
            .map_err(|_| CatalogError::Invalid("Catalog audit identifier is invalid"))?,
    };
    if !position.valid(u64::MAX) || position.path() != key {
        return Err(CatalogError::Invalid(
            "Catalog audit object key is not canonical",
        ));
    }
    let (bytes, _) = store
        .root
        .store
        .get_with_etag_bounded(&store.root.path(key), crate::catalog::MAX_CATALOG_BYTES)
        .await?;
    let event: AccessAudit = serde_json::from_slice(&bytes)?;
    if !event.valid() || event.position() != position {
        return Err(CatalogError::Invalid(
            "Catalog audit object key or event is invalid",
        ));
    }
    Ok((event, bytes))
}

async fn entry(
    store: &CatalogStore,
    key: &str,
    cancel: &CancellationToken,
) -> Result<(Entry, AccessAudit), CatalogError> {
    let (event, bytes) = load_event(store, key, cancel).await?;
    if let Some(previous) = event.previous() {
        let (prior, _) = load_event(store, previous, cancel).await?;
        if prior.position().revision >= event.position().revision {
            return Err(CatalogError::Invalid(
                "Catalog audit predecessor is not earlier",
            ));
        }
    }
    for (organization, previous) in event.organizations() {
        if let Some(previous) = previous {
            let (prior, _) = load_event(store, &previous.path(), cancel).await?;
            if prior.position().revision >= event.position().revision
                || !prior
                    .organizations()
                    .any(|(owner, _)| owner == organization)
            {
                return Err(CatalogError::Invalid(
                    "Catalog organization audit predecessor differs",
                ));
            }
        }
    }
    let authority = store
        .audit_authority_record(&event, &bytes)
        .await?
        .map(|record| record.authority);
    Ok((
        Entry {
            position: event.position(),
            identity: event.actor().clone(),
            event_digest: blake3::hash(&bytes).to_hex().to_string(),
            authority,
        },
        event,
    ))
}

// Object-store listing order is unspecified. Retain only the smallest bounded
// keys after the cursor, but consume the entire stream before choosing a page.
async fn keys(
    store: &CatalogStore,
    prefix: &str,
    after: Option<&str>,
    cancel: &CancellationToken,
) -> Result<(Vec<String>, bool), CatalogError> {
    let path = store.root.path(prefix);
    let physical = format!("{}/", path);
    let mut stream = store.root.store.list_stream(&path);
    let mut selected = BTreeMap::new();
    loop {
        let item = tokio::select! {
            _ = cancel.cancelled() => return Err(CatalogError::Invalid("Catalog audit preparation was cancelled")),
            item = stream.next() => item,
        };
        let Some(item) = item else {
            break;
        };
        let object = item?;
        let full = object.location.to_string();
        let suffix = full.strip_prefix(&physical).ok_or(CatalogError::Invalid(
            "Catalog audit inventory escaped its prefix",
        ))?;
        let key = format!("{prefix}/{suffix}");
        if after.is_some_and(|after| key.as_str() <= after) {
            continue;
        }
        selected.insert(key, ());
        if selected.len() > BATCH + 1 {
            selected.pop_last();
        }
    }
    let more = selected.len() > BATCH;
    if more {
        selected.pop_last();
    }
    Ok((selected.into_keys().collect(), more))
}

pub(super) fn validate_query(query: &Query) -> Result<Kind, CatalogError> {
    let Some(cursor) = &query.after else {
        return Ok(Kind::Audits);
    };
    if let Some(key) = &cursor.key {
        let valid = match cursor.kind {
            Kind::Audits => key.starts_with(&format!(
                "{}/",
                crate::catalog::MEMBERSHIP_AUDIT_RELATIVE_PREFIX
            )),
            Kind::Authorities => key.starts_with(&format!("{}/", super::super::authority::PREFIX)),
            Kind::Heads => {
                key == "global"
                    || key
                        .strip_prefix("organization/")
                        .is_some_and(|id| Uuid::parse_str(id).is_ok_and(|id| !id.is_nil()))
            }
        };
        if !valid || key.len() > 1024 {
            return Err(CatalogError::Invalid(
                "Catalog audit preparation cursor is invalid",
            ));
        }
    }
    Ok(cursor.kind)
}

impl CatalogStore {
    pub(crate) async fn inspect_audit_preparation(
        &self,
        query: Query,
        cancel: &CancellationToken,
    ) -> Result<Frame, CatalogError> {
        tokio::select! {
            _ = cancel.cancelled() => Err(CatalogError::Invalid("Catalog audit preparation was cancelled")),
            result = self.inspect_audit_frame(query, cancel) => result,
        }
    }

    async fn inspect_audit_frame(
        &self,
        query: Query,
        cancel: &CancellationToken,
    ) -> Result<Frame, CatalogError> {
        check_cancel(cancel)?;
        let kind = validate_query(&query)?;
        let source = self.audit_source()?;
        let (document, _) = self.load_snapshot().await?;
        if document.pending_membership_audit.is_some()
            || !document.pending_membership_changes.is_empty()
        {
            return Err(CatalogError::Invalid(
                "Drain catalog access publications before audit preparation",
            ));
        }
        let catalog_digest = hash(document.as_ref())?;
        let after = query
            .after
            .as_ref()
            .and_then(|cursor| cursor.key.as_deref());
        let mut parts = Vec::with_capacity(BATCH);
        let mut entries = Vec::with_capacity(BATCH);
        let (last, more) = match kind {
            Kind::Audits | Kind::Authorities => {
                let prefix = match kind {
                    Kind::Audits => crate::catalog::MEMBERSHIP_AUDIT_RELATIVE_PREFIX,
                    Kind::Authorities => super::super::authority::PREFIX,
                    Kind::Heads => return Err(CatalogError::Conflict),
                };
                let (keys, more) = keys(self, prefix, after, cancel).await?;
                for key in &keys {
                    check_cancel(cancel)?;
                    match kind {
                        Kind::Audits => {
                            let (owner, _) = entry(self, key, cancel).await?;
                            parts.push((key.clone(), owner.event_digest.clone()));
                            entries.push(owner);
                        }
                        Kind::Authorities => {
                            let (bytes, _) = self
                                .root
                                .store
                                .get_with_etag_bounded(&self.root.path(key), 8 * 1024)
                                .await?;
                            let record: super::super::authority::Record =
                                serde_json::from_slice(&bytes)?;
                            if record.source != source
                                || *key != self.audit_authority_path(&source, record.position)
                            {
                                return Err(CatalogError::Invalid(
                                    "Catalog audit authority inventory source or key differs",
                                ));
                            }
                            let (owner, event) =
                                entry(self, &record.position.path(), cancel).await?;
                            let (raw, _) = self
                                .root
                                .store
                                .get_with_etag_bounded(
                                    &self.root.path(&record.position.path()),
                                    crate::catalog::MAX_CATALOG_BYTES,
                                )
                                .await?;
                            if self.audit_authority_record(&event, &raw).await?.as_ref()
                                != Some(&record)
                            {
                                return Err(CatalogError::Invalid(
                                    "Catalog audit authority inventory differs",
                                ));
                            }
                            parts.push((key.clone(), blake3::hash(&bytes).to_hex().to_string()));
                            entries.push(owner);
                        }
                        Kind::Heads => return Err(CatalogError::Conflict),
                    }
                }
                (keys.last().cloned(), more)
            }
            Kind::Heads => {
                let heads = document
                    .membership_audit_head
                    .iter()
                    .map(|key| ("global".to_string(), key.clone(), None))
                    .chain(document.organization_audit_heads.iter().map(
                        |(organization, position)| {
                            (
                                format!("organization/{organization}"),
                                position.path(),
                                Some(*organization),
                            )
                        },
                    ));
                let mut selected = BTreeMap::new();
                for (name, key, organization) in heads {
                    if after.is_some_and(|after| name.as_str() <= after) {
                        continue;
                    }
                    selected.insert(name, (key, organization));
                    if selected.len() > BATCH + 1 {
                        selected.pop_last();
                    }
                }
                let more = selected.len() > BATCH;
                if more {
                    selected.pop_last();
                }
                let last = selected.last_key_value().map(|(name, _)| name.clone());
                for (name, (key, organization)) in selected {
                    let (owner, event) = entry(self, &key, cancel).await?;
                    if !owner.position.valid(document.version)
                        || organization.is_some_and(|organization| {
                            !event.organizations().any(|(id, _)| id == organization)
                        })
                    {
                        return Err(CatalogError::Invalid(
                            "Catalog audit head differs from its scope",
                        ));
                    }
                    parts.push((name, hash(&(key, &owner.event_digest))?));
                    entries.push(owner);
                }
                (last, more)
            }
        };
        let next = if more {
            Some(Cursor { kind, key: last })
        } else {
            match kind {
                Kind::Audits => Some(Cursor {
                    kind: Kind::Authorities,
                    key: None,
                }),
                Kind::Authorities => Some(Cursor {
                    kind: Kind::Heads,
                    key: None,
                }),
                Kind::Heads => None,
            }
        };
        let digest = hash(&(
            "crab catalog audit source frame v1",
            &source,
            &catalog_digest,
            &query,
            parts,
            &next,
        ))?;
        check_cancel(cancel)?;
        Ok(Frame {
            source,
            catalog_digest,
            query,
            digest,
            entries,
            next,
        })
    }
}
