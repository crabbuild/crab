use super::*;

impl Authentication {
    pub(super) fn scim_path(&self, name: &str) -> Path {
        let issuer = blake3::hash(self.issuer().as_bytes());
        Path::from(format!("{}/scim/{issuer}/{name}", self.state.prefix))
    }

    pub(super) async fn scim_snapshot(&self) -> Result<(Snapshot, Option<ETag>)> {
        match self
            .state
            .store
            .get_with_etag_bounded(&self.scim_path("directory"), SNAPSHOT_BYTES as u64)
            .await
        {
            Ok((bytes, etag)) => {
                let snapshot: Snapshot =
                    serde_json::from_slice(&bytes).map_err(Error::unavailable)?;
                snapshot.validate(self.issuer())?;
                Ok((snapshot, Some(etag)))
            }
            Err(StorageError::NotFound { .. }) => {
                // A missing primary cannot adopt the old separate Group authority.
                // Explicit preparation alone consumes those original bytes.
                match self.state.store.head(&self.scim_path("groups")).await {
                    Err(StorageError::NotFound { .. }) => {}
                    Ok(_) => return Err(Error::busy()),
                    Err(error) => return Err(Error::unavailable(error)),
                }
                Ok((
                    Snapshot {
                        format: 2,
                        issuer: self.issuer().into(),
                        revision: 0,
                        phase: Phase::Ready,
                        users: BTreeMap::new(),
                        groups: BTreeMap::new(),
                        scheduler: Scheduler::default(),
                        evidence: None,
                    },
                    None,
                ))
            }
            Err(error) => Err(Error::unavailable(error)),
        }
    }

    pub(super) async fn save_scim_snapshot(
        &self,
        snapshot: &mut Snapshot,
        etag: Option<ETag>,
    ) -> Result<bool> {
        snapshot.revision = snapshot
            .revision
            .checked_add(1)
            .ok_or_else(Error::capacity)?;
        self.write_scim_snapshot(snapshot, etag).await
    }

    // ACK and preparation metadata do not spend provisioning revisions. Both
    // still validate and compare the exact canonical Snapshot ETag.
    pub(super) async fn write_scim_snapshot(
        &self,
        snapshot: &Snapshot,
        etag: Option<ETag>,
    ) -> Result<bool> {
        snapshot.validate(self.issuer())?;
        snapshot.reserve()?;
        let bytes = Bytes::from(serde_json::to_vec(snapshot).map_err(Error::unavailable)?);
        let write = match etag {
            Some(etag) => self
                .state
                .store
                .update(&self.scim_path("directory"), bytes, etag)
                .await
                .map(drop),
            None => {
                self.state
                    .store
                    .create_strict(&self.scim_path("directory"), bytes)
                    .await
            }
        };
        match write {
            Ok(()) => Ok(true),
            Err(StorageError::StateConflict { .. }) => Ok(false),
            Err(error) => Err(Error::unavailable(error)),
        }
    }
}
