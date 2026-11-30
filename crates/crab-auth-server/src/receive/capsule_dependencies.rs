use std::collections::{BTreeMap, BTreeSet, HashMap};

use bytes::Bytes;
use crab_metadata::capsule_protocol::PointerCatalog;
use crab_storage::content_hash_from_path;
use crab_xet::hash::{MerkleHash, compute_data_hash};
use crab_xet::shard::ShardReader;
use sha2::{Digest, Sha256};

use super::{
    ProtectedCapsulePushPlan, ReceiveContext, conflict, invalid, read_verified_staged_object,
    strict_xorb_references_from_shard, validate_staged_xorb,
};
use crate::error::{AuthServerError, Result};
use crate::git_pointer_scan::ReachablePointerScan;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DependencyCopy {
    source_key: String,
    target_key: String,
    size: u64,
    digest: String,
}

pub(super) async fn select_pointer_catalog(
    view: &crab_read::capsule_protocol::CapsuleRepositoryView,
    layout: &crab_storage::StoreLayout<crab_storage::Store>,
    pointers: &mut ReachablePointerScan,
    candidate: &PointerCatalog,
    maximum: u64,
) -> Result<PointerCatalog> {
    let lookup = view.pointer_catalog_lookup(layout, maximum)?;
    let oids = pointers
        .native_blobs
        .keys()
        .cloned()
        .chain(candidate.literals().keys().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let retained = lookup.literals(layout.store(), &oids).await?;
    let visible = view
        .git_visibility_index()
        .await?
        .objects_for_refs(view.refs().keys().map(String::as_str))
        .into_iter()
        .map(gix_hash::ObjectId::Sha1)
        .collect();
    // Schema-one protected plans have no prepared Git-OID claim column. File
    // hashes cannot substitute for that authority; verify remaining recipes below.
    crab_git::pointer_intent::admit_literals(
        candidate.literals(),
        &pointers.verified_native()?,
        &retained,
        &pointers.managed_blobs,
        &visible,
        &BTreeSet::new(),
    )?;
    if pointers
        .managed_blobs
        .iter()
        .any(|oid| retained.contains_key(&oid.to_string()))
    {
        return Err(invalid(
            "literal Git blob cannot be reused as managed native content",
        ));
    }
    let mut literals = retained.clone();
    for (oid, size) in candidate.literals() {
        literals.insert(oid.clone(), *size);
    }
    pointers.select_literals(&literals)?;
    let files = pointers
        .crab_pointers
        .iter()
        .map(|pointer| MerkleHash::from(pointer.file_hash).hex())
        .chain(candidate.files().keys().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let shards = candidate
        .shards()
        .keys()
        .cloned()
        .chain(
            candidate
                .files()
                .values()
                .map(|file| file.shard_hash().to_owned()),
        )
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let xorbs = candidate
        .xorbs()
        .keys()
        .cloned()
        .chain(
            candidate
                .shards()
                .values()
                .flat_map(|shard| shard.xorb_hashes().iter().cloned()),
        )
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    // Delta references may be owned by history rather than carried by the delta.
    // Query every candidate identity too, so selected reads retain collision checks.
    let mut selected = lookup
        .dependencies(layout.store(), &files, &shards, &xorbs)
        .await
        .map_err(crab_read::ReadError::from)?;
    // Return captured authority only. New claims classify this candidate but
    // still need their own catalog delta when promoted into the private root.
    for (oid, size) in retained {
        selected.insert_literal(oid, size)?;
    }
    Ok(selected)
}

pub(super) fn source_pointer_delta(
    source: &PointerCatalog,
    candidate: &PointerCatalog,
    candidate_delta: &PointerCatalog,
    pointers: &ReachablePointerScan,
) -> Result<PointerCatalog> {
    let mut delta = PointerCatalog::new();
    for (oid, size) in candidate.literals() {
        // Explicit candidate intent must survive promotion into captured state;
        // otherwise exact retries rebuild different publication bytes.
        let changed_by_candidate = candidate_delta.literals().contains_key(oid);
        if changed_by_candidate || source.literals().get(oid) != Some(size) {
            delta.insert_literal(oid.clone(), *size)?;
        }
    }
    for pointer in &pointers.crab_pointers {
        let file_hash = MerkleHash::from(pointer.file_hash).hex();
        let changed_by_candidate = candidate_delta.files().contains_key(&file_hash);
        let selected = if changed_by_candidate {
            candidate.files().get(&file_hash)
        } else {
            source
                .files()
                .get(&file_hash)
                .or_else(|| candidate.files().get(&file_hash))
        }
        .ok_or_else(|| {
            invalid("source pointer is absent from both source and filtered catalogs")
        })?;
        if selected.size() != pointer.size {
            return Err(invalid(
                "source pointer size differs from its selected catalog",
            ));
        }
        if !changed_by_candidate && source.files().get(&file_hash) == Some(selected) {
            continue;
        }
        let shard = candidate
            .shards()
            .get(selected.shard_hash())
            .or_else(|| source.shards().get(selected.shard_hash()))
            .ok_or_else(|| invalid("selected pointer shard is absent from both catalogs"))?;
        if changed_by_candidate || !source.shards().contains_key(selected.shard_hash()) {
            for xorb_hash in shard.xorb_hashes() {
                if !changed_by_candidate && source.xorbs().contains_key(xorb_hash) {
                    continue;
                }
                let xorb = candidate.xorbs().get(xorb_hash).ok_or_else(|| {
                    invalid("selected pointer xorb is absent from the filtered catalog")
                })?;
                delta.insert_xorb(xorb_hash.clone(), xorb.clone())?;
            }
            delta.insert_shard(selected.shard_hash().to_owned(), shard.clone())?;
        }
        delta.insert_file(file_hash, selected.clone())?;
    }
    delta.encode_delta()?;
    Ok(delta)
}

pub(super) async fn verify_pointer_dependencies(
    ctx: &ReceiveContext,
    plan: &ProtectedCapsulePushPlan,
    catalog: &PointerCatalog,
    pointers: &ReachablePointerScan,
    fallback: Option<&crab_storage::StoreLayout<crab_storage::Store>>,
) -> Result<(
    BTreeSet<String>,
    Vec<DependencyCopy>,
    HashMap<MerkleHash, crab_metadata::receipts::OriginReceipt>,
)> {
    let mut referenced = BTreeSet::from([ctx
        .router()
        .capsule_path(&plan.run_hash)
        .as_ref()
        .to_owned()]);
    let mut verified_shards = BTreeMap::<String, Bytes>::new();
    let mut verified_xorbs = BTreeSet::new();
    let mut copies = Vec::new();
    let mut origins = HashMap::new();
    for pointer in &pointers.crab_pointers {
        let file_hash = MerkleHash::from(pointer.file_hash).hex();
        let file = catalog
            .files()
            .get(&file_hash)
            .ok_or_else(|| invalid("Crab pointer is absent from the candidate catalog"))?;
        if file.size() != pointer.size {
            return Err(invalid(
                "Crab pointer size differs from the candidate catalog",
            ));
        }
        let shard_hash = MerkleHash::from_hex(file.shard_hash())
            .map_err(|error| invalid(format!("candidate shard hash is invalid: {error}")))?;
        let shard = catalog
            .shards()
            .get(file.shard_hash())
            .ok_or_else(|| invalid("candidate catalog omits a pointer shard"))?;
        let shard_key = ctx.router().shard_path(&shard_hash).as_ref().to_owned();
        referenced.insert(shard_key.clone());
        let first_shard_use = !verified_shards.contains_key(file.shard_hash());
        let bytes = match verified_shards.get(file.shard_hash()) {
            Some(bytes) => bytes.clone(),
            None => {
                let fallback_key = fallback.map(|layout| layout.shard_path(&shard_hash));
                let (bytes, _) = read_candidate_object(
                    ctx,
                    plan,
                    &shard_key,
                    fallback_key.as_ref(),
                    shard.encoded_size(),
                    &mut copies,
                )
                .await?;
                verified_shards.insert(file.shard_hash().to_owned(), bytes.clone());
                bytes
            }
        };
        if first_shard_use {
            if compute_data_hash(&bytes) != shard_hash {
                return Err(invalid(
                    "candidate shard body hash differs from its catalog",
                ));
            }
            let xorb_refs = strict_xorb_references_from_shard(&bytes)?;
            let actual = xorb_refs
                .keys()
                .filter_map(|key| content_hash_from_path(key, "xorbs"))
                .map(str::to_owned)
                .collect::<BTreeSet<_>>();
            let expected = shard.xorb_hashes().iter().cloned().collect::<BTreeSet<_>>();
            if actual != expected {
                return Err(invalid(
                    "candidate shard dependency closure differs from its catalog",
                ));
            }
            for (relative_key, chunks) in xorb_refs {
                let hash = content_hash_from_path(&relative_key, "xorbs")
                    .ok_or_else(|| invalid("candidate shard contains an invalid xorb key"))?;
                let xorb = catalog
                    .xorbs()
                    .get(hash)
                    .ok_or_else(|| invalid("candidate catalog omits a shard xorb"))?;
                if xorb.chunks().len() != chunks.len()
                    || xorb.chunks().iter().zip(&chunks).any(|(catalog, shard)| {
                        catalog.hash() != shard.hash.hex()
                            || catalog.uncompressed_size() != shard.uncompressed_size
                    })
                {
                    return Err(invalid(
                        "candidate xorb chunk catalog differs from its shard",
                    ));
                }
                let xorb_hash = MerkleHash::from_hex(hash)
                    .map_err(|error| invalid(format!("candidate xorb hash is invalid: {error}")))?;
                let key = ctx.router().xorb_path(&xorb_hash).as_ref().to_owned();
                referenced.insert(key.clone());
                if verified_xorbs.insert(hash.to_owned()) {
                    let fallback_key = fallback.map(|layout| layout.xorb_path(&xorb_hash));
                    let (bytes, identity) = read_candidate_object(
                        ctx,
                        plan,
                        &key,
                        fallback_key.as_ref(),
                        xorb.encoded_size(),
                        &mut copies,
                    )
                    .await?;
                    if blake3::hash(&bytes).to_hex().as_str() != xorb.body_digest() {
                        return Err(invalid(
                            "candidate xorb body digest differs from its catalog",
                        ));
                    }
                    validate_staged_xorb(&key, &bytes, &chunks)?;
                    if let Some(identity) = identity {
                        origins.insert(
                            xorb_hash,
                            verified_xorb_origin(&key, bytes.clone(), identity)?,
                        );
                    }
                }
            }
        }
        let reader = ShardReader::from_bytes(bytes, shard_hash);
        let file_info = reader
            .get_file_info(&MerkleHash::from(pointer.file_hash))?
            .ok_or_else(|| invalid("candidate shard does not contain its pointer recipe"))?;
        if file_info.file_size() != pointer.size {
            return Err(invalid(
                "candidate shard recipe size differs from its pointer",
            ));
        }
    }
    for pointer in &pointers.lfs_pointers {
        let key = crab_lfs::LfsObjectStore::object_path_for_prefix(
            ctx.router().repo_prefix(),
            &pointer.oid,
        )
        .to_string();
        referenced.insert(key.clone());
        let (bytes, _) =
            read_candidate_object(ctx, plan, &key, None, pointer.size, &mut copies).await?;
        if <[u8; 32]>::from(Sha256::digest(&bytes)) != pointer.oid {
            return Err(invalid(
                "candidate LFS object digest differs from its pointer",
            ));
        }
    }
    if let Some(unreferenced) = plan
        .staged_objects
        .iter()
        .find(|object| !referenced.contains(&object.canonical_key))
    {
        return Err(invalid(format!(
            "staged object is not reachable from the candidate capsule: {}",
            unreferenced.canonical_key
        )));
    }
    copies.sort_by(|left, right| left.target_key.cmp(&right.target_key));
    for pair in copies.windows(2) {
        if pair[0].target_key == pair[1].target_key && pair[0] != pair[1] {
            return Err(invalid(
                "filtered view dependencies disagree on one source object",
            ));
        }
    }
    copies.dedup_by(|left, right| left.target_key == right.target_key);
    Ok((referenced, copies, origins))
}

async fn read_candidate_object(
    ctx: &ReceiveContext,
    plan: &ProtectedCapsulePushPlan,
    canonical_key: &str,
    fallback_key: Option<&object_store::path::Path>,
    expected_size: u64,
    copies: &mut Vec<DependencyCopy>,
) -> Result<(Bytes, Option<crab_storage::ETag>)> {
    let (bytes, identity) = match plan
        .staged_objects
        .iter()
        .find(|object| object.canonical_key == canonical_key)
    {
        Some(object) => {
            if object.size != expected_size {
                return Err(invalid(
                    "staged dependency size differs from the candidate catalog",
                ));
            }
            (
                read_verified_staged_object(ctx.store(), object).await?,
                None,
            )
        }
        None => match ctx
            .store()
            .get_with_etag_bounded(
                &object_store::path::Path::from(canonical_key.to_owned()),
                expected_size,
            )
            .await
        {
            Ok((bytes, identity)) => (bytes, Some(identity)),
            Err(crab_storage::StorageError::NotFound { .. }) => {
                let fallback_key = fallback_key.ok_or_else(|| AuthServerError::NotFound {
                    path: canonical_key.to_owned(),
                })?;
                let (bytes, _) = ctx
                    .store()
                    .get_with_etag_bounded(fallback_key, expected_size)
                    .await?;
                copies.push(DependencyCopy {
                    source_key: fallback_key.to_string(),
                    target_key: canonical_key.to_owned(),
                    size: expected_size,
                    digest: blake3::hash(&bytes).to_hex().to_string(),
                });
                (bytes, None)
            }
            Err(error) => return Err(error.into()),
        },
    };
    if bytes.len() as u64 != expected_size {
        return Err(invalid(
            "candidate dependency size differs from the candidate catalog",
        ));
    }
    Ok((bytes, identity))
}

pub(super) async fn promote_dependency_copies(
    ctx: &ReceiveContext,
    copies: &[DependencyCopy],
) -> Result<HashMap<MerkleHash, crab_metadata::receipts::OriginReceipt>> {
    let mut origins = HashMap::new();
    for copy in copies {
        let (bytes, _) = ctx
            .store()
            .get_with_etag_bounded(
                &object_store::path::Path::from(copy.source_key.clone()),
                copy.size,
            )
            .await?;
        if bytes.len() as u64 != copy.size || blake3::hash(&bytes).to_hex().as_str() != copy.digest
        {
            return Err(conflict(
                "filtered view dependency changed after protected verification",
            ));
        }
        if content_hash_from_path(&copy.target_key, "xorbs").is_some() {
            let origin = promote_xorb_origin(ctx.store(), &copy.target_key, bytes).await?;
            origins.insert(MerkleHash::from(origin.content_hash), origin);
        } else {
            ctx.store()
                .put_if_absent_verified(
                    &object_store::path::Path::from(copy.target_key.clone()),
                    bytes,
                )
                .await?;
        }
    }
    Ok(origins)
}

// Verification checked the complete body before promotion. Keep the immutable
// operation identity with that body so a later HEAD cannot certify a replacement.
pub(super) async fn promote_xorb_origin(
    store: &crab_storage::Store,
    key: &str,
    bytes: Bytes,
) -> Result<crab_metadata::receipts::OriginReceipt> {
    let expected = *blake3::hash(&bytes).as_bytes();
    let maximum = bytes.len() as u64;
    let outcome = store
        .create_or_read_immutable(&object_store::path::Path::from(key), bytes.clone(), maximum)
        .await?;
    let identity = match outcome {
        crab_storage::ImmutableCreateOutcome::Created(identity) => identity,
        crab_storage::ImmutableCreateOutcome::Existing {
            bytes: stored,
            identity,
        } => {
            if *blake3::hash(&stored).as_bytes() != expected {
                return Err(conflict(
                    "canonical xorb differs from the verified protected body",
                ));
            }
            identity
        }
    };
    verified_xorb_origin(key, bytes, identity)
}

fn verified_xorb_origin(
    key: &str,
    bytes: Bytes,
    identity: crab_storage::ETag,
) -> Result<crab_metadata::receipts::OriginReceipt> {
    let size = bytes.len() as u64;
    let parser = crab_xet::xorb::parser::XorbParser::parse(bytes)?;
    Ok(crab_metadata::receipts::OriginReceipt::new(
        "canonical-origin".to_owned(),
        key.to_owned(),
        parser.hash().into(),
        parser.payload_digest(),
        size,
        identity.e_tag,
        identity.version,
    ))
}
