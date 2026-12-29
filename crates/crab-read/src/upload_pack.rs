//! Protocol-neutral upload-pack admission and object selection.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Instant;

use bstr::ByteSlice;
use crab_git::repack::{IncludedTag, NativeFetch};
use crab_metadata::git_object_locator::{GitObjectMetadata, GitObjectOrdinal};
use crab_metadata::git_visibility::GitVisibilityIndex;
use crab_remote_git::{
    BudgetDimension, CompletedClosures, CorruptionStage, Error as RemoteGitError,
    GitCatalogVisibilityIndex, ObjectLimits, OperationContext, OperationKind, OperationLimits,
    RemoteGitObject, RemoteGitRepository, RepositoryOptions, RepositoryRef, RepositoryStateError,
    Revision, VersionPair,
};
use gix_hash::ObjectId;
use tokio_util::sync::CancellationToken;

use crate::capsule_protocol::{CapsuleTipBoundTransitions, CapsuleVisibilityTransition};
use crate::fetch_negotiation::FetchSelection;
use crate::{ReadError, Result};

const OBJECT_BATCH_SIZE: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum TraversalDepth {
    Absolute(u32),
    RelativeBoundary,
    Relative(u32),
}

/// Git object type accepted by the `object:type` filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UploadPackObjectType {
    /// Annotated tag object.
    Tag,
    /// Commit object.
    Commit,
    /// Tree object.
    Tree,
    /// Blob object, including symlink contents.
    Blob,
}

impl UploadPackObjectType {
    fn parse(value: &str) -> std::result::Result<Self, UploadPackFilterError> {
        match value {
            "tag" => Ok(Self::Tag),
            "commit" => Ok(Self::Commit),
            "tree" => Ok(Self::Tree),
            "blob" => Ok(Self::Blob),
            _ => Err(UploadPackFilterError::Unsupported(format!(
                "object:type={value}"
            ))),
        }
    }

    /// Git leaves out no tag, because only a wanted or included one leads to others.
    fn matches(self, kind: gix_object::Kind) -> bool {
        matches!(
            (self, kind),
            (_, gix_object::Kind::Tag)
                | (Self::Commit, gix_object::Kind::Commit)
                | (Self::Tree, gix_object::Kind::Tree)
                | (Self::Blob, gix_object::Kind::Blob)
        )
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Tag => "tag",
            Self::Commit => "commit",
            Self::Tree => "tree",
            Self::Blob => "blob",
        }
    }
}

/// A syntactically valid Git filter that the local upload-pack producer can
/// evaluate without downloading a complete canonical pack.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub enum UploadPackFilter {
    /// Transfer the complete reachable object closure.
    #[default]
    None,
    /// Omit all non-explicitly-requested blobs.
    BlobNone,
    /// Omit blobs whose size is at least the limit.
    BlobLimit(u64),
    /// Retain only objects of one Git object type, while still traversing
    /// omitted commits and trees to find matching descendants.
    ObjectType(UploadPackObjectType),
    /// Retain trees and blobs strictly above this tree-relative depth.
    TreeDepth(u32),
    /// Retain blobs selected by a Git sparse-checkout specification stored in
    /// the referenced, generation-authorized blob.
    Sparse { oid: ObjectId },
    /// Retain objects accepted by every nested filter.
    Combine(Vec<UploadPackFilter>),
}

/// Error returned before planning when a filter is not in the published
/// support matrix or violates its bounded grammar.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UploadPackFilterError {
    /// The filter uses a known Git form that this profile does not accept.
    #[error("unsupported filter: {0}")]
    Unsupported(String),
    /// The filter has malformed syntax or exceeds a parser bound.
    #[error("invalid filter: {0}")]
    Invalid(String),
}

const MAX_FILTER_BYTES: usize = 4 * 1024;
const MAX_COMBINE_DEPTH: usize = 8;
const MAX_COMBINE_FILTERS: usize = 16;

/// Parse one Git filter-spec into the canonical planner AST.
pub fn parse_upload_pack_filter(
    spec: &str,
) -> std::result::Result<UploadPackFilter, UploadPackFilterError> {
    if spec.is_empty() || spec.len() > MAX_FILTER_BYTES {
        return Err(UploadPackFilterError::Invalid(
            "filter is empty or exceeds the size bound".to_owned(),
        ));
    }
    parse_filter_component(spec, 0)
}

fn parse_filter_component(
    spec: &str,
    depth: usize,
) -> std::result::Result<UploadPackFilter, UploadPackFilterError> {
    if depth > MAX_COMBINE_DEPTH {
        return Err(UploadPackFilterError::Invalid(
            "combine filter nesting exceeds the bound".to_owned(),
        ));
    }
    if let Some(raw) = spec.strip_prefix("combine:") {
        if raw.is_empty() {
            return Err(UploadPackFilterError::Invalid(
                "combine filter has no members".to_owned(),
            ));
        }
        let mut members = Vec::new();
        for encoded in raw.split('+') {
            if encoded.is_empty() {
                return Err(UploadPackFilterError::Invalid(
                    "combine filter contains an empty member".to_owned(),
                ));
            }
            let member = percent_decode_filter(encoded)?;
            members.push(parse_filter_component(&member, depth + 1)?);
            if members.len() > MAX_COMBINE_FILTERS {
                return Err(UploadPackFilterError::Invalid(
                    "combine filter contains too many members".to_owned(),
                ));
            }
        }
        return Ok(combine_filters(members));
    }

    let spec = percent_decode_filter(spec)?;
    if spec.starts_with("combine:") {
        return parse_filter_component(&spec, depth + 1);
    }
    if spec == "blob:none" {
        return Ok(UploadPackFilter::BlobNone);
    }
    if let Some(value) = spec.strip_prefix("blob:limit=") {
        return Ok(UploadPackFilter::BlobLimit(parse_scaled_limit(value)?));
    }
    if let Some(value) = spec.strip_prefix("object:type=") {
        return Ok(UploadPackFilter::ObjectType(UploadPackObjectType::parse(
            value,
        )?));
    }
    if let Some(value) = spec.strip_prefix("tree:") {
        let depth = parse_decimal::<u32>(value, "tree depth")?;
        return Ok(UploadPackFilter::TreeDepth(depth));
    }
    if let Some(value) = spec.strip_prefix("sparse:oid=") {
        if value.len() != 40 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(UploadPackFilterError::Invalid(
                "sparse:oid requires a full SHA-1 object ID".to_owned(),
            ));
        }
        let oid = ObjectId::from_hex(value.as_bytes()).map_err(|_| {
            UploadPackFilterError::Invalid("sparse:oid contains an invalid object ID".to_owned())
        })?;
        return Ok(UploadPackFilter::Sparse { oid });
    }
    Err(UploadPackFilterError::Unsupported(spec))
}

fn parse_scaled_limit(value: &str) -> std::result::Result<u64, UploadPackFilterError> {
    let (digits, multiplier) = match value.as_bytes().last().copied() {
        Some(b'k') => (&value[..value.len() - 1], 1024u64),
        Some(b'm') => (&value[..value.len() - 1], 1024u64.saturating_pow(2)),
        Some(b'g') => (&value[..value.len() - 1], 1024u64.saturating_pow(3)),
        _ => (value, 1),
    };
    let number = parse_decimal::<u64>(digits, "blob size limit")?;
    number
        .checked_mul(multiplier)
        .ok_or_else(|| UploadPackFilterError::Invalid("blob size limit overflows".to_owned()))
}

fn parse_decimal<T>(value: &str, field: &str) -> std::result::Result<T, UploadPackFilterError>
where
    T: std::str::FromStr,
{
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(UploadPackFilterError::Invalid(format!(
            "{field} must be a non-negative decimal"
        )));
    }
    value
        .parse::<T>()
        .map_err(|_| UploadPackFilterError::Invalid(format!("{field} exceeds the numeric bound")))
}

fn percent_decode_filter(value: &str) -> std::result::Result<String, UploadPackFilterError> {
    let mut decoded = Vec::with_capacity(value.len());
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            decoded.push(bytes[index]);
            index += 1;
            continue;
        }
        if index + 2 >= bytes.len() {
            return Err(UploadPackFilterError::Invalid(
                "percent escape is truncated".to_owned(),
            ));
        }
        let high = hex_value(bytes[index + 1]).ok_or_else(|| {
            UploadPackFilterError::Invalid("percent escape contains non-hex digits".to_owned())
        })?;
        let low = hex_value(bytes[index + 2]).ok_or_else(|| {
            UploadPackFilterError::Invalid("percent escape contains non-hex digits".to_owned())
        })?;
        decoded.push(high << 4 | low);
        index += 3;
    }
    String::from_utf8(decoded).map_err(|_| {
        UploadPackFilterError::Invalid("percent-decoded filter is not UTF-8".to_owned())
    })
}

