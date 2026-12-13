use super::*;

impl RemoteGitReader {
    pub(super) async fn read_resolved_locator(
        self: &Arc<Self>,
        session: &GitObjectLocatorSession,
        requested: gix_hash::ObjectId,
        locator: GitObjectLocator,
        max_object_bytes: u64,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<GitObject> {
        let origin = || {
            self.read_origin_locator(
                session,
                (requested, locator),
                max_object_bytes,
                None,
                budget,
                cancellation,
            )
        };
        let Some(source_size) = self
            .pack_source(&locator.pack_id)
            .and_then(RemoteGitPackSource::authenticated_object_size)
        else {
            return origin().await;
        };
        let end = self.checked_packed_entry_end(locator, budget).await?;
        let Some((path, range)) =
            self.pack_path_range(&locator.pack_id, locator.location.pack_offset, end)?
        else {
            return origin().await;
        };
        let attempt_cancel = cancellation.child_token();
        let _cancel_on_exit = attempt_cancel.clone().drop_guard();
        let store = self
            .store
            .clone()
            .with_read_admission(budget.read_admission(attempt_cancel.clone()));
        let Some(attempt) = store
            .cdn_attempt(&path)
            .filter(|edge| edge.admits(source_size, Some(range.end - range.start)))
        else {
            let object = origin().await?;
            if object.kind == gix_object::Kind::Blob {
                store.observe_verified_unlisted_git_blob(&path, requested.as_bytes());
            }
            return Ok(object);
        };
        let (object, from_edge) = attempt
            .within_deadline(async {
                let memory = self
                    .runtime
                    .reserve_bytes(usize_limit(
                        locator.location.entry_len,
                        "resident read bytes",
                    )?)
                    .await?;
                let permit = self.runtime.origin_permit(&attempt_cancel).await?;
                let bytes = tokio::select! {
                    biased;
                    () = attempt_cancel.cancelled() => return Err(Error::Cancelled),
                    result = attempt.get(source_size, Some(range)) => result?,
                };
                drop(permit);
                if let Some(bytes) = bytes {
                    // The packed header and CRC cannot authenticate a delta.
                    // Resolve its base through the pinned reader and verify the final OID.
                    observe_storage_read("range_get", bytes.len() as u64);
                    let replan = Arc::new(AtomicBool::new(false));
                    let result = self
                        .verify_edge_entry(
                            session,
                            requested,
                            locator,
                            memory.bind(bytes)?,
                            DeltaReadState {
                                max_object_bytes,
                                root_size_limit: None,
                                remaining_depth: self.limits.max_delta_depth,
                                ancestors: HashSet::new(),
                                replan: replan.clone(),
                                planned_bases: None,
                            },
                            budget,
                            &attempt_cancel,
                        )
                        .await;
                    match result {
                        Ok(object) => return Ok((object, true)),
                        Err(error)
                            if edge_entry_can_restart(
                                &error,
                                |oid| *oid == requested,
                                replan.load(Ordering::Acquire),
                            ) =>
                        {
                            tracing::warn!(
                                "CDN Git entry failed verification; reading from selected origin"
                            );
                        }
                        Err(error) => return Err(error),
                    }
                } else {
                    drop(memory);
                }
                self.read_origin_locator(
                    session,
                    (requested, locator),
                    max_object_bytes,
                    None,
                    budget,
                    &attempt_cancel,
                )
                .await
                .map(|object| (object, false))
            })
            .await?;
        if from_edge && let Some(observation) = attempt.payload_observation() {
            if object.kind == gix_object::Kind::Blob {
                observation.record_verified_git_blob(requested.as_bytes());
            } else {
                observation.record_verified();
            }
        }
        Ok(object)
    }

    async fn verify_edge_entry(
        self: &Arc<Self>,
        session: &GitObjectLocatorSession,
        requested: gix_hash::ObjectId,
        locator: GitObjectLocator,
        bytes: Bytes,
        delta: DeltaReadState,
        budget: &OperationBudget,
        cancellation: &CancellationToken,
    ) -> Result<GitObject> {
        let inflated_bytes =
            self.checked_inflated_size(requested, locator, &bytes, delta.max_object_bytes)?;
        budget
            .charge(BudgetDimension::InflatedBytes, inflated_bytes)
            .await?;
        let packed = self
            .inflate_packed_entry(
                requested,
                locator.location.pack_offset,
                bytes,
                delta.max_object_bytes,
                cancellation,
            )
            .await?;
        self.read_from_locator(
            session,
            requested,
            locator,
            Some(packed),
            delta,
            budget,
            cancellation,
        )
        .await
    }
}

pub(super) fn edge_entry_can_restart(
    error: &Error,
    from_edge: impl Fn(&gix_hash::ObjectId) -> bool,
    replan: bool,
) -> bool {
    match error {
        Error::PackedEntryCrcMismatch { oid }
        | Error::PackEntry { oid, .. }
        | Error::Inflate { oid, .. }
        | Error::InvalidInflatedEntry { oid, .. }
        | Error::InvalidDelta { oid, .. }
        | Error::ObjectIdMismatch { oid, .. } => from_edge(oid),
        Error::Corrupt {
            stage: CorruptionStage::PackEntry | CorruptionStage::Delta,
        }
        | Error::DeltaBaseNotFound { .. }
        | Error::ObjectNotFound { .. } => true,
        Error::LimitExceeded {
            limit: "delta depth",
            ..
        } => replan,
        _ => false,
    }
}

#[cfg(test)]
#[path = "edge_entry_tests.rs"]
mod tests;
