use super::*;
use crab_metadata::git_visibility::GitVisibilityIndex;

impl Prepared {
    /// Upload artifacts for one captured capsule-protocol repository view.
    ///
    /// Direct publishers hold ref leases and GC fences from capture through
    /// commitment. Protected callers stage candidates; their service revalidates
    /// the root and dependencies under its own leases before canonical promotion.
    /// Xet uploads precede Git visibility; per-ref CAS retains the captured root.
    pub async fn upload_capsule(
        &self,
        view: &crab_read::capsule_protocol::CapsuleRepositoryView,
        limits: crab_read::dependency_proof::DependencyProofLimits,
        cancel: &CancellationToken,
    ) -> Result<CapsuleArtifacts> {
        self.upload_bound_capsule(view, None, limits, cancel).await
    }

    /// Prepare a ref publication using verified pointer bindings from an authorized source.
    ///
    /// The source prefix names another repository in this origin store and shared
    /// content namespace. The caller authorizes access to it and holds the
    /// destination ref leases and shared GC fence through commitment. Only the
    /// dependency closure of missing Git pointer bindings is published with the refs.
    pub async fn upload_capsule_from_shared_source(
        &self,
        view: &crab_read::capsule_protocol::CapsuleRepositoryView,
        source_prefix: &str,
        source_view: &crab_read::capsule_protocol::CapsuleRepositoryView,
        limits: crab_read::dependency_proof::DependencyProofLimits,
        cancel: &CancellationToken,
    ) -> Result<CapsuleArtifacts> {
        if self.content.is_some()
            || source_prefix == self.layout.repo_prefix()
            || self.layout.store().staging_write_prefix().is_some()
        {
            return Err(Error::Request(
                "Shared content requires direct publication from a separate repository",
            ));
        }
        self.upload_bound_capsule(view, Some((source_prefix, source_view)), limits, cancel)
            .await
    }