fn hex_value(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

/// Combine repeated `filter` arguments using Git's intersection semantics.
#[must_use]
pub fn combine_upload_pack_filters(filters: Vec<UploadPackFilter>) -> UploadPackFilter {
    combine_filters(filters)
}

fn combine_filters(filters: Vec<UploadPackFilter>) -> UploadPackFilter {
    let mut flattened = Vec::new();
    for filter in filters {
        match filter {
            UploadPackFilter::None => {}
            UploadPackFilter::Combine(members) => flattened.extend(members),
            filter => flattened.push(filter),
        }
    }
    match flattened.len() {
        0 => UploadPackFilter::None,
        1 => flattened
            .into_iter()
            .next()
            .unwrap_or(UploadPackFilter::None),
        _ => UploadPackFilter::Combine(flattened),
    }
}

impl UploadPackFilter {
    /// Return the stable protocol spelling used by telemetry and reports.
    #[must_use]
    pub fn canonical_spec(&self) -> String {
        match self {
            Self::None => "none".to_owned(),
            Self::BlobNone => "blob:none".to_owned(),
            Self::BlobLimit(limit) => format!("blob:limit={limit}"),
            Self::ObjectType(kind) => format!("object:type={}", kind.as_str()),
            Self::TreeDepth(depth) => format!("tree:{depth}"),
            Self::Sparse { oid } => format!("sparse:oid={oid}"),
            Self::Combine(filters) => {
                let value = filters
                    .iter()
                    .map(Self::canonical_spec)
                    .collect::<Vec<_>>()
                    .join("+");
                format!("combine:{value}")
            }
        }
    }

    fn contains_blob_none(&self) -> bool {
        match self {
            Self::BlobNone => true,
            Self::Combine(filters) => filters.iter().any(Self::contains_blob_none),
            _ => false,
        }
    }

    /// Return whether kind metadata alone can select this filter exactly.
    #[must_use]
    pub fn is_catalog_exact(&self) -> bool {
        match self {
            Self::BlobNone | Self::ObjectType(_) | Self::TreeDepth(0) => true,
            Self::Combine(filters) => {
                !filters.is_empty() && filters.iter().all(Self::is_catalog_exact)
            }
            _ => false,
        }
    }
}

/// Semantic inputs collected from one protocol-v2 fetch request.
#[derive(Debug, Clone, Default)]
pub struct UploadPackRequest {
    /// Object IDs requested by the client.
    pub wants: Vec<ObjectId>,
    /// Object IDs the client already has.
    pub haves: Vec<ObjectId>,
    /// Existing shallow boundary commits.
    pub shallow: Vec<ObjectId>,
    /// Requested depth from each want.
    pub deepen: Option<u32>,
    /// Include commits at or newer than this committer timestamp.
    pub deepen_since: Option<i64>,
    /// Exclude commits reachable from these visible references.
    pub deepen_not: Vec<String>,
    /// Whether the requested depth extends the existing shallow boundary.
    pub deepen_relative: bool,
    /// Whether annotated tags pointing at transferred commits should be added.
    pub include_tags: bool,
    /// Object filtering policy.
    pub filter: UploadPackFilter,
}

impl UploadPackRequest {
    /// Whether the client keeps complete history, apart from objects of the types that
    /// it leaves out.
    #[must_use]
    pub fn is_ordinary(&self) -> bool {
        visibility_selection_request_supported(self)
            && (self.filter == UploadPackFilter::None || self.filter.is_catalog_exact())
    }
}

/// Resulting object set and shallow updates for one fetch response.
#[derive(Debug, Clone)]
pub struct PackPlan {
    /// Object IDs admitted from the requested visible generation.
    pub wants: Vec<ObjectId>,
    /// Common objects proven to be in the visible generation and already held by the client.
    pub common_haves: Vec<ObjectId>,
    /// Canonical filter selected for the response.
    pub filter: UploadPackFilter,
    /// Whether visible annotated tags were included in the selection.
    pub include_tags: bool,
    /// Deduplicated object IDs in deterministic selection order.
    pub object_ids: Vec<ObjectId>,
    /// Versions of the same files and directories, newest first, as far as they are known.
    /// They can name objects that the response leaves out.
    pub versions: Vec<VersionPair>,
    /// Closures that the client has in full once it has the response, if they are known.
    pub completed: Option<CompletedClosures>,
    /// Commits that become shallow boundaries in this response.
    pub shallow: Vec<ObjectId>,
    /// Existing shallow commits whose parents are included in this response.
    pub unshallow: Vec<ObjectId>,
}

enum VisibilitySource<'a> {
    Materialized(&'a GitVisibilityIndex),
    Catalog(&'a GitCatalogVisibilityIndex),
    /// All wants are proven to be visible, and so is whatever they reach.
    Proven {
        /// The advertised tips that `transitions` lead to.
        refs: &'a HashMap<String, ObjectId>,
        transitions: Option<&'a CapsuleTipBoundTransitions>,
    },
}

impl<'a> VisibilitySource<'a> {
    async fn contains_in_ref(
        &self,
        operation: &OperationContext,
        name: &str,
        oid: &ObjectId,
    ) -> crab_remote_git::Result<bool> {
        match self {
            Self::Materialized(visibility) => Ok(oid
                .as_bytes()
                .try_into()
                .ok()
                .is_some_and(|oid| visibility.contains_in_ref(name, &oid))),
            Self::Catalog(visibility) => {
                let Some(ordinal) = operation
                    .catalog_object_ordinals(&[*oid])
                    .await?
                    .into_iter()
                    .next()
                    .flatten()
                else {
                    return Ok(false);
                };
                Ok(visibility.contains_ordinal_in_ref(name, ordinal))
            }
            Self::Proven { refs, .. } => Ok(refs.get(name).is_some_and(|target| target == oid)),
        }
    }

    async fn contains_for_refs(
        &self,
        operation: &OperationContext,
        refs: &[String],
        object_ids: &[ObjectId],
    ) -> crab_remote_git::Result<Vec<bool>> {
        match self {
            Self::Materialized(visibility) => Ok(object_ids
                .iter()
                .map(|oid| {
                    oid.as_bytes().try_into().ok().is_some_and(|oid| {
                        visibility.contains_for_refs(refs.iter().map(String::as_str), &oid)
                    })
                })
                .collect()),
            Self::Catalog(visibility) => {
                let ordinals = operation.catalog_object_ordinals(object_ids).await?;
                if ordinals.len() != object_ids.len() {
                    return Err(RemoteGitError::Corrupt {
                        stage: CorruptionStage::Locator,
                    });
                }
                Ok(ordinals
                    .into_iter()
                    .map(|ordinal| {
                        ordinal.is_some_and(|ordinal| {
                            visibility
                                .contains_ordinal_for_refs(refs.iter().map(String::as_str), ordinal)
                        })
                    })
                    .collect())
            }
            Self::Proven { .. } => Ok(vec![true; object_ids.len()]),
        }
    }

    async fn objects_for_refs(
        &self,
        operation: &OperationContext,
        refs: &[String],
    ) -> crab_remote_git::Result<Vec<ObjectId>> {
        match self {
            Self::Materialized(visibility) => Ok(visibility
                .objects_for_refs(refs.iter().map(String::as_str))
                .into_iter()
                .map(ObjectId::from)
                .collect()),
            Self::Catalog(visibility) => {
                let ordinals = visibility.ordinals_for_refs(refs.iter().map(String::as_str));
                self.resolve_ordinals(operation, &ordinals).await
            }
            Self::Proven { .. } => Err(RemoteGitError::InternalInvariant {
                invariant: "a plan without closures attempted to list one",
            }),
        }
    }

    async fn objects_for_ref_difference(
        &self,
        operation: &OperationContext,
        selected: &[&str],
        excluded: &[&str],
    ) -> crab_remote_git::Result<Vec<ObjectId>> {
        match self {
            Self::Materialized(visibility) => Ok(visibility
                .objects_for_ref_difference(selected.iter().copied(), excluded.iter().copied())
                .into_iter()
                .map(ObjectId::from)
                .collect()),
            Self::Catalog(visibility) => {
                let ordinals = visibility.ordinals_for_ref_difference(
                    selected.iter().copied(),
                    excluded.iter().copied(),
                );
                self.resolve_ordinals(operation, &ordinals).await
            }
            Self::Proven { .. } => Err(RemoteGitError::InternalInvariant {
                invariant: "a plan without closures attempted to compare two",
            }),
        }
    }

    async fn incremental_objects(
        &self,
        operation: &OperationContext,
        name: &str,
        to_oid: &ObjectId,
        haves: &[ObjectId],
    ) -> crab_remote_git::Result<Option<Vec<ObjectId>>> {
        match self {
            Self::Materialized(visibility) => {
                let to_oid = to_oid
                    .as_bytes()
                    .try_into()
                    .map_err(|_| RemoteGitError::AuthorizationDenied)?;
                let haves = haves
                    .iter()
                    .filter_map(|oid| oid.as_bytes().try_into().ok())
                    .collect::<Vec<[u8; 20]>>();
                Ok(visibility
                    .incremental_objects(name, &to_oid, &haves)
                    .map(|objects| objects.into_iter().map(ObjectId::from).collect()))
            }
            Self::Catalog(visibility) => {
                let mut requested = Vec::with_capacity(haves.len().saturating_add(1));
                requested.push(*to_oid);
                requested.extend_from_slice(haves);
                let ordinals = operation.catalog_object_ordinals(&requested).await?;
                let Some(to_ordinal) = ordinals.first().copied().flatten() else {
                    return Ok(None);
                };
                let have_ordinals = ordinals[1..].iter().copied().flatten().collect::<Vec<_>>();
                let Some(objects) =
                    visibility.incremental_ordinals(name, to_ordinal, &have_ordinals)
                else {
                    return Ok(None);
                };
                self.resolve_ordinals(operation, &objects).await.map(Some)
            }
            Self::Proven { .. } => Ok(None),
        }
    }

    async fn resolve_ordinals(
        &self,
        operation: &OperationContext,
        ordinals: &[u32],
    ) -> crab_remote_git::Result<Vec<ObjectId>> {
        let VisibilitySource::Catalog(_) = self else {
            return Err(RemoteGitError::InternalInvariant {
                invariant: "materialized visibility attempted ordinal resolution",
            });
        };
        let object_ids = operation.catalog_object_ids_by_ordinal(ordinals).await?;
        if object_ids.len() != ordinals.len() || object_ids.iter().any(Option::is_none) {
            return Err(RemoteGitError::Corrupt {
                stage: CorruptionStage::Locator,
            });
        }
        Ok(object_ids.into_iter().flatten().collect())
    }
}

/// Build an admitted pack plan from one generation-pinned repository.
pub async fn plan_upload_pack(
    repository: &RemoteGitRepository,
    visibility: &GitVisibilityIndex,
    visible_ref_names: &[String],
    request: &UploadPackRequest,
    cancellation: &CancellationToken,
) -> Result<PackPlan> {
    plan_upload_pack_inner(
        repository,
        VisibilitySource::Materialized(visibility),
        visible_ref_names,
        request,
        cancellation,
    )
    .await
}

/// Build an admitted pack plan from a lazy catalog-bound visibility proof.
pub async fn plan_upload_pack_catalog(
    repository: &RemoteGitRepository,
    visibility: &GitCatalogVisibilityIndex,
    visible_ref_names: &[String],
    request: &UploadPackRequest,
    cancellation: &CancellationToken,
) -> Result<PackPlan> {
    plan_upload_pack_inner(
        repository,
        VisibilitySource::Catalog(visibility),
        visible_ref_names,
        request,
        cancellation,
    )
    .await
}

/// Plan an ordinary advertised-ref fetch without materializing the complete
/// layered visibility dictionary.
///
/// The request must be unfiltered and non-shallow. Authorization is rooted in
/// the exact advertised ref tips, while bounded traversal proves the complete
/// reachable closure from those roots.
pub async fn plan_upload_pack_tip_bound(
    repository: &RemoteGitRepository,
    visible_ref_names: &[String],
    request: &UploadPackRequest,
    cancellation: &CancellationToken,
) -> Result<PackPlan> {
    plan_upload_pack_tip_bound_with_transitions(
        repository,
        visible_ref_names,
        request,
        None,
        cancellation,
    )
    .await
}

/// Plan an ordinary advertised-ref fetch with optional authenticated per-ref
/// visibility transitions. Missing or incomplete transitions fall back to the
/// existing tip-bound graph walk.
pub async fn plan_upload_pack_tip_bound_with_transitions(
    repository: &RemoteGitRepository,
    visible_ref_names: &[String],
    request: &UploadPackRequest,
    transitions: Option<&CapsuleTipBoundTransitions>,
    cancellation: &CancellationToken,
) -> Result<PackPlan> {
    // include-tag is commonly sent by Git even when this authenticated view
    // advertises no tags. Only a visible tag needs complete visibility for its
    // peeled/tag-object closure; treating the no-tag case as ordinary keeps
    // incremental fetches on the tip-bound path.
    let include_tags_requires_complete_view = request.include_tags
        && visible_ref_names
            .iter()
            .any(|name| name.starts_with("refs/tags/"));
    if include_tags_requires_complete_view
        || !matches!(request.filter, UploadPackFilter::None)
        || !request.shallow.is_empty()
        || request.deepen.is_some()
        || request.deepen_since.is_some()
        || !request.deepen_not.is_empty()
        || request.deepen_relative
    {
        return Err(ReadError::Internal(
            "tip-bound upload-pack planning requires an ordinary unfiltered fetch".to_owned(),
        ));
    }
    let visible = tip_bound_visible_refs(&repository.refs().entries, visible_ref_names);
    let tips = visible.values().collect::<HashSet<_>>();
    if request.wants.is_empty() || !request.wants.iter().all(|want| tips.contains(want)) {
        return Err(ReadError::UnauthorizedObject);
    }
    plan_upload_pack_inner(
        repository,
        VisibilitySource::Proven {
            refs: &visible,
            transitions,
        },
        visible_ref_names,
        request,
        cancellation,
    )
    .await
}

/// Plan for a client without history whose wants are proven to be visible.
///
/// Whatever such a want reaches is visible too, so this needs no closures. Returns
/// `None` for other clients, and for a sparse filter, because that names a file of
/// its own.
pub(crate) async fn plan_fresh_clone(
    repository: &RemoteGitRepository,
    visible_ref_names: &[String],
    request: &UploadPackRequest,
    cancellation: &CancellationToken,
) -> Result<Option<FetchSelection>> {
    let is_sparse = filter_any(&request.filter, |filter| {
        matches!(filter, UploadPackFilter::Sparse { .. })
    });
    if !request.haves.is_empty() || !request.shallow.is_empty() || is_sparse {
        return Ok(None);
    }
    let references = &repository.refs().entries;
    let native = native_request(references, visible_ref_names, request);
    if let Some(selection) = if_long(repository, native, cancellation).await? {
        return Ok(Some(FetchSelection::Native(selection)));
    }
    let visibility = VisibilitySource::Proven {
        refs: &HashMap::new(),
        transitions: None,
    };
    let plan = plan_upload_pack_inner(
        repository,
        visibility,
        visible_ref_names,
        request,
        cancellation,
    );
    Ok(Some(FetchSelection::Planned(Box::new(plan.await?))))
}

/// Return whether authenticated transitions cover every advertised want from client haves.
///
/// This is a negotiation cut-point hint for ordinary, non-shallow fetches, not
/// proof that historical haves remain visible. Callers must still authorize and
/// budget the complete pack plan before sending a response.
#[must_use]
pub fn tip_bound_transitions_cover_wants(
    references: &[RepositoryRef],
    visible_ref_names: &[String],
    transitions: &CapsuleTipBoundTransitions,
    wants: &[ObjectId],
    haves: &[ObjectId],
) -> bool {
    if wants.is_empty() || haves.is_empty() {
        return false;
    }
    let visible = tip_bound_visible_refs(references, visible_ref_names);
    let Some(selected) = selected_tip_bound_refs(&visible, wants) else {
        return false;
    };
    selected.iter().zip(wants).all(|(name, want)| {
        let history = transitions.get(*name).map_or(&[][..], Vec::as_slice);
        transition_path_for_haves(history, *want, haves).is_some()
    })
}

/// Select canonical visible ref names for advertised wanted tips.
///
/// Aliases use the planner's lexicographic choice. Hidden or non-tip wants
/// return `UnauthorizedObject`; repeated wants return one ref name.
pub fn tip_bound_requested_refs(
    references: &[RepositoryRef],
    visible_ref_names: &[String],
    wants: &[ObjectId],
) -> Result<Vec<String>> {
    let visible = tip_bound_visible_refs(references, visible_ref_names);
    let names = selected_tip_bound_refs(&visible, wants).ok_or(ReadError::UnauthorizedObject)?;
    let mut names = names.into_iter().map(str::to_owned).collect::<Vec<_>>();
    names.sort_unstable();
    names.dedup();
    Ok(names)
}

fn tip_bound_visible_refs(
    references: &[RepositoryRef],
    visible_ref_names: &[String],
) -> HashMap<String, ObjectId> {
    let visible = visible_ref_names.iter().collect::<HashSet<_>>();
    references
        .iter()
        .filter(|reference| visible.contains(&reference.name))
        .map(|reference| (reference.name.clone(), reference.target))
        .collect()
}

fn selected_tip_bound_refs<'a>(
    visible: &'a HashMap<String, ObjectId>,
    wants: &[ObjectId],
) -> Option<Vec<&'a str>> {
    wants
        .iter()
        .map(|want| {
            visible
                .iter()
                .filter_map(|(name, target)| (target == want).then_some(name.as_str()))
                .min()
        })
        .collect()
}

async fn plan_upload_pack_inner(
    repository: &RemoteGitRepository,
    visibility: VisibilitySource<'_>,
    visible_ref_names: &[String],
    request: &UploadPackRequest,
    cancellation: &CancellationToken,
) -> Result<PackPlan> {
    if request.deepen_relative && request.shallow.is_empty() {
        return Err(ReadError::Internal(
            "relative deepening requires a current shallow boundary".to_owned(),
        ));
    }
    let operation = repository
        .operation(OperationKind::UploadPack, cancellation)
        .await?;
    tracing::debug!("upload-pack plan operation opened");
    let result = plan_with_operation(
        repository,
        &operation,
        visible_ref_names,
        &visibility,
        request,
        cancellation,
    )
    .await;
    let result = operation.finish(result).await;
    tracing::debug!(
        result = result.is_ok(),
        "upload-pack plan operation finished"
    );
    match result {
        Err(RemoteGitError::AuthorizationDenied) => Err(ReadError::UnauthorizedObject),
        result => result.map_err(ReadError::from),
    }
}

async fn authorize_wants_source(
    operation: &OperationContext,
    visibility: &VisibilitySource<'_>,
    references: &[RepositoryRef],
    visible_ref_names: &[String],
    wants: &[ObjectId],
) -> crab_remote_git::Result<()> {
    // A visible ref shows its own tip. A clone can want thousands of them, and each other
    // want is looked up in the closures of all refs.
    let tips = visible_tips(references, visible_ref_names);
    let open = wants.iter().filter(|want| !tips.contains_key(*want));
    let open = open.copied().collect::<Vec<_>>();
    let authorized = visibility
        .contains_for_refs(operation, visible_ref_names, &open)
        .await?;
    for (want, authorized) in open.iter().zip(authorized) {
        if !authorized {
            tracing::debug!(want = %want, "upload-pack want is outside the visible catalog closure");
            return Err(RemoteGitError::AuthorizationDenied);
        }
    }
    Ok(())
}

#[cfg(test)]
fn authorize_wants(
    visibility: &GitVisibilityIndex,
    visible_ref_names: &[String],
    wants: &[ObjectId],
) -> Result<()> {
    for want in wants {
        let oid = want
            .as_bytes()
            .try_into()
            .map_err(|_| ReadError::UnauthorizedObject)?;
        if !visibility.contains_for_refs(visible_ref_names.iter().map(String::as_str), &oid) {
            return Err(ReadError::UnauthorizedObject);
        }
    }
    Ok(())
}

fn plan_from_tip_bound_transitions(
    visible: &HashMap<String, ObjectId>,
    transitions: Option<&CapsuleTipBoundTransitions>,
    request: &UploadPackRequest,
    maximum_objects: u64,
) -> crab_remote_git::Result<Option<PackPlan>> {
    if request.haves.is_empty() {
        tracing::debug!(
            transition_refs = transitions.map_or(0, CapsuleTipBoundTransitions::len),
            "tip-bound transition planning skipped without client haves"
        );
        return Ok(None);
    }
    let selected_refs = selected_tip_bound_refs(visible, &request.wants);
    let Some(selected_refs) = selected_refs else {
        tracing::debug!(
            wants = request.wants.len(),
            visible_refs = visible.len(),
            "tip-bound transition planning skipped because a want is not an advertised tip"
        );
        return Ok(None);
    };

    let mut common_haves = HashSet::new();
    let mut object_ids = Vec::new();
    for (ref_name, want) in selected_refs.iter().zip(&request.wants) {
        // The advertised tip itself is an authenticated zero-length chain.
        // A client that already has it needs neither history nor object reads.
        let ref_transitions = transitions
            .and_then(|transitions| transitions.get(*ref_name))
            .map(Vec::as_slice)
            .unwrap_or_default();
        let Some((have, delta)) =
            transition_delta_for_haves(ref_transitions, *want, &request.haves)?
        else {
            let direct_haves = request
                .haves
                .iter()
                .filter(|have| {
                    ref_transitions
                        .iter()
                        .any(|transition| transition.old_oid == Some(**have))
                })
                .count();
            tracing::debug!(
                ref_name = *ref_name,
                transitions = ref_transitions.len(),
                haves = request.haves.len(),
                direct_haves,
                want = %want,
                "tip-bound transition planning skipped because no authenticated have-to-want chain matched"
            );
            return Ok(None);
        };
        common_haves.insert(have);
        object_ids.extend(delta);
    }
    object_ids.sort_unstable();
    object_ids.dedup();
    let actual = u64::try_from(object_ids.len()).unwrap_or(u64::MAX);
    if actual > maximum_objects {
        return Err(RemoteGitError::LimitExceeded {
            limit: "upload-pack planned objects",
            actual,
            maximum: maximum_objects,
        });
    }
    let mut common_haves = common_haves.into_iter().collect::<Vec<_>>();
    common_haves.sort_unstable();
    Ok(Some(PackPlan {
        wants: request.wants.clone(),
        common_haves,
        filter: request.filter.clone(),
        include_tags: request.include_tags,
        object_ids,
        versions: Vec::new(),
        completed: None,
        shallow: Vec::new(),
        unshallow: Vec::new(),
    }))
}

fn transition_delta_for_haves(
    transitions: &[CapsuleVisibilityTransition],
    target: ObjectId,
    haves: &[ObjectId],
) -> crab_remote_git::Result<Option<(ObjectId, Vec<ObjectId>)>> {
    let Some((have, path)) = transition_path_for_haves(transitions, target, haves) else {
        return Ok(None);
    };
    // Decode only the selected chain; other refs remain compressed. An add-first
    // event contributes only if still present; a remove-first event was in the base.
    let mut events = HashMap::<ObjectId, (Option<bool>, bool)>::new();
    for transition in path.iter().rev() {
        for oid in transition.added.binary_oids() {
            let event = events.entry(ObjectId::from(oid?)).or_insert((None, false));
            if event.0.is_none() {
                event.0 = Some(true);
            }
            event.1 = true;
        }
        for oid in transition.removed.binary_oids() {
            let event = events.entry(ObjectId::from(oid?)).or_insert((None, false));
            if event.0.is_none() {
                event.0 = Some(false);
            }
            event.1 = false;
        }
    }
    let mut delta = events
        .into_iter()
        .filter_map(|(oid, (first, present))| (first == Some(true) && present).then_some(oid))
        .collect::<Vec<_>>();
    delta.sort_unstable();
    Ok(Some((have, delta)))
}

fn transition_path_for_haves<'a>(
    transitions: &'a [CapsuleVisibilityTransition],
    target: ObjectId,
    haves: &[ObjectId],
) -> Option<(ObjectId, Vec<&'a CapsuleVisibilityTransition>)> {
    let haves = haves.iter().copied().collect::<HashSet<_>>();
    let mut current = target;
    let mut path = Vec::new();
    let mut visited = HashSet::new();
    // Walk once to the closest proven client base. Rewalking the chain for
    // each unrecognized have amplifies every unsuccessful negotiation round.
    loop {
        if haves.contains(&current) {
            return Some((current, path));
        }
        if !visited.insert(current) {
            return None;
        }
        let mut candidates = transitions
            .iter()
            .filter(|transition| transition.new_oid == current && transition.old_oid.is_some());
        let transition = candidates.next()?;
        if candidates.next().is_some() {
            return None;
        }
        path.push(transition);
        current = transition.old_oid?;
    }
}