    async fn upload_bound_capsule(
        &self,
        view: &crab_read::capsule_protocol::CapsuleRepositoryView,
        source: Option<(&str, &crab_read::capsule_protocol::CapsuleRepositoryView)>,
        limits: crab_read::dependency_proof::DependencyProofLimits,
        cancel: &CancellationToken,
    ) -> Result<CapsuleArtifacts> {
        view.root().root().require_current_format()?;
        let started = Instant::now();
        let repository_refs = self
            .repository
            .refs()
            .entries
            .iter()
            .map(|reference| (reference.name.clone(), reference.target.to_string()))
            .collect::<BTreeMap<_, _>>();
        if repository_refs != *view.refs()
            || self.repository.generation() != view.root().root().generation()
        {
            return Err(Error::Request(
                "Capsule view differs from the prepared repository version",
            ));
        }
        if self.plan.pointers().len() > limits.max_dependencies {
            return Err(Error::Dependency(Box::new(
                crab_read::dependency_proof::DependencyProofError::Limit("pointer count"),
            )));
        }
        let lookup = view.pointer_catalog_lookup(
            &self.layout,
            crab_metadata::capsule_protocol::MAX_CATALOG_BYTES,
        )?;
        let blobs = self
            .plan
            .pointers()
            .iter()
            .filter(|dependency| matches!(dependency.pointer, crab_git::PointerKind::Crab(_)))
            .map(|dependency| dependency.blob.to_string())
            .collect::<Vec<_>>();
        let literals = lookup.literals(self.layout.store(), &blobs).await?;
        let hashes = self
            .plan
            .pointers()
            .iter()
            .filter(|dependency| !literals.contains_key(&dependency.blob.to_string()))
            .filter_map(|dependency| match &dependency.pointer {
                crab_git::pointer_detect::PointerKind::Crab(pointer) => {
                    Some(crab_xet::hash::MerkleHash::from(pointer.file_hash).hex())
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        // Ordinary Git and LFS-only changes need no Xet catalog pages. Selected
        // Crab pointers retain complete authenticated shard/xorb closure checks.
        let mut base_catalog = if hashes.is_empty() {
            PointerCatalog::new()
        } else {
            lookup.files(self.layout.store(), &hashes).await?
        };
        for (oid, length) in literals {
            base_catalog.insert_literal(oid, length)?;
        }
        let mut shared_catalog = PointerCatalog::new();
        if let Some(content) = &self.content
            && !content.reused.is_empty()
        {
            if self.layout.store().staging_write_prefix().is_some() {
                return Err(Error::Request("Shared files require direct publication"));
            }
            shared_catalog = select_shared_files(&content.reused, &base_catalog, &hashes)?;
            verify_shared_objects(
                &self.layout,
                &shared_catalog,
                limits,
                tokio::time::Instant::now() + limits.max_duration,
                cancel,
            )
            .await?;
            base_catalog.apply(&shared_catalog)?;
        }
        let edits = self
            .updates
            .iter()
            .map(|update| {
                crab_metadata::capsule_protocol::CapsuleRefEdit::new(
                    update.name.clone(),
                    update.old.map(|oid| oid.to_string()),
                    update.new.map(|oid| oid.to_string()),
                    self.plan
                        .peeled()
                        .get(&update.name)
                        .map(ToString::to_string),
                )
            })
            .collect::<Vec<_>>();
        let visibility = (!self.visibility.is_empty())
            .then(|| {
                crab_metadata::capsule_protocol::CapsuleVisibilityDelta::new(
                    self.visibility.clone(),
                )
            })
            .transpose()?;
        if let Some((source_prefix, source_view)) = source {
            let missing: Vec<_> = hashes
                .into_iter()
                .filter(|hash| !base_catalog.files().contains_key(hash))
                .collect();
            let (native_catalog, rows, source_visibility) = load_shared_catalog(
                &self.layout,
                source_prefix,
                source_view,
                &missing,
                limits,
                cancel,
            )
            .await?;
            // A trusted leaf can be omitted from the incoming pointer list. Select
            // source intent by final authenticated visibility, never by pack presence.
            let captured_visibility = view.git_visibility_index().await?;
            let mut final_visibility = captured_visibility.clone();
            let transaction = crab_metadata::capsule_protocol::CapsuleTransaction::new(
                view.root().digest(),
                edits.clone(),
            )?;
            view.extend_git_visibility(&mut final_visibility, &transaction, visibility.as_ref())?;
            let selected_destination_literals = self
                .captured_literals
                .iter()
                .filter(|(oid, _)| final_visibility.contains_hex_in_any_ref(oid))
                .map(|(oid, size)| (oid.clone(), *size))
                .collect::<BTreeMap<_, _>>();
            let source_visible = selected_destination_literals
                .keys()
                .filter(|oid| source_visibility.contains_hex_in_any_ref(oid))
                .map(|oid| {
                    ObjectId::from_hex(oid.as_bytes())
                        .map_err(|_| Error::Request("destination literal identity is invalid"))
                })
                .collect::<Result<std::collections::BTreeSet<_>>>()?;
            // A metadata-aware merge must preserve both captures' intent even
            // when graph preparation omitted an already-visible Git leaf.
            crab_git::pointer_intent::verify_literal_overlap(
                &selected_destination_literals,
                &rows,
                &source_visible,
            )
            .map_err(|source| Error::Request(source.reason()))?;
            let rows = rows
                .into_iter()
                .filter(|(oid, _)| final_visibility.contains_hex_in_any_ref(oid))
                .collect::<BTreeMap<_, _>>();
            let destination_visible = rows
                .keys()
                .filter(|oid| captured_visibility.contains_hex_in_any_ref(oid))
                .map(|oid| {
                    ObjectId::from_hex(oid.as_bytes())
                        .map_err(|_| Error::Request("source literal identity is invalid"))
                })
                .collect::<Result<std::collections::BTreeSet<_>>>()?;
            crab_git::pointer_intent::verify_literal_overlap(
                &rows,
                &self.captured_literals,
                &destination_visible,
            )
            .map_err(|source| Error::Request(source.reason()))?;
            let dependencies = self
                .plan
                .pointers()
                .iter()
                .map(|dependency| (dependency.blob, dependency))
                .collect::<BTreeMap<_, _>>();
            shared_catalog = native_catalog;
            for (oid, size) in rows {
                let blob = ObjectId::from_hex(oid.as_bytes())
                    .map_err(|_| Error::Request("source literal identity is invalid"))?;
                let existing = self.captured_literals.get(&oid);
                let verified = dependencies.get(&blob).is_some_and(|dependency| {
                    dependency.git_size == size
                        && matches!(dependency.pointer, crab_git::PointerKind::Crab(_))
                });
                if self.managed_blobs.contains(&blob) || (!verified && existing != Some(&size)) {
                    return Err(Error::Request(
                        "source literal conflicts with destination Git intent",
                    ));
                }
                if existing.is_none() {
                    shared_catalog.insert_literal(oid, size)?;
                }
            }
            base_catalog.apply(&shared_catalog)?;
        }
        base_catalog.apply(&self.literal_intent)?;
        let prepared_files = self
            .content
            .as_ref()
            .map(|content| {
                content
                    .files
                    .iter()
                    .flat_map(|file| file.pointer_blobs().keys().copied())
                    .collect::<std::collections::BTreeSet<_>>()
            })
            .unwrap_or_default();
        // LFS bytes must exist before the shared closure proof. Protected stores
        // retain these writes in the same staged-object inventory as the capsule.
        self.upload_lfs(cancel).await?;
        // Direct publication proves freshly uploaded LFS bytes at the origin.
        // Staged bytes remain hidden; the protected service repeats full proof
        // during promotion before it can make refs visible.
        let prepared_lfs = self
            .content
            .as_ref()
            .filter(|_| self.layout.store().staging_write_prefix().is_some())
            .map(|content| {
                content
                    .lfs
                    .iter()
                    .map(|object| object.protocol_hash)
                    .collect::<std::collections::BTreeSet<_>>()
            })
            .unwrap_or_default();
        crab_read::dependency_proof::verify_capsule_dependencies_except_prepared(
            &self.layout,
            &base_catalog,
            self.plan.pointers(),
            &prepared_files,
            &prepared_lfs,
            limits,
            cancel,
        )
        .await
        .map_err(|error| Error::Dependency(Box::new(error)))?;

        let (local_delta, origins) = match &self.content {
            Some(content) => {
                upload_capsule_content(&self.layout, &lookup, base_catalog, content, cancel).await?
            }
            None => (PointerCatalog::new(), HashMap::new()),
        };
        // Reused shard/xorb dependencies belong to the captured base, not this
        // publication delta. Merge literal evidence without requiring them twice.
        let mut delta =
            crab_metadata::capsule_protocol::PointerCatalogAssembly::new(shared_catalog);
        delta.apply(&local_delta)?;
        delta.apply(&self.literal_intent)?;
        let pointer_delta = delta.finish_delta()?;
        let mut packs = Vec::new();
        if let Some(pack) = &self.pack {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let body = match pack.body() {
                ScratchBody::Memory(bytes) => bytes.clone(),
                ScratchBody::File(path) => tokio::fs::read(path).await?.into(),
            };
            let external_delta_bases = pack
                .external_delta_bases()
                .iter()
                .map(ToString::to_string)
                .collect();
            packs.push(
                crab_metadata::capsule_protocol::CapsuleGitPack::new_with_external_delta_bases(
                    body,
                    pack.index().clone(),
                    pack.reverse_index().clone(),
                    pack.kinds().clone(),
                    pack.git_sha1().to_string(),
                    u64::from(pack.object_count()),
                    external_delta_bases,
                )?,
            );
        }
        let mut sections = Vec::with_capacity(1);
        if let Some(visibility) = visibility {
            sections.push(crab_metadata::capsule_protocol::CapsuleSection::new(
                crab_metadata::capsule_protocol::CapsuleSectionKind::VisibilityDelta,
                visibility.encode()?,
            ));
        }
        let changes_namespace = edits
            .iter()
            .any(|edit| edit.expected_old().is_none() != edit.new_oid().is_none());
        tracing::info!(
            phase = "capsule_input",
            packs = packs.len(),
            elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
            "Git receive phase completed"
        );
        Ok(CapsuleArtifacts {
            attempt: None,
            layout: self.layout.clone(),
            base: view.root_snapshot().clone(),
            edits,
            packs,
            sections,
            pointer_delta,
            origins,
            changes_namespace,
            lenders: self.lenders.clone(),
        })
    }
}

fn select_shared_files(
    available: &PointerCatalog,
    base: &PointerCatalog,
    hashes: &[String],
) -> Result<PointerCatalog> {
    let mut selected = PointerCatalog::new();
    for hash in hashes
        .iter()
        .filter(|hash| !base.files().contains_key(*hash))
    {
        let Some(file) = available.files().get(hash) else {
            continue;
        };
        let shard_hash = file.shard_hash();
        let shard = available
            .shards()
            .get(shard_hash)
            .ok_or_else(|| Error::Content("shared file shard is missing".into()))?;
        selected.insert_file(hash, file.clone())?;
        selected.insert_shard(shard_hash, shard.clone())?;
        for hash in shard.xorb_hashes() {
            let xorb = available
                .xorbs()
                .get(hash)
                .ok_or_else(|| Error::Content("shared shard xorb is missing".into()))?;
            selected.insert_xorb(hash, xorb.clone())?;
        }
    }
    Ok(selected)
}

async fn load_shared_catalog(
    destination: &crab_storage::StoreLayout<crab_storage::Store>,
    source_prefix: &str,
    source_view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    files: &[String],
    limits: crab_read::dependency_proof::DependencyProofLimits,
    cancel: &CancellationToken,
) -> Result<(PointerCatalog, BTreeMap<String, u64>, GitVisibilityIndex)> {
    use crab_coordination::{DEFAULT_GC_FENCE_TTL, GcFenceHeartbeat, GcFenceLease};
    use crab_read::dependency_proof::DependencyProofError;

    // The source contributes metadata. Use the same origin and GC namespace
    // for both lookups so a source descriptor cannot redirect payload reads.
    let source = crab_storage::StoreLayout::with_global_prefix(
        destination.store().clone(),
        source_prefix.to_owned(),
        destination.global_prefix().to_owned(),
    );
    let deadline = tokio::time::Instant::now() + limits.max_duration;
    let capture_cancel = cancel.child_token();
    let fence = GcFenceLease::acquire_writer(
        source.store().inner(),
        source.repo_prefix(),
        DEFAULT_GC_FENCE_TTL,
    )
    .await
    .map_err(crab_write::WriteError::from)?;
    let heartbeat =
        GcFenceHeartbeat::spawn(&fence, capture_cancel.clone(), DEFAULT_GC_FENCE_TTL / 3);
    let capture = async {
        let lookup = source_view
            .pointer_catalog_lookup(&source, crab_metadata::capsule_protocol::MAX_CATALOG_BYTES)?;
        let catalog = lookup.files(source.store(), files).await?;
        let literals = lookup.all_literals(source.store()).await?;
        let visibility = source_view.git_visibility_index().await?;
        Ok::<_, Error>((catalog, literals, visibility))
    };
    // Source catalog pages are repository-local. After materializing them,
    // the destination's shared GC fence protects all imported payloads.
    let captured = tokio::select! {
        biased;
        () = capture_cancel.cancelled() => Err(Error::Cancelled),
        result = tokio::time::timeout_at(deadline, capture) => match result {
            Ok(result) => result,
            Err(_) => Err(Error::Dependency(Box::new(DependencyProofError::Deadline))),
        },
    };
    heartbeat.stop().await;
    if let Err(error) = fence.release().await {
        tracing::warn!(%error, "shared content catalog capture fence release failed");
    }
    if capture_cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let (catalog, literals, visibility) = captured?;
    verify_shared_objects(destination, &catalog, limits, deadline, cancel).await?;
    Ok((catalog, literals, visibility))
}

async fn verify_shared_objects(
    destination: &crab_storage::StoreLayout<crab_storage::Store>,
    catalog: &PointerCatalog,
    limits: crab_read::dependency_proof::DependencyProofLimits,
    deadline: tokio::time::Instant,
    cancel: &CancellationToken,
) -> Result<()> {
    use crab_read::dependency_proof::DependencyProofError;

    if catalog
        .shards()
        .values()
        .any(|shard| shard.encoded_size() > limits.content.max_shard_bytes)
        || catalog
            .xorbs()
            .values()
            .any(|xorb| xorb.encoded_size() > limits.content.max_xorb_bytes)
    {
        return Err(Error::Dependency(Box::new(DependencyProofError::Limit(
            "shared content object bytes",
        ))));
    }
    // A shard can reference xorbs beyond a selected file recipe. Verify
    // every descriptor that the destination will retain as a GC root.
    let verify = crab_read::verify_capsule_pointer_catalog_objects(destination, catalog);
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(Error::Cancelled),
        result = tokio::time::timeout_at(deadline, verify) => {
            result.map_err(|_| Error::Dependency(Box::new(DependencyProofError::Deadline)))??;
            Ok(())
        },
    }
}

impl CapsuleArtifacts {
    /// The refs whose current tips the evidence of other refs builds on.
    pub fn lenders(&self) -> impl Iterator<Item = (&str, &str)> {
        let lenders = self.lenders.iter();
        lenders.map(|(name, lender)| (name.as_str(), lender.as_str()))
    }

    /// Nothing but a log keeps another ref's tip while a publication builds on it.
    fn require_own_evidence(&self) -> Result<()> {
        if self.lenders.is_empty() {
            return Ok(());
        }
        Err(Error::Request(
            "evidence that builds on another ref requires a publication log",
        ))
    }

    /// Bind these artifacts to a fresh attempt at a stable publication plan.
    ///
    /// The caller may reserve evidence for this exact attempt before commit.
    pub fn bind_plan_attempt(
        &mut self,
        plan_id: &str,
    ) -> Result<crab_metadata::capsule_protocol::CapsuleTransaction> {
        if self.attempt.is_some() {
            return Err(Error::Request(
                "Artifacts already have a publication attempt",
            ));
        }
        let attempt = crab_metadata::capsule_protocol::CapsuleTransaction::for_plan_attempt(
            self.base.record().digest(),
            plan_id,
            self.edits.clone(),
        )?;
        self.attempt = Some(attempt.clone());
        Ok(attempt)
    }

    async fn encode(
        &mut self,
        plan_id: Option<&str>,
    ) -> Result<(
        crab_metadata::capsule_protocol::CapsuleTransaction,
        crab_metadata::capsule_protocol::Capsule,
    )> {
        let transaction = match (self.attempt.take(), plan_id) {
            (Some(attempt), plan_id) if attempt.plan_id() == plan_id => attempt,
            (Some(_), _) => {
                return Err(Error::Request("Publication plan differs from its attempt"));
            }
            (None, Some(plan_id)) => crab_metadata::capsule_protocol::CapsuleTransaction::for_plan(
                self.base.record().digest(),
                plan_id,
                self.edits.clone(),
            )?,
            (None, None) => crab_metadata::capsule_protocol::CapsuleTransaction::new(
                self.base.record().digest(),
                self.edits.clone(),
            )?,
        };
        let transaction_id = transaction.id()?;
        let started = Instant::now();
        let mut sections = std::mem::take(&mut self.sections);
        if !self.pointer_delta.is_empty() {
            sections.insert(
                0,
                crab_metadata::capsule_protocol::CapsuleSection::new(
                    crab_metadata::capsule_protocol::CapsuleSectionKind::CatalogDelta,
                    self.pointer_delta.encode_delta()?,
                ),
            );
        }
        let encoding_transaction = transaction.clone();
        let packs = std::mem::take(&mut self.packs);
        let bytes = packs.iter().map(|pack| pack.pack_size()).sum::<u64>()
            + sections.iter().map(|section| section.length()).sum::<u64>();
        let build = move || {
            crab_metadata::capsule_protocol::Capsule::build(&encoding_transaction, packs, sections)
        };
        // Capsule encoding hashes complete packs. Unless they are small, it must not
        // occupy the executor that renews the caller's ref and runtime leases.
        let capsule = if bytes < crab_write::capsule_protocol::INLINE_BYTES {
            build()?
        } else {
            tokio::task::spawn_blocking(build).await??
        };
        tracing::info!(
            phase = "capsule_encode",
            %transaction_id,
            bytes = capsule.bytes().len(),
            elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
            "Git receive phase completed"
        );
        Ok((transaction, capsule))
    }

    /// Stage one native capsule for server-authorized protected publication.
    ///
    /// This uploads immutable inputs only. The protected service verifies the
    /// exact root, ref edits and complete closure before making refs visible.
    pub async fn stage_protected_plan(
        mut self,
        push_id: &str,
        upload_prefix: &str,
        ref_updates: Vec<crab_auth::PushRefUpdate>,
        cancel: &CancellationToken,
    ) -> Result<crate::protected::ProtectedCapsulePushPlan> {
        self.require_own_evidence()?;
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let expected = self
            .edits
            .iter()
            .map(|edit| {
                Ok(crab_auth::PushRefUpdate {
                    ref_name: edit.ref_name().to_owned(),
                    old_oid: edit.expected_old().map(str::to_owned),
                    new_oid: edit
                        .new_oid()
                        .ok_or(Error::Request(
                            "protected publication does not support ref deletion",
                        ))?
                        .to_owned(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        if expected != ref_updates {
            return Err(Error::Request(
                "protected authorization differs from prepared ref edits",
            ));
        }
        let (transaction, capsule) = self.encode(None).await?;
        let run = crab_write::capsule_protocol::capsule_leaf_run(capsule)?;
        let store = self.layout.store();
        store
            .put(&self.layout.capsule_path(run.hash()), run.bytes().clone())
            .await?;
        let staged_objects = store.flush_staged_writes(16).await?;
        let plan = crate::protected::ProtectedCapsulePushPlan {
            schema_version: crate::protected::PROTECTED_CAPSULE_PUSH_PLAN_SCHEMA_VERSION,
            repo_prefix: self.layout.repo_prefix().to_owned(),
            push_id: push_id.to_owned(),
            upload_prefix: upload_prefix.to_owned(),
            base_root_digest: transaction.base_root_digest().to_owned(),
            transaction_id: transaction.id()?,
            run_hash: run.hash().to_owned(),
            run_size: run.bytes().len() as u64,
            ref_updates,
            staged_objects,
        };
        let body = Bytes::from(serde_json::to_vec_pretty(&plan).map_err(Error::Serialization)?);
        let size = body.len() as u64;
        let path = object_store::path::Path::from(format!(
            "{}/push-plan.json",
            upload_prefix.trim_matches('/')
        ));
        store.put_exact(&path, body).await?;
        store.flush_staging_object(&path, size).await?;
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        Ok(plan)
    }

    /// Commit through independently mutable ref heads and one capsule authority.
    ///
    /// Revalidate authorization and repository policy immediately before this
    /// call. The caller must retain its original ref leases and GC fences until
    /// the returned outcome is known and all lease cleanup has completed.
    pub async fn commit(
        self,
        plan_id: Option<&str>,
        namespace_ttl: Duration,
        cancel: &CancellationToken,
    ) -> Result<CapsuleCommitOutcome> {
        self.commit_authorized(plan_id, namespace_ttl, cancel, None)
            .await
    }

    /// Commit under the caller's durable authorization before provider visibility.
    pub async fn commit_authorized(
        mut self,
        plan_id: Option<&str>,
        namespace_ttl: Duration,
        cancel: &CancellationToken,
        authority: Option<crab_write::capsule_protocol::PublicationAuthority<'_>>,
    ) -> Result<CapsuleCommitOutcome> {
        self.require_own_evidence()?;
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let (transaction, capsule) = self.encode(plan_id).await?;
        let transaction_id = transaction.id()?;
        let publish = if self.changes_namespace {
            let ref_names = transaction
                .edits()
                .iter()
                .map(|edit| edit.ref_name().to_owned())
                .collect::<Vec<_>>();
            let layout = self.layout.clone();
            let commit_layout = layout.clone();
            let base = self.base.clone();
            crab_write::with_ref_namespaces(
                layout.store(),
                &layout,
                &ref_names,
                namespace_ttl,
                cancel,
                move |scoped| async move {
                    if scoped.is_cancelled() {
                        return Err(crab_write::WriteError::Cancelled);
                    }
                    crab_write::capsule_protocol::validate_ref_namespace(
                        &commit_layout,
                        base.record().root(),
                        transaction.edits(),
                    )
                    .await?;
                    let prepared = crab_write::capsule_protocol::prepare_publication(
                        &commit_layout,
                        base,
                        &transaction,
                        capsule,
                    )
                    .await?;
                    // Namespace renewal joins caller cancellation. Recheck that
                    // scoped token after preparation, then drain visibility.
                    if scoped.is_cancelled() {
                        return Err(crab_write::WriteError::Cancelled);
                    }
                    crab_write::capsule_protocol::publish_prepared_authorized(
                        &commit_layout,
                        prepared,
                        authority,
                    )
                    .await
                },
            )
            .await
        } else {
            let prepared = crab_write::capsule_protocol::prepare_publication(
                &self.layout,
                self.base.clone(),
                &transaction,
                capsule,
            )
            .await;
            match prepared {
                Ok(_) if cancel.is_cancelled() => Err(crab_write::WriteError::Cancelled),
                Ok(prepared) => {
                    crab_write::capsule_protocol::publish_prepared_authorized(
                        &self.layout,
                        prepared,
                        authority,
                    )
                    .await
                }
                Err(error) => Err(error),
            }
        };
        self.finish_publication(transaction_id, publish.map(drop), cancel)
            .await
    }

    /// Hand off one prepared branch move while retaining the caller's publication leases.
    pub async fn commit_group_member<Fut>(
        mut self,
        recent: &crab_metadata::capsule_protocol::CommittedActivations,
        plan_id: &str,
        cancel: &CancellationToken,
        publish: impl FnOnce(crab_write::capsule_protocol::PreparedCapsulePublication) -> Fut,
    ) -> Result<CapsuleCommitOutcome>
    where
        Fut: Future<Output = crab_write::Result<()>>,
    {
        self.require_own_evidence()?;
        if self.changes_namespace || cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let (transaction, capsule) = self.encode(Some(plan_id)).await?;
        let transaction_id = transaction.id()?;
        let prepared = crab_write::capsule_protocol::prepare_group_member(
            &self.layout,
            recent,
            self.base.clone(),
            &transaction,
            capsule,
        )
        .await?;
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let result = publish(prepared).await;
        self.finish_publication(transaction_id, result, cancel)
            .await
    }

    /// Commit ref edits through the caller's durable log, before any origin write.
    ///
    /// `current` holds the committed heads that the log owner shows for the edited
    /// refs. `append` makes the publication durable or rejects it, and keeps the leaf
    /// bytes readable until they are installed. It must reject a new ref whose name
    /// conflicts with one that the log shows by then. The caller retains its GC
    /// protection until the origin has the publication.
    pub async fn commit_logged<Fut>(
        mut self,
        plan_id: &str,
        current: &BTreeMap<String, crab_metadata::capsule_protocol::CapsuleRefHead>,
        cancel: &CancellationToken,
        append: impl FnOnce(
            crab_metadata::capsule_protocol::CapsuleTransaction,
            crab_write::capsule_protocol::LoggedPublication,
        ) -> Fut,
    ) -> Result<CapsuleCommitOutcome>
    where
        Fut: Future<Output = crab_write::Result<()>>,
    {
        let (transaction, capsule) = self.encode(Some(plan_id)).await?;
        let transaction_id = transaction.id()?;
        let logged = crab_write::capsule_protocol::prepare_logged(
            &self.layout,
            &self.base,
            &transaction,
            capsule,
            current,
            &self.lenders,
        )
        .await?;
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let result = append(transaction, logged).await;
        self.finish_publication(transaction_id, result, cancel)
            .await
    }

    async fn finish_publication(
        self,
        transaction_id: String,
        publish: crab_write::Result<()>,
        cancel: &CancellationToken,
    ) -> Result<CapsuleCommitOutcome> {
        match publish {
            Ok(_) => {
                // Ref visibility owns the payload before hints become discoverable.
                // Failed hint maintenance cannot reject an already committed Git push.
                if let Err(error) = crab_metadata::capsule_protocol::write_capsule_chunk_candidates(
                    &self.layout,
                    &self.pointer_delta,
                    &self.origins,
                    &|| cancel.is_cancelled(),
                )
                .await
                {
                    tracing::warn!(%error, "capsule committed; chunk candidate index needs repair");
                }
                Ok(CapsuleCommitOutcome::Committed { transaction_id })
            }
            Err(
                error @ (crab_write::WriteError::CapsuleCommitUncertain { .. }
                | crab_write::WriteError::PublicationAuthority(_)),
            ) => Ok(CapsuleCommitOutcome::Indeterminate {
                transaction_id,
                source: Box::new(error),
            }),
            Err(error) => Err(error.into()),
        }
    }
}

async fn upload_capsule_content(
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    lookup: &PointerCatalogLookup,
    mut base: PointerCatalog,
    content: &PreparedContent,
    cancel: &CancellationToken,
) -> Result<(
    PointerCatalog,
    HashMap<crab_xet::hash::MerkleHash, crab_metadata::receipts::OriginReceipt>,
)> {
    let local = content.pointer_catalog();
    let mut delta = PointerCatalog::new();
    let mut origins = HashMap::new();
    let mut needed_shards = std::collections::BTreeSet::new();
    for (file_hash, file) in local.files() {
        if let Some(existing) = base.files().get(file_hash) {
            if existing.size() != file.size() {
                return Err(Error::Content(format!(
                    "file {file_hash} conflicts with the captured pointer catalog"
                )));
            }
            continue;
        }
        needed_shards.insert(file.shard_hash().to_owned());
        delta.insert_file(file_hash.clone(), file.clone())?;
    }
    if !needed_shards.is_empty() {
        base.apply(
            &lookup
                .shards(
                    layout.store(),
                    &needed_shards.iter().cloned().collect::<Vec<_>>(),
                )
                .await?,
        )?;
    }
    let mut needed_xorbs = std::collections::BTreeSet::new();
    for shard_hash in &needed_shards {
        let shard = local
            .shards()
            .get(shard_hash)
            .ok_or_else(|| Error::Content("prepared shard catalog entry is missing".to_owned()))?;
        if let Some(existing) = base.shards().get(shard_hash) {
            if existing != shard {
                return Err(Error::Content(format!(
                    "shard {shard_hash} conflicts with the captured pointer catalog"
                )));
            }
            continue;
        }
        needed_xorbs.extend(shard.xorb_hashes().iter().cloned());
        delta.insert_shard(shard_hash.clone(), shard.clone())?;
    }
    if !needed_xorbs.is_empty() {
        base.apply(
            &lookup
                .xorbs(
                    layout.store(),
                    &needed_xorbs.iter().cloned().collect::<Vec<_>>(),
                )
                .await?,
        )?;
    }
    let xorb_artifacts = content
        .xorbs
        .iter()
        .map(|artifact| {
            (
                crab_xet::hash::MerkleHash::from(artifact.protocol_hash).hex(),
                artifact,
            )
        })
        .collect::<BTreeMap<_, _>>();
    for xorb_hash in needed_xorbs {
        let local_entry = local
            .xorbs()
            .get(&xorb_hash)
            .ok_or_else(|| Error::Content("prepared xorb catalog entry is missing".to_owned()))?;
        if let Some(existing) = base.xorbs().get(&xorb_hash) {
            if existing.chunks() != local_entry.chunks() {
                return Err(Error::Content(format!(
                    "xorb {xorb_hash} conflicts with the captured pointer catalog"
                )));
            }
            continue;
        }
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let artifact = xorb_artifacts
            .get(&xorb_hash)
            .ok_or_else(|| Error::Content("prepared xorb artifact is missing".to_owned()))?;
        let bytes = artifact
            .read_verified(crab_xet::xorb::format::MAX_XORB_SIZE as u64, cancel)
            .await?;
        let hash = crab_xet::hash::MerkleHash::from(artifact.protocol_hash);
        let path = layout.xorb_path(&hash);
        if layout.store().staging_write_prefix().is_some() {
            // A protected grant can stage candidates but cannot acknowledge a
            // canonical create or update GC roots. The service owns promotion
            // and origin receipts after validating the exact native plan.
            layout.store().put_if_absent_verified(&path, bytes).await?;
            delta.insert_xorb(xorb_hash, local_entry.clone())?;
            continue;
        }
        let payload_digest = crab_xet::xorb::parser::XorbParser::parse(bytes.clone())
            .map_err(Error::ContentFormat)?
            .payload_digest();
        let (entry, payload_digest, identity) = match layout
            .store()
            .create_or_read_immutable(&path, bytes, crab_xet::xorb::format::MAX_XORB_SIZE as u64)
            .await?
        {
            crab_storage::ImmutableCreateOutcome::Created(identity) => {
                (local_entry.clone(), payload_digest, identity)
            }
            crab_storage::ImmutableCreateOutcome::Existing {
                bytes: existing,
                identity,
            } => {
                let expected = local_entry.clone();
                let expected_hash = xorb_hash.clone();
                let (entry, payload_digest) = tokio::task::spawn_blocking(move || {
                    catalog_xorb_from_existing(&expected_hash, &expected, existing)
                })
                .await??;
                (entry, payload_digest, identity)
            }
        };
        origins.insert(
            hash,
            crab_metadata::receipts::OriginReceipt::new(
                "canonical-origin".to_owned(),
                path.to_string(),
                hash.into(),
                payload_digest,
                entry.encoded_size(),
                identity.e_tag,
                identity.version,
            ),
        );
        delta.insert_xorb(xorb_hash, entry)?;
    }
    let shard_artifacts = content
        .shards
        .iter()
        .map(|artifact| {
            (
                crab_xet::hash::MerkleHash::from(artifact.protocol_hash).hex(),
                artifact,
            )
        })
        .collect::<BTreeMap<_, _>>();
    for shard_hash in needed_shards {
        if base.shards().contains_key(&shard_hash) {
            continue;
        }
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let artifact = shard_artifacts
            .get(&shard_hash)
            .ok_or_else(|| Error::Content("prepared shard artifact is missing".to_owned()))?;
        let bytes = artifact
            .read_verified(crab_xet::shard::MAX_PUSH_SHARD_SIZE_BYTES, cancel)
            .await?;
        layout
            .store()
            .put_if_absent_verified(
                &layout.shard_path(&crab_xet::hash::MerkleHash::from(artifact.protocol_hash)),
                bytes,
            )
            .await?;
    }
    if !delta.shards().is_empty() && layout.store().staging_write_prefix().is_none() {
        crab_metadata::ref_registry::union_register_repo_shards(
            layout.store(),
            layout,
            delta.shards().keys().cloned().collect(),
        )
        .await?;
    }
    base.apply(&delta)?;
    Ok((delta, origins))
}

fn catalog_xorb_from_existing(
    xorb_hash: &str,
    local: &XorbCatalogEntry,
    bytes: Bytes,
) -> Result<(XorbCatalogEntry, [u8; 32])> {
    let parser =
        crab_xet::xorb::parser::XorbParser::parse(bytes.clone()).map_err(Error::ContentFormat)?;
    parser
        .verify_payload_digest()
        .map_err(Error::ContentFormat)?;
    parser.verify_all_chunks().map_err(Error::ContentFormat)?;
    if parser.hash().hex() != xorb_hash {
        return Err(Error::Content(
            "existing xorb has the wrong logical identity".to_owned(),
        ));
    }
    let chunks = (0..parser.num_chunks())
        .map(|index| {
            parser
                .chunk_meta(index)
                .map(|chunk| XorbChunkEntry::new(chunk.hash.hex(), chunk.uncompressed_len))
        })
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(Error::ContentFormat)?;
    if chunks != local.chunks() {
        return Err(Error::Content(
            "existing xorb has a conflicting chunk layout".to_owned(),
        ));
    }
    Ok((
        XorbCatalogEntry::new(
            bytes.len() as u64,
            blake3::hash(&bytes).to_hex().to_string(),
            chunks,
        ),
        parser.payload_digest(),
    ))
}