async fn plan_with_operation(
    repository: &RemoteGitRepository,
    operation: &OperationContext,
    visible_ref_names: &[String],
    visibility: &VisibilitySource<'_>,
    request: &UploadPackRequest,
    cancellation: &CancellationToken,
) -> crab_remote_git::Result<PackPlan> {
    tracing::debug!(
        wants = request.wants.len(),
        haves = request.haves.len(),
        "upload-pack plan authorization started"
    );
    let references = &repository.refs().entries;
    let wants = &request.wants;
    authorize_wants_source(operation, visibility, references, visible_ref_names, wants).await?;
    tracing::debug!("upload-pack plan authorization completed");
    let started = Instant::now();
    let maximum_objects = operation.max_logical_objects();
    if let VisibilitySource::Proven { refs, transitions } = visibility
        && let Some(plan) =
            plan_from_tip_bound_transitions(refs, *transitions, request, maximum_objects)?
    {
        tracing::info!(
            telemetry_event = "visibility_plan",
            strategy = "tip_bound_transition",
            planned_objects = plan.object_ids.len(),
            visibility_plan_ms = started.elapsed().as_millis() as u64,
            "upload-pack object plan completed"
        );
        return Ok(plan);
    }
    if !matches!(visibility, VisibilitySource::Proven { .. }) {
        // Exact catalog filters can be planned from the ordinal sidecar without
        // materializing the full closure. Try that path before the unfiltered
        // visibility shortcut, which intentionally handles only filter=none.
        // Keeping this before the source planner makes blob:none clones use the
        // bounded metadata join while retaining traversal as the correctness
        // fallback when a sidecar is incomplete.
        let prefer_catalog_filter = request.haves.is_empty()
            && matches!(visibility, VisibilitySource::Catalog(_))
            && request.filter.is_catalog_exact()
            && visibility_selection_request_supported(request);
        if prefer_catalog_filter
            && let Some(plan) = plan_from_visibility_catalog(
                operation,
                &repository.refs().entries,
                visible_ref_names,
                visibility,
                request,
                maximum_objects,
            )
            .await?
        {
            tracing::info!(
                telemetry_event = "visibility_plan",
                strategy = "catalog_filter",
                planned_objects = plan.object_ids.len(),
                visibility_plan_ms = started.elapsed().as_millis() as u64,
                "upload-pack object plan completed"
            );
            return Ok(plan);
        }

        if let Some(plan) = plan_from_visibility_source(
            &repository.refs().entries,
            visible_ref_names,
            visibility,
            operation,
            request,
            maximum_objects,
        )
        .await?
        {
            let strategy = if request.haves.is_empty() {
                "full_closure"
            } else {
                "incremental_transition"
            };
            tracing::debug!(
                planned_objects = plan.object_ids.len(),
                strategy,
                "planned object closure from visibility proof"
            );
            tracing::info!(
                telemetry_event = "visibility_plan",
                strategy,
                planned_objects = plan.object_ids.len(),
                visibility_plan_ms = started.elapsed().as_millis() as u64,
                "upload-pack object plan completed"
            );
            return Ok(plan);
        }

        if !prefer_catalog_filter
            && let Some(plan) = plan_from_visibility_catalog(
                operation,
                &repository.refs().entries,
                visible_ref_names,
                visibility,
                request,
                maximum_objects,
            )
            .await?
        {
            tracing::info!(
                telemetry_event = "visibility_plan",
                strategy = "catalog_filter",
                planned_objects = plan.object_ids.len(),
                visibility_plan_ms = started.elapsed().as_millis() as u64,
                "upload-pack object plan completed"
            );
            return Ok(plan);
        }

        if let Some(plan) = plan_from_shallow_closure(
            operation,
            &repository.refs().entries,
            visible_ref_names,
            visibility,
            request,
        )
        .await?
        {
            tracing::info!(
                telemetry_event = "visibility_plan",
                strategy = "shallow_closure_index",
                planned_objects = plan.object_ids.len(),
                shallow_boundaries = plan.shallow.len(),
                visibility_plan_ms = started.elapsed().as_millis() as u64,
                "upload-pack object plan completed"
            );
            return Ok(plan);
        }
    }

    let mut common_haves = if matches!(visibility, VisibilitySource::Proven { .. }) {
        // Do not trust arbitrary client haves when the large visibility
        // dictionary is intentionally cold. The traversal below promotes only
        // commit haves encountered on the authenticated tip closure.
        HashSet::new()
    } else {
        visibility
            .contains_for_refs(operation, visible_ref_names, &request.haves)
            .await?
            .into_iter()
            .zip(&request.haves)
            .filter_map(|(visible, oid)| visible.then_some(*oid))
            .collect::<HashSet<_>>()
    };
    let client_haves = request.haves.iter().copied().collect::<HashSet<_>>();
    let existing_shallow = request.shallow.iter().copied().collect::<HashSet<_>>();
    let excluded_commits = resolve_excluded_commits(
        repository,
        operation,
        visible_ref_names,
        &request.deepen_not,
        cancellation,
    )
    .await?;
    let queue_context = QueueContext::for_request(request);
    let sparse_matchers =
        prepare_sparse_matchers(operation, visibility, visible_ref_names, &request.filter).await?;
    let mut queue = VecDeque::new();
    let mut queued = HashSet::new();
    let roots = request.wants.iter().copied().collect::<HashSet<_>>();
    let initial_depth = if request.deepen_relative {
        TraversalDepth::RelativeBoundary
    } else {
        TraversalDepth::Absolute(0)
    };
    for oid in &request.wants {
        enqueue(
            QueueItem {
                oid: *oid,
                depth: initial_depth,
                tree_depth: 0,
                path: Vec::new(),
                follow_children: true,
                known_kind: None,
            },
            &mut queue,
            &mut queued,
            maximum_objects,
            queue_context,
        )?;
    }

    let mut selected = HashSet::new();
    let mut selected_commit = false;
    let mut object_ids = Vec::new();
    let mut shallow = HashSet::new();
    let mut unshallow = HashSet::new();

    while !queue.is_empty() {
        if cancellation.is_cancelled() {
            return Err(RemoteGitError::Cancelled);
        }
        let mut batch = Vec::with_capacity(OBJECT_BATCH_SIZE);
        while batch.len() < OBJECT_BATCH_SIZE {
            let Some(item) = queue.pop_front() else {
                break;
            };
            if common_haves.contains(&item.oid)
                && request.deepen.is_none()
                && request.deepen_since.is_none()
                && request.deepen_not.is_empty()
            {
                continue;
            }
            // Tree entries prove that blobs are leaves. Rejecting a known omitted blob here
            // avoids fetching content that cannot affect traversal or enter the response.
            if item.known_kind == Some(gix_object::Kind::Blob)
                && !roots.contains(&item.oid)
                && filter_rejects_known_blob_without_size(&request.filter, &item, &sparse_matchers)
            {
                continue;
            }
            batch.push(item);
        }
        if batch.is_empty() {
            continue;
        }

        let mut batch_oids =
            admit_batch_source(operation, visibility, visible_ref_names, &batch).await?;

        let needs_blob_metadata = filter_requires_blob_size(&request.filter);
        let mut deferred_blobs = HashSet::new();
        if !needs_blob_metadata {
            let known_blobs = batch
                .iter()
                .filter(|item| {
                    item.known_kind == Some(gix_object::Kind::Blob) && !roots.contains(&item.oid)
                })
                .map(|item| item.oid)
                .collect::<Vec<_>>();
            let metadata = operation.pinned_object_metadata(&known_blobs).await?;
            if metadata.len() != known_blobs.len() {
                return Err(RemoteGitError::InternalInvariant {
                    invariant: "pinned blob metadata changed request cardinality",
                });
            }
            // Authorized, proven blobs are leaves; size-independent filters already admitted
            // them above. Reconstructing their bodies here duplicates the response producer's
            // work. Missing proof and explicit roots retain bounded content reads.
            deferred_blobs.extend(known_blobs.into_iter().zip(metadata).filter_map(
                |(oid, metadata)| {
                    (metadata.kind.map(gix_kind) == Some(gix_object::Kind::Blob)).then_some(oid)
                },
            ));
            let deferred_count = batch
                .iter()
                .filter(|item| deferred_blobs.contains(&item.oid))
                .count();
            operation
                .charge(BudgetDimension::LogicalObjects, deferred_count as u64)
                .await?;
            batch_oids.retain(|oid| !deferred_blobs.contains(oid));
        }
        let batch_objects = if needs_blob_metadata {
            Vec::new()
        } else {
            let objects = operation.read_objects(&batch_oids).await?;
            if objects.len() != batch_oids.len() {
                return Err(RemoteGitError::InternalInvariant {
                    invariant: "batched upload-pack reads changed request order or cardinality",
                });
            }
            objects
        };
        let mut batch_objects = batch_objects.into_iter();

        for item in batch {
            if deferred_blobs.contains(&item.oid) {
                if !excluded_commits.contains(&item.oid)
                    && !common_haves.contains(&item.oid)
                    && selected.insert(item.oid)
                {
                    object_ids.push(item.oid);
                }
                continue;
            }
            let object = if needs_blob_metadata
                && item.known_kind == Some(gix_object::Kind::Blob)
                && !roots.contains(&item.oid)
            {
                let metadata = operation.read_object_metadata(item.oid).await?;
                if !filter_accepts_metadata(
                    &request.filter,
                    metadata.kind,
                    metadata.size,
                    &item,
                    &sparse_matchers,
                ) {
                    continue;
                }
                operation.read_object(item.oid).await?
            } else if needs_blob_metadata {
                operation.read_object(item.oid).await?
            } else {
                batch_objects
                    .next()
                    .ok_or(RemoteGitError::InternalInvariant {
                        invariant: "batched upload-pack read is missing an object",
                    })?
            };
            // Wants authorize access but do not override shallow selectors. Applying
            // these before selection also prevents an excluded tip's tree leaking in.
            if excluded_commits.contains(&item.oid) {
                continue;
            }
            if object.kind == gix_object::Kind::Commit
                && let Some(since) = request.deepen_since
            {
                let commit = gix_object::CommitRef::from_bytes(&object.data, gix_hash::Kind::Sha1)
                    .map_err(|_| RemoteGitError::Corrupt {
                        stage: CorruptionStage::Commit,
                    })?;
                let timestamp = commit
                    .time()
                    .map_err(|_| RemoteGitError::Corrupt {
                        stage: CorruptionStage::Commit,
                    })?
                    .seconds;
                if timestamp < since {
                    continue;
                }
            }
            selected_commit |= object.kind == gix_object::Kind::Commit;
            let encountered_client_have = matches!(visibility, VisibilitySource::Proven { .. })
                && client_haves.contains(&item.oid)
                && object.kind == gix_object::Kind::Commit;
            if encountered_client_have {
                common_haves.insert(item.oid);
            }
            let include = !common_haves.contains(&item.oid)
                && (roots.contains(&item.oid)
                    || filter_accepts(&request.filter, &object, &item, &sparse_matchers));
            if include && selected.insert(item.oid) {
                object_ids.push(item.oid);
            }
            if !encountered_client_have {
                enqueue_children(
                    &object,
                    &item,
                    request,
                    maximum_objects,
                    &existing_shallow,
                    Some(operation),
                    &excluded_commits,
                    &sparse_matchers,
                    &mut queue,
                    &mut queued,
                    &mut shallow,
                    &mut unshallow,
                    cancellation,
                    queue_context,
                )
                .await?;
            }
        }
    }

    if (request.deepen_since.is_some() || !request.deepen_not.is_empty()) && !selected_commit {
        return Err(RemoteGitError::EmptyShallowSelection);
    }

    if request.include_tags {
        let visible = visible_ref_names.iter().collect::<HashSet<_>>();
        for reference in &repository.refs().entries {
            if !reference.name.starts_with("refs/tags/")
                || !visible.contains(&reference.name)
                || !reference.peeled.is_some_and(|oid| selected.contains(&oid))
            {
                continue;
            }
            let mut tag_oid = reference.target;
            loop {
                ensure_visible_objects(operation, visibility, visible_ref_names, &[tag_oid])
                    .await?;
                if selected.contains(&tag_oid) {
                    break;
                }
                if u64::try_from(selected.len()).unwrap_or(u64::MAX) >= maximum_objects {
                    return Err(RemoteGitError::LimitExceeded {
                        limit: "upload-pack traversal objects",
                        actual: u64::try_from(selected.len())
                            .unwrap_or(u64::MAX)
                            .saturating_add(1),
                        maximum: maximum_objects,
                    });
                }
                let tag = operation.read_object(tag_oid).await?;
                let tag_item = QueueItem {
                    oid: tag_oid,
                    depth: TraversalDepth::Absolute(0),
                    tree_depth: 0,
                    path: Vec::new(),
                    follow_children: false,
                    known_kind: Some(gix_object::Kind::Tag),
                };
                if filter_accepts(&request.filter, &tag, &tag_item, &sparse_matchers) {
                    selected.insert(tag_oid);
                    object_ids.push(tag_oid);
                }
                if tag.kind != gix_object::Kind::Tag {
                    break;
                }
                let tag = gix_object::TagRef::from_bytes(&tag.data, gix_hash::Kind::Sha1).map_err(
                    |_| RemoteGitError::Corrupt {
                        stage: CorruptionStage::Tag,
                    },
                )?;
                if tag.target_kind != gix_object::Kind::Tag {
                    break;
                }
                tag_oid = tag.target();
            }
        }
    }

    let mut shallow = shallow.into_iter().collect::<Vec<_>>();
    shallow.sort_unstable_by_key(|oid| oid.to_hex().to_string());
    let mut unshallow = unshallow.into_iter().collect::<Vec<_>>();
    unshallow.sort_unstable_by_key(|oid| oid.to_hex().to_string());
    let plan = PackPlan {
        wants: request.wants.clone(),
        common_haves: {
            let mut haves = common_haves.iter().copied().collect::<Vec<_>>();
            haves.sort_unstable_by_key(|oid| oid.to_hex().to_string());
            haves
        },
        filter: request.filter.clone(),
        include_tags: request.include_tags,
        object_ids,
        versions: Vec::new(),
        completed: None,
        shallow,
        unshallow,
    };
    tracing::info!(
        telemetry_event = "visibility_plan",
        strategy = "traversal",
        planned_objects = plan.object_ids.len(),
        visibility_plan_ms = started.elapsed().as_millis() as u64,
        "upload-pack object plan completed"
    );
    Ok(plan)
}

struct VisibilityObjectSelection {
    objects: Vec<ObjectId>,
    common_haves: Vec<ObjectId>,
}

fn visibility_selection_request_supported(request: &UploadPackRequest) -> bool {
    // A shallow have proves only the boundary object is present. Treating its full
    // remote ancestry as present can omit side histories that Git must receive.
    !request.wants.is_empty()
        && request.shallow.is_empty()
        && request.deepen.is_none()
        && request.deepen_since.is_none()
        && request.deepen_not.is_empty()
        && !request.deepen_relative
}

/// List what the visible refs point at, each with the first ref that does.
fn visible_tips<'a>(
    references: &'a [RepositoryRef],
    visible_ref_names: &[String],
) -> HashMap<ObjectId, &'a str> {
    let visible = visible_ref_names.iter().collect::<HashSet<_>>();
    let mut tips = HashMap::new();
    for reference in references {
        if visible.contains(&reference.name) {
            tips.entry(reference.target).or_insert(&*reference.name);
        }
    }
    tips
}

/// List what no filter leaves out: the wants and, as in Git, the objects that wanted
/// tags finally name.
fn explicit_objects(references: &[RepositoryRef], wants: &[ObjectId]) -> HashSet<ObjectId> {
    let mut explicit = wants.iter().copied().collect::<HashSet<_>>();
    let wanted = references
        .iter()
        .filter(|reference| explicit.contains(&reference.target));
    let tagged = wanted
        .filter_map(|reference| reference.peeled)
        .collect::<Vec<_>>();
    explicit.extend(tagged);
    explicit
}

async fn visibility_object_selection(
    operation: &OperationContext,
    references: &[RepositoryRef],
    visible_ref_names: &[String],
    visibility: &VisibilitySource<'_>,
    request: &UploadPackRequest,
    maximum_objects: u64,
) -> crab_remote_git::Result<Option<VisibilityObjectSelection>> {
    if !visibility_selection_request_supported(request) {
        return Ok(None);
    }

    let visible = visible_ref_names
        .iter()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    let tips = visible_tips(references, visible_ref_names);
    let selected_refs = request.wants.iter().map(|want| tips.get(want).copied());
    let Some(mut selected_refs) = selected_refs.collect::<Option<Vec<_>>>() else {
        return Ok(None);
    };

    for (reference_name, want) in selected_refs.iter().zip(&request.wants) {
        if !visibility
            .contains_in_ref(operation, reference_name, want)
            .await?
        {
            return Err(RemoteGitError::RepositoryState {
                reason: RepositoryStateError::VisibilityProofMismatch,
            });
        }
    }

    let mut common_haves = Vec::new();
    let mut objects = if request.haves.is_empty() {
        if request.include_tags {
            let selected_refs_owned = selected_refs
                .iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>();
            let wanted = selected_refs.iter().copied().collect::<HashSet<_>>();
            let tag_references = references
                .iter()
                .filter_map(|reference| {
                    let peeled = reference.peeled?;
                    let name = reference.name.as_str();
                    let is_open = visible.contains(name) && !wanted.contains(name);
                    (is_open && name.starts_with("refs/tags/")).then_some((name, peeled))
                })
                .collect::<Vec<_>>();
            let tag_targets = tag_references
                .iter()
                .map(|(_, peeled)| *peeled)
                .collect::<Vec<_>>();
            let tag_targets_reachable = visibility
                .contains_for_refs(operation, &selected_refs_owned, &tag_targets)
                .await?;
            selected_refs.extend(
                tag_references
                    .into_iter()
                    .zip(tag_targets_reachable)
                    .filter_map(|((name, _), reachable)| reachable.then_some(name)),
            );
        }
        let selected_refs_owned = selected_refs
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>();
        visibility
            .objects_for_refs(operation, &selected_refs_owned)
            .await?
    } else {
        tracing::debug!(
            haves = request.haves.len(),
            "upload-pack visibility incremental selection started"
        );
        let visible_haves = visibility
            .contains_for_refs(operation, visible_ref_names, &request.haves)
            .await?;
        let have_oids = request
            .haves
            .iter()
            .zip(visible_haves)
            .filter_map(|(have, visible)| visible.then_some(*have))
            .collect::<Vec<_>>();
        common_haves = have_oids.clone();
        let mut objects = Vec::new();
        for (reference_name, want) in selected_refs.iter().zip(&request.wants) {
            let Some(increment) = visibility
                .incremental_objects(operation, reference_name, want, &have_oids)
                .await?
            else {
                return Ok(None);
            };
            objects.extend(increment);
        }

        tracing::debug!(
            common_haves = common_haves.len(),
            selected_objects = objects.len(),
            "upload-pack visibility incremental selection completed"
        );

        if request.include_tags {
            let selected = objects.iter().copied().collect::<HashSet<_>>();
            for reference in references {
                let Some(peeled) = reference.peeled else {
                    continue;
                };
                if reference.name.starts_with("refs/tags/")
                    && visible.contains(reference.name.as_str())
                    && selected.contains(&peeled)
                {
                    objects.extend(
                        visibility
                            .objects_for_ref_difference(
                                operation,
                                &[reference.name.as_str()],
                                &selected_refs,
                            )
                            .await?,
                    );
                }
            }
        }
        objects
    };

    deduplicate_visibility_objects(
        &mut objects,
        matches!(visibility, VisibilitySource::Catalog(_)),
    );
    let actual = u64::try_from(objects.len()).unwrap_or(u64::MAX);
    if actual > maximum_objects {
        return Err(RemoteGitError::LimitExceeded {
            limit: "upload-pack planned objects",
            actual,
            maximum: maximum_objects,
        });
    }
    Ok(Some(VisibilityObjectSelection {
        objects,
        common_haves,
    }))
}

fn deduplicate_visibility_objects(objects: &mut Vec<ObjectId>, preserve_physical_order: bool) {
    if preserve_physical_order {
        let mut seen = HashSet::with_capacity(objects.len());
        objects.retain(|object| seen.insert(*object));
    } else {
        objects.sort_unstable();
        objects.dedup();
    }
}

#[cfg(test)]
fn plan_from_visibility(
    references: &[RepositoryRef],
    visible_ref_names: &[String],
    visibility: &GitVisibilityIndex,
    request: &UploadPackRequest,
    maximum_objects: u64,
) -> crab_remote_git::Result<Option<PackPlan>> {
    if !visibility_selection_request_supported(request)
        || !matches!(request.filter, UploadPackFilter::None)
    {
        return Ok(None);
    }

    let visible = visible_ref_names
        .iter()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    let tips = visible_tips(references, visible_ref_names);
    let selected_refs = request.wants.iter().map(|want| tips.get(want).copied());
    let Some(mut selected_refs) = selected_refs.collect::<Option<Vec<_>>>() else {
        return Ok(None);
    };

    for (reference_name, want) in selected_refs.iter().zip(&request.wants) {
        let target = want
            .as_bytes()
            .try_into()
            .map_err(|_| RemoteGitError::RepositoryState {
                reason: RepositoryStateError::VisibilityProofMismatch,
            })?;
        if !visibility.contains_in_ref(reference_name, &target) {
            return Err(RemoteGitError::RepositoryState {
                reason: RepositoryStateError::VisibilityProofMismatch,
            });
        }
    }

    let mut common_haves = Vec::new();
    let mut objects = if request.haves.is_empty() {
        if request.include_tags {
            let selected_objects = visibility.objects_for_refs(selected_refs.iter().copied());
            selected_refs.extend(references.iter().filter_map(|reference| {
                let peeled = reference.peeled?;
                let peeled: [u8; 20] = peeled.as_bytes().try_into().ok()?;
                (reference.name.starts_with("refs/tags/")
                    && visible.contains(reference.name.as_str())
                    && selected_objects.contains(&peeled))
                .then_some(reference.name.as_str())
            }));
        }
        visibility
            .objects_for_refs(selected_refs.iter().copied())
            .into_iter()
            .map(ObjectId::from)
            .collect::<Vec<_>>()
    } else {
        let haves = request
            .haves
            .iter()
            .filter_map(|have| {
                let oid: [u8; 20] = have.as_bytes().try_into().ok()?;
                visibility
                    .contains_for_refs(visible_ref_names.iter().map(String::as_str), &oid)
                    .then_some((*have, oid))
            })
            .collect::<Vec<_>>();
        let have_oids = haves.iter().map(|(_, oid)| *oid).collect::<Vec<_>>();
        common_haves = haves.into_iter().map(|(have, _)| have).collect();
        let mut objects = Vec::new();
        for (reference_name, want) in selected_refs.iter().zip(&request.wants) {
            let want = want
                .as_bytes()
                .try_into()
                .map_err(|_| RemoteGitError::RepositoryState {
                    reason: RepositoryStateError::VisibilityProofMismatch,
                })?;
            let Some(increment) = visibility.incremental_objects(reference_name, &want, &have_oids)
            else {
                return Ok(None);
            };
            objects.extend(increment.into_iter().map(ObjectId::from));
        }

        if request.include_tags {
            let selected = objects.iter().copied().collect::<HashSet<_>>();
            for reference in references {
                let Some(peeled) = reference.peeled else {
                    continue;
                };
                if reference.name.starts_with("refs/tags/")
                    && visible.contains(reference.name.as_str())
                    && selected.contains(&peeled)
                {
                    objects.extend(
                        visibility
                            .objects_for_ref_difference(
                                [reference.name.as_str()],
                                selected_refs.iter().copied(),
                            )
                            .into_iter()
                            .map(ObjectId::from),
                    );
                }
            }
        }
        objects
    };

    objects.sort_unstable();
    objects.dedup();
    let actual = u64::try_from(objects.len()).unwrap_or(u64::MAX);
    if actual > maximum_objects {
        return Err(RemoteGitError::LimitExceeded {
            limit: "upload-pack planned objects",
            actual,
            maximum: maximum_objects,
        });
    }
    Ok(Some(PackPlan {
        wants: request.wants.clone(),
        common_haves,
        filter: request.filter.clone(),
        include_tags: request.include_tags,
        object_ids: objects,
        versions: Vec::new(),
        completed: None,
        shallow: Vec::new(),
        unshallow: Vec::new(),
    }))
}

fn catalog_filter_accepts(filter: &UploadPackFilter, kind: gix_object::Kind) -> bool {
    match filter {
        UploadPackFilter::BlobNone => kind != gix_object::Kind::Blob,
        UploadPackFilter::ObjectType(expected) => expected.matches(kind),
        UploadPackFilter::TreeDepth(0) => {
            !matches!(kind, gix_object::Kind::Tree | gix_object::Kind::Blob)
        }
        UploadPackFilter::Combine(filters) => filters
            .iter()
            .all(|filter| catalog_filter_accepts(filter, kind)),
        _ => false,
    }
}

/// Keep what a filter by kind accepts, and what no filter leaves out. Returns `None`
/// if the kind of some object is not known.
pub(crate) fn keep_accepted(
    references: &[RepositoryRef],
    request: &UploadPackRequest,
    objects: Vec<ObjectId>,
    kinds: Vec<Option<gix_object::Kind>>,
) -> Option<Vec<ObjectId>> {
    if kinds.len() != objects.len() || kinds.iter().any(Option::is_none) {
        tracing::debug!(
            requested_objects = objects.len(),
            "published Git object-kind metadata is incomplete; using bounded upload-pack traversal"
        );
        return None;
    }
    let explicit = explicit_objects(references, &request.wants);
    let kept = objects.into_iter().zip(kinds).filter_map(|(oid, kind)| {
        let is_accepted = catalog_filter_accepts(&request.filter, kind?);
        (is_accepted || explicit.contains(&oid)).then_some(oid)
    });
    Some(kept.collect())
}

fn gix_kind(kind: crab_metadata::git_object_locator::GitObjectKind) -> gix_object::Kind {
    match kind {
        crab_metadata::git_object_locator::GitObjectKind::Commit => gix_object::Kind::Commit,
        crab_metadata::git_object_locator::GitObjectKind::Tree => gix_object::Kind::Tree,
        crab_metadata::git_object_locator::GitObjectKind::Blob => gix_object::Kind::Blob,
        crab_metadata::git_object_locator::GitObjectKind::Tag => gix_object::Kind::Tag,
    }
}

fn catalog_filter_ordinals(
    filter: &UploadPackFilter,
    roots: &HashSet<GitObjectOrdinal>,
    ordinals: impl IntoIterator<Item = (GitObjectOrdinal, GitObjectMetadata)>,
) -> Vec<GitObjectOrdinal> {
    ordinals
        .into_iter()
        .filter_map(|(ordinal, metadata)| {
            (roots.contains(&ordinal)
                || metadata
                    .kind
                    .is_some_and(|kind| catalog_filter_accepts(filter, gix_kind(kind))))
            .then_some(ordinal)
        })
        .collect()
}

async fn plan_from_visibility_catalog(
    operation: &OperationContext,
    references: &[RepositoryRef],
    visible_ref_names: &[String],
    visibility: &VisibilitySource<'_>,
    request: &UploadPackRequest,
    maximum_objects: u64,
) -> crab_remote_git::Result<Option<PackPlan>> {
    if !request.filter.is_catalog_exact() || !visibility_selection_request_supported(request) {
        return Ok(None);
    }
    if request.haves.is_empty() && matches!(visibility, VisibilitySource::Catalog(_)) {
        return plan_from_visibility_catalog_ordinals(
            operation,
            references,
            visible_ref_names,
            visibility,
            request,
            maximum_objects,
        )
        .await;
    }
    let Some(selection) = visibility_object_selection(
        operation,
        references,
        visible_ref_names,
        visibility,
        request,
        maximum_objects,
    )
    .await?
    else {
        return Ok(None);
    };
    let kinds = match visibility {
        VisibilitySource::Materialized(_) => {
            operation.pinned_object_kinds(&selection.objects).await?
        }
        VisibilitySource::Catalog(_) => {
            let object_bytes = selection
                .objects
                .iter()
                .map(|oid| {
                    oid.as_bytes()
                        .try_into()
                        .map_err(|_| RemoteGitError::Corrupt {
                            stage: CorruptionStage::Locator,
                        })
                })
                .collect::<std::result::Result<Vec<[u8; 20]>, RemoteGitError>>()?;
            let kinds = operation.catalog_object_kinds(&object_bytes).await?;
            kinds.into_iter().map(|kind| kind.map(gix_kind)).collect()
        }
        VisibilitySource::Proven { .. } => {
            return Err(RemoteGitError::InternalInvariant {
                invariant: "a plan without closures attempted to filter one",
            });
        }
    };
    let Some(object_ids) = keep_accepted(references, request, selection.objects, kinds) else {
        return Ok(None);
    };
    Ok(Some(PackPlan {
        wants: request.wants.clone(),
        common_haves: selection.common_haves,
        filter: request.filter.clone(),
        include_tags: request.include_tags,
        object_ids,
        versions: Vec::new(),
        completed: None,
        shallow: Vec::new(),
        unshallow: Vec::new(),
    }))
}

async fn plan_from_visibility_catalog_ordinals(
    operation: &OperationContext,
    references: &[RepositoryRef],
    visible_ref_names: &[String],
    visibility: &VisibilitySource<'_>,
    request: &UploadPackRequest,
    maximum_objects: u64,
) -> crab_remote_git::Result<Option<PackPlan>> {
    let VisibilitySource::Catalog(catalog) = visibility else {
        return Ok(None);
    };
    let visible = visible_ref_names
        .iter()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    let tips = visible_tips(references, visible_ref_names);
    let selected_refs = request.wants.iter().map(|want| tips.get(want).copied());
    let Some(mut selected_refs) = selected_refs.collect::<Option<Vec<_>>>() else {
        return Ok(None);
    };

    for (reference_name, want) in selected_refs.iter().zip(&request.wants) {
        if !visibility
            .contains_in_ref(operation, reference_name, want)
            .await?
        {
            return Err(RemoteGitError::RepositoryState {
                reason: RepositoryStateError::VisibilityProofMismatch,
            });
        }
    }

    let mut selected_refs_owned = selected_refs
        .iter()
        .map(|name| (*name).to_owned())
        .collect::<Vec<_>>();
    let mut ordinals = catalog.ordinals_for_refs(selected_refs_owned.iter().map(String::as_str));
    if request.include_tags {
        let selected = ordinals.iter().copied().collect::<HashSet<_>>();
        let tags = references
            .iter()
            .filter_map(|reference| {
                let peeled = reference.peeled?;
                (reference.name.starts_with("refs/tags/")
                    && visible.contains(reference.name.as_str()))
                .then_some((reference.name.as_str(), peeled))
            })
            .collect::<Vec<_>>();
        let peeled = tags.iter().map(|(_, oid)| *oid).collect::<Vec<_>>();
        let tag_ordinals = operation.catalog_object_ordinals(&peeled).await?;
        for ((name, _), ordinal) in tags.into_iter().zip(tag_ordinals) {
            if ordinal.is_some_and(|ordinal| selected.contains(&ordinal)) {
                selected_refs.push(name);
                selected_refs_owned.push(name.to_owned());
            }
        }
        ordinals = catalog.ordinals_for_refs(selected_refs_owned.iter().map(String::as_str));
    }

    let actual = u64::try_from(ordinals.len()).unwrap_or(u64::MAX);
    if actual > maximum_objects {
        return Err(RemoteGitError::LimitExceeded {
            limit: "upload-pack planned objects",
            actual,
            maximum: maximum_objects,
        });
    }
    let Some(metadata) = operation
        .catalog_object_metadata_by_ordinal(&ordinals)
        .await?
    else {
        tracing::debug!(
            requested_objects = ordinals.len(),
            "published ordinal metadata sidecar is incomplete; using bounded upload-pack traversal"
        );
        return Ok(None);
    };
    if metadata.len() != ordinals.len() || metadata.iter().any(|metadata| metadata.kind.is_none()) {
        tracing::debug!(
            requested_objects = ordinals.len(),
            "published Git object-kind metadata is incomplete; using bounded upload-pack traversal"
        );
        return Ok(None);
    }
    let explicit = explicit_objects(references, &request.wants);
    let explicit = explicit.into_iter().collect::<Vec<_>>();
    let root_ordinals = operation.catalog_object_ordinals(&explicit).await?;
    let root_ordinals = root_ordinals
        .into_iter()
        .collect::<Option<HashSet<_>>>()
        .ok_or(RemoteGitError::Corrupt {
            stage: CorruptionStage::Locator,
        })?;
    let selected_ordinals = catalog_filter_ordinals(
        &request.filter,
        &root_ordinals,
        ordinals.into_iter().zip(metadata),
    );
    let object_ids = operation
        .catalog_object_ids_by_ordinal(&selected_ordinals)
        .await?;
    if object_ids.len() != selected_ordinals.len() || object_ids.iter().any(Option::is_none) {
        return Err(RemoteGitError::Corrupt {
            stage: CorruptionStage::Locator,
        });
    }
    tracing::debug!(
        locator_lookup_mode = "ordinal_metadata",
        requested_objects = selected_ordinals.len(),
        "planned catalog filter from ordinal metadata"
    );
    Ok(Some(PackPlan {
        wants: request.wants.clone(),
        common_haves: Vec::new(),
        filter: request.filter.clone(),
        include_tags: request.include_tags,
        object_ids: object_ids.into_iter().flatten().collect(),
        versions: Vec::new(),
        completed: None,
        shallow: Vec::new(),
        unshallow: Vec::new(),
    }))
}

async fn plan_from_shallow_closure(
    operation: &OperationContext,
    references: &[RepositoryRef],
    visible_ref_names: &[String],
    visibility: &VisibilitySource<'_>,
    request: &UploadPackRequest,
) -> crab_remote_git::Result<Option<PackPlan>> {
    if !shallow_closure_request_supported(request) {
        return Ok(None);
    }
    let Some(depth) = request.deepen else {
        return Ok(None);
    };
    let Some(tip) = request.wants.first().copied() else {
        return Ok(None);
    };
    let Some(selection) = operation.shallow_object_closure(tip, depth).await? else {
        return Ok(None);
    };
    if request.include_tags
        && !shallow_closure_tags_are_complete(references, visible_ref_names, &selection.object_ids)
    {
        return Ok(None);
    }
    if matches!(visibility, VisibilitySource::Materialized(_)) {
        // The catalog-bound closure was built from this already-authorized
        // visible tip and validated against the exact manifest generation.
        // Rechecking every selected OID would turn one immutable entry read
        // into one locator lookup per object for every concurrent shallow clone.
        ensure_visible_objects(
            operation,
            visibility,
            visible_ref_names,
            &selection.object_ids,
        )
        .await?;
    }
    Ok(Some(PackPlan {
        wants: request.wants.clone(),
        common_haves: Vec::new(),
        filter: UploadPackFilter::None,
        include_tags: false,
        object_ids: selection.object_ids,
        versions: Vec::new(),
        completed: None,
        shallow: selection.shallow,
        unshallow: Vec::new(),
    }))
}

fn shallow_closure_request_supported(request: &UploadPackRequest) -> bool {
    request.wants.len() == 1
        && request.haves.is_empty()
        && request.shallow.is_empty()
        && request.deepen.is_some_and(|depth| depth > 0)
        && request.deepen_since.is_none()
        && request.deepen_not.is_empty()
        && !request.deepen_relative
        && matches!(request.filter, UploadPackFilter::None)
}

fn shallow_closure_tags_are_complete(
    references: &[RepositoryRef],
    visible_ref_names: &[String],
    object_ids: &[ObjectId],
) -> bool {
    let selected = object_ids.iter().copied().collect::<HashSet<_>>();
    let visible = visible_ref_names.iter().collect::<HashSet<_>>();
    references
        .iter()
        .filter(|reference| {
            reference.name.starts_with("refs/tags/") && visible.contains(&reference.name)
        })
        .all(|reference| {
            let Some(peeled) = reference.peeled else {
                return false;
            };
            !selected.contains(&peeled) || reference.target == peeled
        })
}

/// Commits Git's walk may visit before local Git selection is cheaper.
///
/// The planner reads each response object from storage, while the native
/// producer downloads the pinned inventory once. A walk that ends within this
/// budget sends a small response. A longer one sends history approaching the
/// whole repository: a shallow client's walk has escaped its boundaries through
/// a merge of older history, or a deep or filtered clone spans much of it.
pub(crate) const NATIVE_FETCH_COMMITS: usize = 1_024;

/// Select Git's native negotiation when the response's commit walk is long.
///
/// Applies, with visible wants, to an existing shallow client's unfiltered,
/// non-deepening fetch with a visible have and boundary, and to a fresh clone
/// with a depth, a filter Git applies without reading other objects, or both.
/// Returns `None`, keeping the object planner and its authorization errors,
/// for other requests, when the kinds that all packs record are enough to filter
/// complete closures, when the walk ends within `NATIVE_FETCH_COMMITS`
/// commits and when the packs don't fit on the local disk that responses may
/// use. Callers generate the response with
/// `RemoteGitRepository::generate_native_fetch_pack`.
pub async fn native_fetch(
    repository: &RemoteGitRepository,
    visibility: &GitVisibilityIndex,
    visible_ref_names: &[String],
    request: &UploadPackRequest,
    cancellation: &CancellationToken,
) -> Result<Option<NativeFetch>> {
    let Some(selection) = native_fetch_selection(
        &repository.refs().entries,
        visibility,
        visible_ref_names,
        request,
    ) else {
        return Ok(None);
    };
    if visibility_selection_request_supported(request)
        && request.filter.is_catalog_exact()
        && repository.tells_object_kinds()
    {
        let tips = visible_tips(&repository.refs().entries, visible_ref_names);
        if request.wants.iter().all(|want| tips.contains_key(want)) {
            return Ok(None);
        }
    }
    if_long(repository, Some(selection), cancellation).await
}

/// Keep Git's own selection if its commit walk is long and this disk has room for the
/// packs.
async fn if_long(
    repository: &RemoteGitRepository,
    selection: Option<NativeFetch>,
    cancellation: &CancellationToken,
) -> Result<Option<NativeFetch>> {
    let Some(selection) = selection else {
        return Ok(None);
    };
    if !repository.can_fetch_natively()? {
        return Ok(None);
    }
    let operation = repository
        .operation(OperationKind::UploadPack, cancellation)
        .await?;
    let long = commit_walk_is_long(&operation, &selection, cancellation).await;
    let long = operation.finish(long).await?;
    tracing::debug!(long, "classified native fetch commit walk");
    Ok(long.then_some(selection))
}

/// Walk commits from the wants the way Git would, until the budget runs out.
///
/// The walk stops at haves and boundaries but not at their ancestors, so
/// commits a deeper shallow client already holds may count. Under a depth it
/// stops at the commits that depth makes shallow.
async fn commit_walk_is_long(
    operation: &OperationContext,
    fetch: &NativeFetch,
    cancellation: &CancellationToken,
) -> crab_remote_git::Result<bool> {
    let haves = fetch.common_haves.iter().copied().collect::<HashSet<_>>();
    let boundaries = fetch.shallow.iter().copied().collect::<HashSet<_>>();
    let last_distance = fetch.deepen.map(|depth| depth.saturating_sub(1));
    let mut seen = fetch.wants.iter().copied().collect::<HashSet<_>>();
    let mut level = fetch
        .wants
        .iter()
        .copied()
        .filter(|oid| !haves.contains(oid))
        .collect::<Vec<_>>();
    let mut distance = 0_u32;
    let mut commits = 0_usize;
    // Level by level, so every commit is reached at its shortest distance.
    while !level.is_empty() {
        let mut next = Vec::new();
        let mut start = 0;
        while start < level.len() {
            if cancellation.is_cancelled() {
                return Err(RemoteGitError::Cancelled);
            }
            let end = level.len().min(start + OBJECT_BATCH_SIZE);
            let batch = level[start..end].to_vec();
            start = end;
            for object in operation.read_objects(&batch).await? {
                match object.kind {
                    gix_object::Kind::Commit => {
                        commits += 1;
                        if commits > NATIVE_FETCH_COMMITS {
                            return Ok(true);
                        }
                        if boundaries.contains(&object.oid)
                            || last_distance.is_some_and(|last| distance >= last)
                        {
                            continue;
                        }
                        let commit =
                            gix_object::CommitRef::from_bytes(&object.data, gix_hash::Kind::Sha1)
                                .map_err(|_| RemoteGitError::Corrupt {
                                stage: CorruptionStage::Commit,
                            })?;
                        next.extend(
                            commit
                                .parents()
                                .filter(|oid| !haves.contains(oid) && seen.insert(*oid)),
                        );
                    }
                    // A tag sits at its target's distance.
                    gix_object::Kind::Tag => {
                        let target =
                            gix_object::TagRef::from_bytes(&object.data, gix_hash::Kind::Sha1)
                                .map_err(|_| RemoteGitError::Corrupt {
                                    stage: CorruptionStage::Tag,
                                })?
                                .target();
                        if !haves.contains(&target) && seen.insert(target) {
                            level.push(target);
                        }
                    }
                    _ => {}
                }
            }
        }
        level = next;
        distance += 1;
    }
    Ok(false)
}

/// Describe a request to Git as if its client had nothing. Returns `None` if Git
/// cannot select what the request asks for.
fn native_request(
    references: &[RepositoryRef],
    visible_ref_names: &[String],
    request: &UploadPackRequest,
) -> Option<NativeFetch> {
    if request.wants.is_empty()
        || request.deepen == Some(0)
        || request.deepen_since.is_some()
        || !request.deepen_not.is_empty()
        || request.deepen_relative
    {
        return None;
    }
    let filter = native_filter(&request.filter)?;
    let visible_refs = visible_ref_names
        .iter()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    let included_tags = if request.include_tags {
        references
            .iter()
            .filter(|reference| {
                reference.name.starts_with("refs/tags/")
                    && visible_refs.contains(reference.name.as_str())
            })
            .filter_map(|reference| {
                reference.peeled.map(|peeled| IncludedTag {
                    target: reference.target,
                    peeled,
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    Some(NativeFetch {
        wants: request.wants.clone(),
        deepen: request.deepen,
        filter,
        included_tags,
        ..NativeFetch::default()
    })
}

fn native_fetch_selection(
    references: &[RepositoryRef],
    visibility: &GitVisibilityIndex,
    visible_ref_names: &[String],
    request: &UploadPackRequest,
) -> Option<NativeFetch> {
    let fetch = native_request(references, visible_ref_names, request)?;
    let visible = |oid: &ObjectId| {
        <[u8; 20]>::try_from(oid.as_bytes()).is_ok_and(|oid| {
            visibility.contains_for_refs(visible_ref_names.iter().map(String::as_str), &oid)
        })
    };
    let tips = visible_tips(references, visible_ref_names);
    let mut wants = request.wants.iter();
    if !wants.all(|want| tips.contains_key(want) || visible(want)) {
        return None;
    }
    let is_plain = fetch.deepen.is_none() && fetch.filter.is_none();
    if request.haves.is_empty() && request.shallow.is_empty() {
        // A clone without depth or filter takes the complete-closure paths.
        return (!is_plain).then_some(fetch);
    }
    // An existing shallow client's ordinary fetch, whose walk merges of older history
    // take past its boundaries.
    if !is_plain {
        return None;
    }
    let mut seen = HashSet::new();
    let common_haves = request
        .haves
        .iter()
        .copied()
        .filter(|oid| visible(oid) && seen.insert(*oid))
        .collect::<Vec<_>>();
    // Visible wants reach only visible commits, so a boundary outside every visible
    // closure cannot cut Git's walk.
    let shallow = request
        .shallow
        .iter()
        .copied()
        .filter(visible)
        .collect::<Vec<_>>();
    if common_haves.is_empty() || shallow.is_empty() {
        return None;
    }
    Some(NativeFetch {
        common_haves,
        shallow,
        ..fetch
    })
}

/// The filter-spec Git applies to a native fetch, or `None` when Crab must
/// apply the filter itself.
///
/// A sparse filter reads its specification from a blob, which Git would take
/// from the pinned inventory without Crab's generation authorization.
pub(crate) fn native_filter(filter: &UploadPackFilter) -> Option<Option<String>> {
    fn native(filter: &UploadPackFilter) -> bool {
        match filter {
            UploadPackFilter::Sparse { .. } => false,
            UploadPackFilter::Combine(filters) => filters.iter().all(native),
            _ => true,
        }
    }
    match filter {
        UploadPackFilter::None => Some(None),
        filter => native(filter).then(|| Some(filter.canonical_spec())),
    }
}

async fn plan_from_visibility_source(
    references: &[RepositoryRef],
    visible_ref_names: &[String],
    visibility: &VisibilitySource<'_>,
    operation: &OperationContext,
    request: &UploadPackRequest,
    maximum_objects: u64,
) -> crab_remote_git::Result<Option<PackPlan>> {
    if !visibility_selection_request_supported(request)
        || !matches!(request.filter, UploadPackFilter::None)
    {
        return Ok(None);
    }

    let Some(selection) = visibility_object_selection(
        operation,
        references,
        visible_ref_names,
        visibility,
        request,
        maximum_objects,
    )
    .await?
    else {
        return Ok(None);
    };

    Ok(Some(PackPlan {
        wants: request.wants.clone(),
        common_haves: selection.common_haves,
        filter: request.filter.clone(),
        include_tags: request.include_tags,
        object_ids: selection.objects,
        versions: Vec::new(),
        completed: None,
        shallow: Vec::new(),
        unshallow: Vec::new(),
    }))
}

#[derive(Debug, Clone)]
struct QueueItem {
    oid: ObjectId,
    depth: TraversalDepth,
    tree_depth: u32,
    path: Vec<u8>,
    follow_children: bool,
    known_kind: Option<gix_object::Kind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum QueueKey {
    Object(ObjectId),
    Context {
        oid: ObjectId,
        depth: Option<TraversalDepth>,
        tree_depth: Option<u32>,
        path: Option<Vec<u8>>,
        follow_children: bool,
        known_kind: Option<gix_object::Kind>,
    },
}

/// Traversal context that can change what a queued object selects. The queue
/// key drops every other field: keeping commit distances without a shallow
/// selector walks each merge path of a history separately.
#[derive(Debug, Clone, Copy, Default)]
struct QueueContext {
    commit_depth: bool,
    tree_depth: bool,
    path: bool,
}

impl QueueContext {
    fn for_request(request: &UploadPackRequest) -> Self {
        Self {
            // A shallow boundary without a depth update is OID-defined, and
            // breadth-first order reaches every commit at its least distance.
            commit_depth: request.deepen_relative
                || (!request.shallow.is_empty() && request.deepen.is_some()),
            tree_depth: filter_any(&request.filter, |filter| {
                matches!(filter, UploadPackFilter::TreeDepth(_))
            }),
            path: filter_any(&request.filter, |filter| {
                matches!(filter, UploadPackFilter::Sparse { .. })
            }),
        }
    }

    fn key(self, item: &QueueItem) -> QueueKey {
        if !(self.commit_depth || self.tree_depth || self.path) {
            return QueueKey::Object(item.oid);
        }
        // Trees and blobs pass commit distances on to their entries unread.
        let tree_or_blob = matches!(
            item.known_kind,
            Some(gix_object::Kind::Tree | gix_object::Kind::Blob)
        );
        QueueKey::Context {
            oid: item.oid,
            depth: (self.commit_depth && !tree_or_blob).then_some(item.depth),
            tree_depth: self.tree_depth.then_some(item.tree_depth),
            path: self.path.then(|| item.path.clone()),
            follow_children: item.follow_children,
            known_kind: item.known_kind,
        }
    }
}

struct SparseMatchers {
    patterns: HashMap<ObjectId, gix_ignore::Search>,
}

async fn prepare_sparse_matchers(
    operation: &OperationContext,
    visibility: &VisibilitySource<'_>,
    visible_ref_names: &[String],
    filter: &UploadPackFilter,
) -> crab_remote_git::Result<SparseMatchers> {
    let mut sparse_oids = Vec::new();
    collect_sparse_oids(filter, &mut sparse_oids);
    sparse_oids.sort_unstable();
    sparse_oids.dedup();

    let mut patterns = HashMap::with_capacity(sparse_oids.len());
    for oid in sparse_oids {
        ensure_visible_objects(operation, visibility, visible_ref_names, &[oid]).await?;
        let object = operation.read_object(oid).await?;
        if object.kind != gix_object::Kind::Blob {
            return Err(RemoteGitError::InternalInvariant {
                invariant: "sparse filter specification is not a blob",
            });
        }
        let mut search = gix_ignore::Search::default();
        search.add_patterns_buffer(
            object.data.as_ref(),
            "sparse-checkout",
            None,
            gix_ignore::search::Ignore::default(),
        );
        patterns.insert(oid, search);
    }
    Ok(SparseMatchers { patterns })
}

fn collect_sparse_oids(filter: &UploadPackFilter, output: &mut Vec<ObjectId>) {
    match filter {
        UploadPackFilter::Sparse { oid } => output.push(*oid),
        UploadPackFilter::Combine(filters) => {
            for filter in filters {
                collect_sparse_oids(filter, output);
            }
        }
        _ => {}
    }
}

fn filter_accepts(
    filter: &UploadPackFilter,
    object: &RemoteGitObject,
    item: &QueueItem,
    sparse_matchers: &SparseMatchers,
) -> bool {
    filter_accepts_metadata(
        filter,
        object.kind,
        u64::try_from(object.data.len()).unwrap_or(u64::MAX),
        item,
        sparse_matchers,
    )
}

fn filter_accepts_metadata(
    filter: &UploadPackFilter,
    kind: gix_object::Kind,
    size: u64,
    item: &QueueItem,
    sparse_matchers: &SparseMatchers,
) -> bool {
    match filter {
        UploadPackFilter::None => true,
        UploadPackFilter::BlobNone => kind != gix_object::Kind::Blob,
        UploadPackFilter::BlobLimit(limit) => kind != gix_object::Kind::Blob || size < *limit,
        UploadPackFilter::ObjectType(expected) => expected.matches(kind),
        UploadPackFilter::TreeDepth(depth) => {
            !matches!(kind, gix_object::Kind::Tree | gix_object::Kind::Blob)
                || item.tree_depth < *depth
        }
        UploadPackFilter::Sparse { oid } => {
            kind != gix_object::Kind::Blob || sparse_path_matches(sparse_matchers, oid, &item.path)
        }
        UploadPackFilter::Combine(filters) => filters
            .iter()
            .all(|filter| filter_accepts_metadata(filter, kind, size, item, sparse_matchers)),
    }
}

fn filter_requires_blob_size(filter: &UploadPackFilter) -> bool {
    match filter {
        UploadPackFilter::BlobLimit(_) => true,
        UploadPackFilter::Combine(filters) => filters.iter().any(filter_requires_blob_size),
        _ => false,
    }
}

fn filter_rejects_known_blob_without_size(
    filter: &UploadPackFilter,
    item: &QueueItem,
    sparse_matchers: &SparseMatchers,
) -> bool {
    match filter {
        UploadPackFilter::None | UploadPackFilter::BlobLimit(_) => false,
        UploadPackFilter::BlobNone => true,
        UploadPackFilter::ObjectType(expected) => !expected.matches(gix_object::Kind::Blob),
        UploadPackFilter::TreeDepth(depth) => item.tree_depth >= *depth,
        UploadPackFilter::Sparse { oid } => !sparse_path_matches(sparse_matchers, oid, &item.path),
        UploadPackFilter::Combine(filters) => filters
            .iter()
            .any(|filter| filter_rejects_known_blob_without_size(filter, item, sparse_matchers)),
    }
}

fn filter_any(filter: &UploadPackFilter, matches: fn(&UploadPackFilter) -> bool) -> bool {
    match filter {
        UploadPackFilter::Combine(filters) => {
            filters.iter().any(|filter| filter_any(filter, matches))
        }
        filter => matches(filter),
    }
}

async fn ensure_visible_objects(
    operation: &OperationContext,
    visibility: &VisibilitySource<'_>,
    visible_ref_names: &[String],
    object_ids: &[ObjectId],
) -> crab_remote_git::Result<()> {
    if visibility
        .contains_for_refs(operation, visible_ref_names, object_ids)
        .await?
        .into_iter()
        .any(|visible| !visible)
    {
        return Err(RemoteGitError::AuthorizationDenied);
    }
    Ok(())
}

async fn admit_batch_source(
    operation: &OperationContext,
    visibility: &VisibilitySource<'_>,
    visible_ref_names: &[String],
    batch: &[QueueItem],
) -> crab_remote_git::Result<Vec<ObjectId>> {
    let object_ids = batch.iter().map(|item| item.oid).collect::<Vec<_>>();
    ensure_visible_objects(operation, visibility, visible_ref_names, &object_ids).await?;
    Ok(object_ids)
}

#[cfg(test)]
fn admit_batch(
    visibility: &GitVisibilityIndex,
    visible_ref_names: &[String],
    batch: &[QueueItem],
) -> crab_remote_git::Result<Vec<ObjectId>> {
    let object_ids = batch.iter().map(|item| item.oid).collect::<Vec<_>>();
    if object_ids.iter().any(|oid| {
        oid.as_bytes().try_into().ok().is_none_or(|oid| {
            !visibility.contains_for_refs(visible_ref_names.iter().map(String::as_str), &oid)
        })
    }) {
        return Err(RemoteGitError::AuthorizationDenied);
    }
    Ok(object_ids)
}

async fn special_parent_allowed(
    operation: Option<&OperationContext>,
    parent: ObjectId,
    request: &UploadPackRequest,
    excluded_commits: &HashSet<ObjectId>,
    cancellation: &CancellationToken,
) -> crab_remote_git::Result<bool> {
    if cancellation.is_cancelled() {
        return Err(RemoteGitError::Cancelled);
    }
    if excluded_commits.contains(&parent) {
        return Ok(false);
    }
    let Some(since) = request.deepen_since else {
        return Ok(true);
    };
    let operation = operation.ok_or(RemoteGitError::InternalInvariant {
        invariant: "timestamp-bounded traversal has no operation",
    })?;
    let object = operation.read_object(parent).await?;
    if object.kind != gix_object::Kind::Commit {
        return Err(RemoteGitError::Corrupt {
            stage: CorruptionStage::Commit,
        });
    }
    let commit =
        gix_object::CommitRef::from_bytes(&object.data, gix_hash::Kind::Sha1).map_err(|_| {
            RemoteGitError::Corrupt {
                stage: CorruptionStage::Commit,
            }
        })?;
    Ok(commit
        .time()
        .map_err(|_| RemoteGitError::Corrupt {
            stage: CorruptionStage::Commit,
        })?
        .seconds
        >= since)
}

async fn resolve_excluded_commits(
    repository: &RemoteGitRepository,
    operation: &OperationContext,
    visible_ref_names: &[String],
    references: &[String],
    cancellation: &CancellationToken,
) -> crab_remote_git::Result<HashSet<ObjectId>> {
    if references.is_empty() {
        return Ok(HashSet::new());
    }
    let visible = visible_ref_names.iter().collect::<HashSet<_>>();
    let mut queue = VecDeque::new();
    let mut excluded = HashSet::new();
    for name in references {
        let resolved = repository
            .resolve(&Revision::Reference(name.clone()), operation)
            .await?;
        if resolved
            .reference
            .as_ref()
            .is_none_or(|reference| !visible.contains(reference))
        {
            return Err(RemoteGitError::AuthorizationDenied);
        }
        queue.push_back(resolved.commit);
    }
    while let Some(oid) = queue.pop_front() {
        if cancellation.is_cancelled() {
            return Err(RemoteGitError::Cancelled);
        }
        if !excluded.insert(oid) {
            continue;
        }
        let object = operation.read_object(oid).await?;
        if object.kind != gix_object::Kind::Commit {
            return Err(RemoteGitError::Corrupt {
                stage: CorruptionStage::Commit,
            });
        }
        let commit = gix_object::CommitRef::from_bytes(&object.data, gix_hash::Kind::Sha1)
            .map_err(|_| RemoteGitError::Corrupt {
                stage: CorruptionStage::Commit,
            })?;
        queue.extend(commit.parents());
        if u64::try_from(excluded.len()).unwrap_or(u64::MAX) > operation.max_logical_objects() {
            return Err(RemoteGitError::LimitExceeded {
                limit: "deepen-not excluded commits",
                actual: u64::try_from(excluded.len()).unwrap_or(u64::MAX),
                maximum: operation.max_logical_objects(),
            });
        }
    }
    Ok(excluded)
}

#[expect(
    clippy::too_many_arguments,
    reason = "object traversal carries the bounded protocol policy explicitly"
)]
async fn enqueue_children(
    object: &RemoteGitObject,
    item: &QueueItem,
    request: &UploadPackRequest,
    maximum_objects: u64,
    existing_shallow: &HashSet<ObjectId>,
    operation: Option<&OperationContext>,
    excluded_commits: &HashSet<ObjectId>,
    sparse_matchers: &SparseMatchers,
    queue: &mut VecDeque<QueueItem>,
    queued: &mut HashSet<QueueKey>,
    shallow: &mut HashSet<ObjectId>,
    unshallow: &mut HashSet<ObjectId>,
    cancellation: &CancellationToken,
    queue_context: QueueContext,
) -> crab_remote_git::Result<()> {
    if cancellation.is_cancelled() {
        return Err(RemoteGitError::Cancelled);
    }
    if !item.follow_children {
        return Ok(());
    }
    match object.kind {
        gix_object::Kind::Commit => {
            let commit = gix_object::CommitRef::from_bytes(&object.data, gix_hash::Kind::Sha1)
                .map_err(|_| RemoteGitError::Corrupt {
                    stage: CorruptionStage::Commit,
                })?;
            enqueue(
                QueueItem {
                    oid: commit.tree(),
                    depth: item.depth,
                    tree_depth: 0,
                    path: Vec::new(),
                    follow_children: true,
                    known_kind: Some(gix_object::Kind::Tree),
                },
                queue,
                queued,
                maximum_objects,
                queue_context,
            )?;
            match item.depth {
                TraversalDepth::RelativeBoundary => {
                    if existing_shallow.contains(&item.oid) {
                        unshallow.insert(item.oid);
                        for parent in commit.parents() {
                            if !special_parent_allowed(
                                operation,
                                parent,
                                request,
                                excluded_commits,
                                cancellation,
                            )
                            .await?
                            {
                                shallow.insert(item.oid);
                                continue;
                            }
                            enqueue(
                                QueueItem {
                                    oid: parent,
                                    depth: TraversalDepth::Relative(0),
                                    tree_depth: 0,
                                    path: Vec::new(),
                                    follow_children: true,
                                    known_kind: Some(gix_object::Kind::Commit),
                                },
                                queue,
                                queued,
                                maximum_objects,
                                queue_context,
                            )?;
                        }
                    } else {
                        for parent in commit.parents() {
                            if !special_parent_allowed(
                                operation,
                                parent,
                                request,
                                excluded_commits,
                                cancellation,
                            )
                            .await?
                            {
                                shallow.insert(item.oid);
                                continue;
                            }
                            enqueue(
                                QueueItem {
                                    oid: parent,
                                    depth: TraversalDepth::RelativeBoundary,
                                    tree_depth: 0,
                                    path: Vec::new(),
                                    follow_children: true,
                                    known_kind: Some(gix_object::Kind::Commit),
                                },
                                queue,
                                queued,
                                maximum_objects,
                                queue_context,
                            )?;
                        }
                    }
                }
                TraversalDepth::Absolute(distance) => {
                    let mut selector_crossed_boundary = false;
                    if existing_shallow.contains(&item.oid) {
                        if let Some(limit) = request.deepen {
                            if distance.saturating_add(1) >= limit {
                                return Ok(());
                            }
                            unshallow.insert(item.oid);
                        } else if request.deepen_since.is_some() || !request.deepen_not.is_empty() {
                            selector_crossed_boundary = true;
                        } else {
                            return Ok(());
                        }
                    } else if let Some(limit) = request.deepen
                        && distance.saturating_add(1) >= limit
                    {
                        shallow.insert(item.oid);
                        return Ok(());
                    }
                    for parent in commit.parents() {
                        if !special_parent_allowed(
                            operation,
                            parent,
                            request,
                            excluded_commits,
                            cancellation,
                        )
                        .await?
                        {
                            shallow.insert(item.oid);
                            continue;
                        }
                        enqueue(
                            QueueItem {
                                oid: parent,
                                depth: TraversalDepth::Absolute(distance.saturating_add(1)),
                                tree_depth: 0,
                                path: Vec::new(),
                                follow_children: true,
                                known_kind: Some(gix_object::Kind::Commit),
                            },
                            queue,
                            queued,
                            maximum_objects,
                            queue_context,
                        )?;
                    }
                    if selector_crossed_boundary && !shallow.contains(&item.oid) {
                        unshallow.insert(item.oid);
                    }
                }
                TraversalDepth::Relative(distance) => {
                    if let Some(limit) = request.deepen
                        && distance.saturating_add(1) >= limit
                    {
                        shallow.insert(item.oid);
                        return Ok(());
                    }
                    for parent in commit.parents() {
                        if !special_parent_allowed(
                            operation,
                            parent,
                            request,
                            excluded_commits,
                            cancellation,
                        )
                        .await?
                        {
                            shallow.insert(item.oid);
                            continue;
                        }
                        enqueue(
                            QueueItem {
                                oid: parent,
                                depth: TraversalDepth::Relative(distance.saturating_add(1)),
                                tree_depth: 0,
                                path: Vec::new(),
                                follow_children: true,
                                known_kind: Some(gix_object::Kind::Commit),
                            },
                            queue,
                            queued,
                            maximum_objects,
                            queue_context,
                        )?;
                    }
                }
            }
        }
        gix_object::Kind::Tree => {
            let tree = gix_object::TreeRef::from_bytes(&object.data, gix_hash::Kind::Sha1)
                .map_err(|_| RemoteGitError::Corrupt {
                    stage: CorruptionStage::Tree,
                })?;
            for entry in tree.entries {
                let mut path = item.path.clone();
                if !path.is_empty() {
                    path.push(b'/');
                }
                path.extend_from_slice(entry.filename.as_ref());
                let tree_depth = item.tree_depth.saturating_add(1);
                let (follow_children, should_enqueue) = if entry.mode.is_tree() {
                    (
                        true,
                        filter_may_have_tree_descendant(&request.filter, tree_depth),
                    )
                } else if entry.mode.is_blob_or_symlink() {
                    (
                        false,
                        filter_may_include_blob(
                            &request.filter,
                            tree_depth,
                            &path,
                            sparse_matchers,
                        ),
                    )
                } else if entry.mode.is_commit() {
                    // A gitlink names a submodule commit object, but that
                    // object and its history belong to another repository.
                    (false, false)
                } else {
                    (false, false)
                };
                if should_enqueue {
                    enqueue(
                        QueueItem {
                            oid: entry.oid.to_owned(),
                            depth: item.depth,
                            tree_depth,
                            path,
                            follow_children,
                            known_kind: if entry.mode.is_tree() {
                                Some(gix_object::Kind::Tree)
                            } else if entry.mode.is_blob_or_symlink() {
                                Some(gix_object::Kind::Blob)
                            } else if entry.mode.is_commit() {
                                Some(gix_object::Kind::Commit)
                            } else {
                                None
                            },
                        },
                        queue,
                        queued,
                        maximum_objects,
                        queue_context,
                    )?;
                }
            }
        }
        gix_object::Kind::Tag => {
            let tag = gix_object::TagRef::from_bytes(&object.data, gix_hash::Kind::Sha1).map_err(
                |_| RemoteGitError::Corrupt {
                    stage: CorruptionStage::Tag,
                },
            )?;
            if tag.target_kind != gix_object::Kind::Blob || !request.filter.contains_blob_none() {
                enqueue(
                    QueueItem {
                        oid: tag.target(),
                        depth: item.depth,
                        tree_depth: 0,
                        path: Vec::new(),
                        follow_children: true,
                        known_kind: Some(tag.target_kind),
                    },
                    queue,
                    queued,
                    maximum_objects,
                    queue_context,
                )?;
            }
        }
        gix_object::Kind::Blob => {}
    }
    Ok(())
}

fn filter_may_include_blob(
    filter: &UploadPackFilter,
    tree_depth: u32,
    path: &[u8],
    sparse_matchers: &SparseMatchers,
) -> bool {
    match filter {
        UploadPackFilter::None | UploadPackFilter::BlobLimit(_) => true,
        UploadPackFilter::BlobNone => false,
        UploadPackFilter::ObjectType(kind) => *kind == UploadPackObjectType::Blob,
        UploadPackFilter::TreeDepth(depth) => tree_depth < *depth,
        UploadPackFilter::Sparse { oid } => sparse_path_matches(sparse_matchers, oid, path),
        UploadPackFilter::Combine(filters) => filters
            .iter()
            .all(|filter| filter_may_include_blob(filter, tree_depth, path, sparse_matchers)),
    }
}

fn filter_may_have_tree_descendant(filter: &UploadPackFilter, tree_depth: u32) -> bool {
    match filter {
        UploadPackFilter::None
        | UploadPackFilter::BlobNone
        | UploadPackFilter::BlobLimit(_)
        | UploadPackFilter::Sparse { .. } => true,
        UploadPackFilter::ObjectType(kind) => {
            matches!(
                kind,
                UploadPackObjectType::Blob | UploadPackObjectType::Tree
            )
        }
        UploadPackFilter::TreeDepth(depth) => tree_depth < *depth,
        UploadPackFilter::Combine(filters) => filters
            .iter()
            .all(|filter| filter_may_have_tree_descendant(filter, tree_depth)),
    }
}

fn sparse_path_matches(sparse_matchers: &SparseMatchers, oid: &ObjectId, path: &[u8]) -> bool {
    let Some(search) = sparse_matchers.patterns.get(oid) else {
        return false;
    };
    let mut selected = false;
    let mut prefix = Vec::with_capacity(path.len());
    for (index, component) in path.split(|byte| *byte == b'/').enumerate() {
        if index > 0 {
            prefix.push(b'/');
        }
        prefix.extend_from_slice(component);
        let is_directory = prefix.len() < path.len();
        if let Some(matched) = search.pattern_matching_relative_path(
            prefix.as_bstr(),
            Some(is_directory),
            gix_ignore::glob::pattern::Case::Sensitive,
        ) {
            selected = !matched.pattern.is_negative();
        }
    }
    selected
}

fn enqueue(
    item: QueueItem,
    queue: &mut VecDeque<QueueItem>,
    queued: &mut HashSet<QueueKey>,
    maximum_objects: u64,
    queue_context: QueueContext,
) -> crab_remote_git::Result<()> {
    let key = queue_context.key(&item);
    if queued.contains(&key) {
        return Ok(());
    }
    let actual = u64::try_from(queued.len()).unwrap_or(u64::MAX);
    if actual >= maximum_objects {
        return Err(RemoteGitError::LimitExceeded {
            limit: "upload-pack traversal objects",
            actual: actual.saturating_add(1),
            maximum: maximum_objects,
        });
    }
    queued.insert(key);
    queue.push_back(item);
    Ok(())
}

/// Maximum lifetime of an explicit Git repository transfer.
pub const UPLOAD_PACK_MAX_DURATION: std::time::Duration =
    std::time::Duration::from_secs(2 * 60 * 60);

/// Return the bounded transfer profile shared by Git transports, separate from interactive reads.
pub fn upload_pack_repository_options() -> crab_remote_git::Result<RepositoryOptions> {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;
    // Imports store the largest objects.
    let object = ObjectLimits::for_objects_of(256 * MIB);
    let operation = OperationLimits {
        // Upload-pack is an explicit repository transfer. Its bounded profile must cover the
        // largest supported visibility generation without weakening interactive read defaults.
        max_duration: UPLOAD_PACK_MAX_DURATION,
        max_logical_objects: crab_metadata::git_visibility::MAX_GIT_VISIBILITY_OBJECTS,
        max_storage_requests: crab_metadata::git_visibility::MAX_GIT_VISIBILITY_OBJECTS,
        max_fetched_bytes: 64 * GIB,
        max_inflated_bytes: 128 * GIB,
        max_response_bytes: 16 * GIB,
        ..OperationLimits::default()
    };
    RepositoryOptions::new(object, operation)
}

#[cfg(test)]
#[path = "upload_pack_tests.rs"]
mod tests;
