use std::collections::BTreeMap;
use std::sync::Arc;

use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::capsule_protocol::{
    Capsule, CapsuleGitPackDescriptor, CapsuleSectionKind, CapsuleSectionLocation,
    CapsuleTransaction, CapsuleVisibilityDelta, DetachedPackCapsule, PackMemberDescriptor,
    PackRange, PackSourceDescriptor, PackSourceKind, PointerCatalog,
};
use crate::error::{MetadataError, Result};
use crate::validation::validate_content_hash;

const RUN_MAGIC: &[u8; 8] = b"CRBRUN01";
const RUN_VERSION: u32 = 1;
const RUN_TRAILER_BYTES: usize = 8 + 32 + RUN_MAGIC.len();
pub(super) const MAX_RUN_FOOTER_BYTES: usize = 8 * 1024 * 1024;
/// Largest number of push capsules coalesced before a repository checkpoint.
pub const MAX_CAPSULES_PER_RUN: usize = 512;

/// Capsule identity and resident sections needed to describe it inside a run.
///
/// Run metadata never reads Git pack bytes, so a streamed capsule whose pack is
/// not resident encodes the same run footer and metadata as a complete capsule.
pub(super) trait CapsuleSource {
    fn byte_len(&self) -> u64;

    fn hash(&self) -> &str;

    fn transaction_id(&self) -> &str;

    fn base_root_digest(&self) -> &str;

    fn sections(&self) -> &[CapsuleSectionLocation];

    fn git_packs(&self) -> &[CapsuleGitPackDescriptor];

    fn section_bytes(&self, section: u32) -> Result<Bytes>;
}

impl CapsuleSource for Capsule {
    fn byte_len(&self) -> u64 {
        self.bytes().len() as u64
    }

    fn hash(&self) -> &str {
        Capsule::hash(self)
    }

    fn transaction_id(&self) -> &str {
        Capsule::transaction_id(self)
    }

    fn base_root_digest(&self) -> &str {
        Capsule::base_root_digest(self)
    }

    fn sections(&self) -> &[CapsuleSectionLocation] {
        Capsule::sections(self)
    }

    fn git_packs(&self) -> &[CapsuleGitPackDescriptor] {
        Capsule::git_packs(self)
    }

    fn section_bytes(&self, section: u32) -> Result<Bytes> {
        Capsule::section_bytes(self, section)
    }
}

impl CapsuleSource for DetachedPackCapsule {
    fn byte_len(&self) -> u64 {
        self.len()
    }

    fn hash(&self) -> &str {
        DetachedPackCapsule::hash(self)
    }

    fn transaction_id(&self) -> &str {
        DetachedPackCapsule::transaction_id(self)
    }

    fn base_root_digest(&self) -> &str {
        DetachedPackCapsule::base_root_digest(self)
    }

    fn sections(&self) -> &[CapsuleSectionLocation] {
        DetachedPackCapsule::sections(self)
    }

    fn git_packs(&self) -> &[CapsuleGitPackDescriptor] {
        DetachedPackCapsule::git_packs(self)
    }

    fn section_bytes(&self, section: u32) -> Result<Bytes> {
        DetachedPackCapsule::section_bytes(self, section)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RunCapsuleLocation {
    offset: u64,
    length: u64,
    hash: String,
    transaction_id: String,
    base_root_digest: String,
    transaction: RunSectionLocation,
    #[serde(default)]
    visibility: Option<RunSectionLocation>,
    #[serde(default)]
    catalog: Option<RunSectionLocation>,
    control: RunControlSections,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RunSectionLocation {
    offset: u64,
    length: u64,
    hash: String,
}

/// Duplicated control bytes authenticated by the run footer.
///
/// The nested capsule body remains immutable and range-addressable, but warm
/// readers must not issue one object-store range request per control section.
/// Keeping these bounded sections in the run footer makes one suffix read the
/// complete transaction/ref proof while the footer's ranges still bind each
/// byte to its original capsule section. An optional section with a committed
/// range but no bytes is intentionally detached and loaded from that range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RunControlSections {
    transaction: Vec<u8>,
    visibility_pages: Option<super::visibility::VisibilityPages>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CapsuleRunFooter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bundle: Option<RunSectionLocation>,
    #[serde(default, skip_serializing_if = "super::RefHistory::is_empty")]
    history: super::RefHistory,
    version: u32,
    level: u8,
    capsules: Vec<RunCapsuleLocation>,
    git_packs: Vec<PackMemberDescriptor>,
    index_pool: Option<RunSectionLocation>,
    visibility_pool: Option<RunSectionLocation>,
    #[serde(default)]
    admission: Option<RunSectionLocation>,
    admission_pages: Option<AdmissionPages>,
    catalog: Option<RunSectionLocation>,
    catalog_pages: Option<CatalogPages>,
}

mod admission;
mod bundle;
pub use bundle::RunBundle;
pub(in crate::capsule_protocol) mod catalog;
mod visibility_pool;
use admission::AdmissionPages;
pub use admission::CapsuleRunAdmission;
#[cfg(feature = "storage")]
pub use admission::CapsuleRunAdmissionReader;
use catalog::CatalogPages;
#[cfg(feature = "storage")]
pub use catalog::RunCatalogSource;

/// Immutable bounded run of complete push capsules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapsuleRun {
    bytes: Bytes,
    hash: String,
    footer: CapsuleRunFooter,
    footer_length: u64,
    capsules: Vec<Capsule>,
    git_packs: Vec<PackMemberDescriptor>,
    admission: Option<Arc<CapsuleRunAdmission>>,
}

/// Authenticated control-only view of one capsule run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapsuleRunControl {
    bundle: Option<RunSectionLocation>,
    pub(super) history: super::RefHistory,
    hash: String,
    object_size: u64,
    control_offset: u64,
    control_size: u64,
    level: u8,
    footer_hash: String,
    capsules: Vec<CapsuleControlLocation>,
    git_packs: Vec<PackMemberDescriptor>,
    index_pool: Option<RunSectionLocation>,
    visibility_pool: Option<RunSectionLocation>,
    admission: Option<Arc<CapsuleRunAdmission>>,
    admission_info: Option<(RunSectionLocation, AdmissionPages)>,
    catalog_info: Option<(RunSectionLocation, CatalogPages)>,
}

/// Ranges for the transaction and optional metadata sections of one capsule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapsuleControlLocation {
    hash: String,
    capsule_range: std::ops::Range<u64>,
    transaction_id: String,
    base_root_digest: String,
    transaction: PackRange,
    visibility: Option<PackRange>,
    catalog: Option<PackRange>,
    transaction_bytes: Bytes,
    visibility_pages: Option<super::visibility::VisibilityPages>,
}

/// Transaction and metadata sections needed to validate a run without reading
/// its Git/file payload sections.
///
/// Copies share the decoded record, so every view of one history can keep them.
#[derive(Debug, Clone)]
pub struct CapsuleControl {
    record: Arc<ControlRecord>,
    visibility: Option<ControlVisibility>,
    #[cfg(feature = "storage")]
    catalog: Option<PointerCatalog>,
    #[cfg(feature = "storage")]
    catalog_origin: Option<Arc<(object_store::path::Path, PackRange)>>,
}

/// Authenticated capsule identity. Equal records commit to the same evidence.
#[derive(Debug, PartialEq, Eq)]
struct ControlRecord {
    hash: String,
    transaction_id: String,
    base_root_digest: String,
    transaction: CapsuleTransaction,
    visibility: Option<(u64, String, super::visibility::VisibilityPages)>,
    catalog: Option<(u64, String)>,
    git_packs: Vec<PackMemberDescriptor>,
}

#[derive(Debug, Clone)]
enum ControlVisibility {
    #[cfg(any(feature = "storage", test))]
    Complete(std::sync::Arc<CapsuleVisibilityDelta>),
    #[cfg(feature = "storage")]
    Paged(std::sync::Arc<super::visibility::CapsuleVisibilityReader>),
}

impl PartialEq for CapsuleControl {
    fn eq(&self, other: &Self) -> bool {
        // Transport origins and visibility materialization are not capsule
        // identity. Compare catalog/visibility commitments and roots so
        // compaction can relocate bytes without hiding conflicting evidence.
        self.record == other.record
    }
}

impl Eq for CapsuleControl {}

impl CapsuleRunControl {
    /// Decode complete control and admission bytes from the authenticated suffix.
    pub fn decode_suffix(
        bytes: Bytes,
        object_size: u64,
        expected_hash: &str,
        expected_level: u8,
        expected_transactions: &[String],
        expected_newest_base: &str,
    ) -> Result<Self> {
        let offset = object_size
            .checked_sub(bytes.len() as u64)
            .ok_or_else(|| corrupt("capsule run suffix starts outside its object"))?;
        Self::decode_control(
            bytes,
            object_size,
            expected_hash,
            expected_level,
            expected_transactions,
            expected_newest_base,
            offset,
        )
    }

    #[cfg(feature = "storage")]
    pub(crate) fn footer_range(
        trailer: &[u8],
        pointer: &crate::capsule_protocol::CapsulePointer,
    ) -> Result<std::ops::Range<u64>> {
        if trailer.len() != RUN_TRAILER_BYTES || &trailer[40..] != RUN_MAGIC {
            return Err(corrupt("capsule run footer trailer is invalid"));
        }
        let length = u64::from_be_bytes(
            trailer[..8]
                .try_into()
                .map_err(|_| corrupt("capsule run footer length is invalid"))?,
        );
        let hash = blake3::Hash::from_bytes(
            trailer[8..40]
                .try_into()
                .map_err(|_| corrupt("capsule run footer hash is invalid"))?,
        );
        if length == 0
            || length > MAX_RUN_FOOTER_BYTES as u64
            || hash.to_hex().as_str() != pointer.footer_hash()
        {
            return Err(corrupt(
                "capsule run footer trailer does not match its pointer",
            ));
        }
        let start = pointer
            .size()
            .checked_sub(RUN_TRAILER_BYTES as u64)
            .and_then(|end| end.checked_sub(length))
            .ok_or_else(|| corrupt("capsule run footer range overflows"))?;
        if start < pointer.control_offset() {
            return Err(corrupt(
                "capsule run footer starts outside its control range",
            ));
        }
        Ok(start..pointer.size())
    }

    #[cfg(feature = "storage")]
    pub(crate) const fn trailer_bytes() -> u64 {
        RUN_TRAILER_BYTES as u64
    }

    /// Decode the footer alone, retaining authenticated page roots without materializing admission.
    pub fn decode_footer(
        bytes: Bytes,
        pointer: &crate::capsule_protocol::CapsulePointer,
    ) -> Result<Self> {
        crate::capsule_protocol::root::validate_capsule_pointer(pointer)?;
        let result = Self::decode_control(
            bytes,
            pointer.size(),
            pointer.hash(),
            pointer.level(),
            pointer.transaction_ids(),
            pointer.newest_base_root_digest(),
            pointer.control_offset(),
        )?;
        if result.footer_hash != pointer.footer_hash()
            || result.control_size != pointer.control_size()
            || result.admission.is_some()
        {
            return Err(corrupt(
                "capsule run footer does not match its pointer or contains admission bytes",
            ));
        }
        Ok(result)
    }

    // Both entry points share footer/range validation; complete inspection
    // additionally authenticates every admission byte before exposing OIDs.
    fn decode_control(
        bytes: Bytes,
        object_size: u64,
        expected_hash: &str,
        expected_level: u8,
        expected_transactions: &[String],
        expected_newest_base: &str,
        control_offset: u64,
    ) -> Result<Self> {
        if bytes.len() < RUN_TRAILER_BYTES {
            return Err(corrupt("capsule run control suffix is truncated"));
        }
        let trailer_start = bytes.len() - RUN_TRAILER_BYTES;
        if &bytes[bytes.len() - RUN_MAGIC.len()..] != RUN_MAGIC {
            return Err(corrupt("capsule run control magic is invalid"));
        }
        let footer_length = usize::try_from(u64::from_be_bytes(
            bytes[trailer_start..trailer_start + 8]
                .try_into()
                .map_err(|_| corrupt("capsule run footer length is truncated"))?,
        ))
        .map_err(|_| corrupt("capsule run footer length cannot be represented"))?;
        if footer_length == 0
            || footer_length > MAX_RUN_FOOTER_BYTES
            || footer_length > trailer_start
        {
            return Err(corrupt("capsule run footer length is out of bounds"));
        }
        let footer_start = trailer_start - footer_length;
        let footer_bytes = &bytes[footer_start..trailer_start];
        if blake3::hash(footer_bytes).as_bytes() != &bytes[trailer_start + 8..trailer_start + 40] {
            return Err(corrupt("capsule run footer hash does not match"));
        }
        let footer: CapsuleRunFooter = serde_json::from_slice(footer_bytes)
            .map_err(|source| corrupt(format!("capsule run footer is invalid JSON: {source}")))?;
        if footer.version != RUN_VERSION {
            return Err(corrupt("capsule run footer version is unsupported"));
        }
        validate_level_count(footer.level, footer.capsules.len())
            .map_err(|error| corrupt(error.to_string()))?;
        let footer_offset = object_size
            .checked_sub(bytes.len() as u64)
            .and_then(|offset| offset.checked_add(footer_start as u64))
            .ok_or_else(|| corrupt("capsule run footer starts outside its object"))?;
        let mut controls = Vec::with_capacity(footer.capsules.len());
        let mut expected_offset = 0_u64;
        for location in &footer.capsules {
            validate_location(location, expected_offset)?;
            let transaction = &location.transaction;
            validate_control_range(transaction, control_offset, object_size)?;
            if let Some(range) = location.visibility.as_ref() {
                validate_control_range(range, control_offset, object_size)?;
            }
            if let Some(range) = location.catalog.as_ref() {
                validate_control_range(range, control_offset, object_size)?;
            }
            let transaction_bytes = Bytes::from(location.control.transaction.clone());
            let transaction_range = PackRange::from_parts(
                transaction.offset,
                transaction.length,
                transaction.hash.clone(),
            )?;
            verify_control_section(
                Some(&transaction_range),
                Some(&transaction_bytes),
                "transaction",
            )?;
            let visibility_range = location
                .visibility
                .as_ref()
                .map(|range| PackRange::from_parts(range.offset, range.length, range.hash.clone()))
                .transpose()?;
            match (&visibility_range, &location.control.visibility_pages) {
                (Some(range), Some(pages)) => pages.validate_region(range.length())?,
                (None, None) => {}
                _ => {
                    return Err(corrupt(
                        "visibility section and page descriptor presence differs",
                    ));
                }
            }
            let catalog_range = location
                .catalog
                .as_ref()
                .map(|range| PackRange::from_parts(range.offset, range.length, range.hash.clone()))
                .transpose()?;
            controls.push(CapsuleControlLocation {
                hash: location.hash.clone(),
                capsule_range: location.offset
                    ..location
                        .offset
                        .checked_add(location.length)
                        .ok_or_else(|| corrupt("capsule run range overflowed"))?,
                transaction_id: location.transaction_id.clone(),
                base_root_digest: location.base_root_digest.clone(),
                transaction: transaction_range,
                visibility: visibility_range,
                catalog: catalog_range,
                transaction_bytes,
                visibility_pages: location.control.visibility_pages.clone(),
            });
            expected_offset = location
                .offset
                .checked_add(location.length)
                .ok_or_else(|| corrupt("capsule run range overflowed"))?;
        }
        expected_offset = validate_index_pool(&footer, expected_offset, control_offset)?;
        expected_offset = visibility_pool::validate(&footer, expected_offset, control_offset)?;
        expected_offset = validate_catalog(&footer, expected_offset, control_offset)?;
        expected_offset = bundle::validate(&footer, expected_offset, control_offset)?;
        if expected_offset != control_offset {
            return Err(corrupt(
                "capsule run controls do not cover its complete body",
            ));
        }
        // The pointer covers admission and footer together. Validate the exact
        // boundary and admission hash before exposing any physical object hints.
        if footer.admission.is_some() != footer.admission_pages.is_some() {
            return Err(corrupt(
                "capsule run admission descriptor presence differs from its body",
            ));
        }
        let admission_info = footer.admission.clone().zip(footer.admission_pages.clone());
        let admission = if let Some((range, pages)) = &admission_info {
            validate_body_range(range, control_offset, footer_offset)?;
            pages.validate_region(range.length, footer.git_packs.len())?;
            if footer_start == 0 {
                None
            } else {
                let admission_bytes = &bytes[..footer_start];
                if admission_bytes.len() as u64 != range.length
                    || blake3::hash(admission_bytes).to_hex().as_str() != range.hash
                {
                    return Err(corrupt(
                        "capsule run admission hash or length does not match",
                    ));
                }
                if pages != &AdmissionPages::decode(admission_bytes)? {
                    return Err(corrupt(
                        "capsule run admission descriptor differs from its footer",
                    ));
                }
                Some(Arc::new(CapsuleRunAdmission::decode(
                    admission_bytes,
                    footer.git_packs.len(),
                )?))
            }
        } else {
            if footer_start != 0 || footer_offset != control_offset {
                return Err(corrupt("capsule run control suffix has unclaimed bytes"));
            }
            None
        };
        let footer_hash = blake3::hash(footer_bytes).to_hex().to_string();
        let transactions = controls
            .iter()
            .map(|control| control.transaction_id.clone())
            .collect::<Vec<_>>();
        if transactions != expected_transactions
            || controls
                .last()
                .map(|control| control.base_root_digest.as_str())
                != Some(expected_newest_base)
            || footer.level != expected_level
        {
            return Err(corrupt(
                "capsule run control does not match its authenticated pointer",
            ));
        }
        Ok(Self {
            hash: expected_hash.to_owned(),
            object_size,
            control_offset,
            control_size: object_size
                .checked_sub(control_offset)
                .ok_or_else(|| corrupt("capsule run control range is invalid"))?,
            bundle: footer.bundle,
            history: footer.history,
            level: footer.level,
            footer_hash,
            capsules: controls,
            git_packs: footer.git_packs,
            index_pool: footer.index_pool,
            visibility_pool: footer.visibility_pool,
            admission,
            admission_info,
            catalog_info: footer.catalog.zip(footer.catalog_pages),
        })
    }

    #[cfg(feature = "storage")]
    /// Capture run catalog roots and capsule sources without loading their pages.
    pub fn catalog_source(
        &self,
        layout: &crab_storage::StoreLayout<crab_storage::Store>,
    ) -> Result<Option<RunCatalogSource>> {
        self.catalog_info
            .as_ref()
            .map(|(range, pages)| {
                let capsules = self
                    .capsules
                    .iter()
                    .map(|capsule| {
                        (
                            capsule.hash.clone(),
                            capsule
                                .catalog
                                .as_ref()
                                .map(|range| range.offset()..range.offset() + range.length()),
                        )
                    })
                    .collect();
                RunCatalogSource::new(layout, &self.hash, range, pages.clone(), capsules)
            })
            .transpose()
    }

    #[cfg(feature = "storage")]
    /// Open bounded admission lookup from this run's authenticated footer.
    pub fn admission_reader(
        &self,
        layout: &crab_storage::StoreLayout<crab_storage::Store>,
        maximum: u64,
    ) -> Result<Option<CapsuleRunAdmissionReader>> {
        self.admission_info
            .as_ref()
            .map(|(range, pages)| {
                CapsuleRunAdmissionReader::new(
                    layout,
                    &self.hash,
                    range.offset,
                    range.length,
                    pages.clone(),
                    self.git_packs.len(),
                    maximum,
                )
            })
            .transpose()
    }

    #[cfg(feature = "storage")]
    /// Open visibility changes for one captured capsule without reading its OID table.
    ///
    /// An absent section returns `None`; a capsule absent from this run is an error.
    pub fn visibility_reader(
        &self,
        layout: &crab_storage::StoreLayout<crab_storage::Store>,
        capsule_hash: &str,
        maximum: u64,
    ) -> Result<Option<super::visibility::CapsuleVisibilityReader>> {
        self.visibility_reader_with_cache(layout, capsule_hash, maximum, self.visibility_cache())
    }

    #[cfg(feature = "storage")]
    fn visibility_cache(&self) -> std::sync::Arc<crate::pages::PageCache> {
        std::sync::Arc::new(match &self.visibility_pool {
            Some(pool) => {
                crate::pages::PageCache::for_region(pool.offset..pool.offset + pool.length)
            }
            None => crate::pages::PageCache::default(),
        })
    }

    #[cfg(feature = "storage")]
    fn visibility_reader_with_cache(
        &self,
        layout: &crab_storage::StoreLayout<crab_storage::Store>,
        capsule_hash: &str,
        maximum: u64,
        cache: std::sync::Arc<crate::pages::PageCache>,
    ) -> Result<Option<super::visibility::CapsuleVisibilityReader>> {
        let location = self
            .capsules
            .iter()
            .find(|location| location.hash == capsule_hash)
            .ok_or_else(|| corrupt("visibility capsule is absent from its run"))?;
        let mut range = location.visibility.clone();
        if let Some(pool) = &self.visibility_pool {
            let preceding = self
                .capsules
                .iter()
                .take_while(|item| item.hash != capsule_hash)
                .filter_map(|item| item.visibility.as_ref())
                .try_fold(pool.offset, |offset, item| {
                    offset.checked_add(item.length())
                })
                .ok_or_else(|| corrupt("pooled visibility offset overflows"))?;
            range = range
                .map(|range| PackRange::from_parts(preceding, range.length(), range.blake3()))
                .transpose()?;
        }
        match (&range, &location.visibility_pages) {
            (Some(range), Some(pages)) => super::visibility::CapsuleVisibilityReader::new(
                layout,
                &self.hash,
                range,
                pages.clone(),
                maximum,
                cache,
            )
            .map(Some),
            (None, None) => Ok(None),
            _ => Err(corrupt(
                "visibility section and page descriptor presence differs",
            )),
        }
    }

    /// Return the run's authenticated capsule controls.
    #[must_use]
    pub fn capsule_locations(&self) -> &[CapsuleControlLocation] {
        &self.capsules
    }

    /// Return the immutable run identity.
    #[must_use]
    pub fn hash(&self) -> &str {
        &self.hash
    }

    /// Return the run's authenticated pack directory.
    #[must_use]
    pub fn git_packs(&self) -> &[PackMemberDescriptor] {
        &self.git_packs
    }

    /// Return authenticated lookup-index ranges in pack-member order.
    pub fn git_index_ranges(&self) -> Result<Vec<PackRange>> {
        git_index_ranges(&self.git_packs, self.index_pool.as_ref())
    }

    /// Return materialized exact admission; footer-only reads retain a separate paged reader.
    #[must_use]
    pub fn admission(&self) -> Option<&CapsuleRunAdmission> {
        self.admission.as_deref()
    }

    /// Move the materialized admission out, for a caller that keeps another form of it.
    pub fn take_admission(&mut self) -> Option<Arc<CapsuleRunAdmission>> {
        self.admission.take()
    }

    /// Return the BLAKE3 identity of the authenticated run footer.
    #[must_use]
    pub fn footer_hash(&self) -> &str {
        &self.footer_hash
    }

    /// Build the source descriptor without reading any capsule payload bytes.
    pub fn source_descriptor(&self) -> Result<PackSourceDescriptor> {
        PackSourceDescriptor::new(
            PackSourceKind::CapsuleRun,
            self.hash.clone(),
            self.object_size,
            self.control_offset,
            self.control_size,
            self.footer_hash.clone(),
            self.git_packs.clone(),
        )
    }

    /// Decode controls after detached sections have been fetched and verified.
    #[cfg(any(feature = "storage", test))]
    pub(crate) fn materialize_capsules_with_external_controls(
        &self,
        external_controls: &std::collections::BTreeMap<(String, CapsuleSectionKind), Bytes>,
    ) -> Result<Vec<CapsuleControl>> {
        self.materialize_controls(
            |location| {
                let visibility_bytes = external_controls
                    .get(&(location.hash.clone(), CapsuleSectionKind::VisibilityDelta))
                    .cloned();
                if visibility_bytes
                    .as_ref()
                    .map(|bytes| super::visibility::VisibilityPages::decode(bytes))
                    .transpose()?
                    != location.visibility_pages
                {
                    return Err(corrupt(
                        "visibility page descriptor differs from its run footer",
                    ));
                }
                let delta = visibility_bytes
                    .as_ref()
                    .map(|bytes| CapsuleVisibilityDelta::decode(bytes))
                    .transpose()?;
                verify_control_section(
                    location.visibility.as_ref(),
                    visibility_bytes.as_ref(),
                    "visibility",
                )?;
                Ok(delta.map(|delta| ControlVisibility::Complete(std::sync::Arc::new(delta))))
            },
            |location| {
                let bytes = external_controls
                    .get(&(location.hash.clone(), CapsuleSectionKind::CatalogDelta));
                verify_control_section(location.catalog.as_ref(), bytes, "catalog")?;
                bytes
                    .map(|bytes| PointerCatalog::decode_delta(bytes))
                    .transpose()
            },
        )
    }

    #[cfg(feature = "storage")]
    pub(crate) fn materialize_capsules_with_paged_visibility(
        &self,
        layout: &crab_storage::StoreLayout<crab_storage::Store>,
        read_ahead: Option<&std::sync::atomic::AtomicU64>,
    ) -> Result<Vec<CapsuleControl>> {
        // One immutable run owns this bounded cache. All of its logical edits
        // share co-located proof blocks; each decoded page still authenticates
        // against the original capsule's roots and consumes its query budget.
        let cache = self.visibility_cache();
        let mut controls = self.materialize_controls(
            |location| {
                self.visibility_reader_with_cache(
                    layout,
                    &location.hash,
                    crate::git_visibility::MAX_GIT_VISIBILITY_INDEX_BYTES,
                    cache.clone(),
                )
                .map(|reader| {
                    reader.map(|mut reader| {
                        // A publication leaf has one owner. Compacted members keep
                        // their shared pool and selected-member read boundaries.
                        if self.level == 0 {
                            match read_ahead {
                                Some(headroom) => reader.coalesce_small_edit(headroom),
                                None => reader.coalesce_tips(),
                            }
                        }
                        ControlVisibility::Paged(std::sync::Arc::new(reader))
                    })
                })
            },
            |_| Ok(None),
        )?;
        for (control, location) in controls.iter_mut().zip(&self.capsules) {
            control.catalog_origin = location
                .catalog
                .as_ref()
                .map(|range| Arc::new((layout.capsule_path(&self.hash), range.clone())));
        }
        Ok(controls)
    }

    #[cfg(any(feature = "storage", test))]
    fn materialize_controls(
        &self,
        visibility: impl Fn(&CapsuleControlLocation) -> Result<Option<ControlVisibility>>,
        catalog: impl Fn(&CapsuleControlLocation) -> Result<Option<PointerCatalog>>,
    ) -> Result<Vec<CapsuleControl>> {
        let pack_directories = self.capsule_pack_directories()?;
        self.capsules
            .iter()
            .zip(pack_directories)
            .map(|(location, git_packs)| {
                verify_control_section(
                    Some(&location.transaction),
                    Some(&location.transaction_bytes),
                    "transaction",
                )?;
                let visibility = visibility(location)?;
                let transaction = CapsuleTransaction::decode(&location.transaction_bytes)?;
                if transaction.id()? != location.transaction_id
                    || transaction.base_root_digest() != location.base_root_digest
                {
                    return Err(corrupt("capsule run transaction does not match its footer"));
                }
                let catalog = catalog(location)?;
                #[cfg(not(feature = "storage"))]
                drop(catalog);
                let record = ControlRecord {
                    hash: location.hash.clone(),
                    transaction_id: location.transaction_id.clone(),
                    base_root_digest: location.base_root_digest.clone(),
                    transaction,
                    visibility: location
                        .visibility
                        .as_ref()
                        .zip(location.visibility_pages.as_ref())
                        .map(|(section, pages)| {
                            (section.length(), section.blake3().to_owned(), pages.clone())
                        }),
                    catalog: location
                        .catalog
                        .as_ref()
                        .map(|range| (range.length(), range.blake3().to_owned())),
                    git_packs,
                };
                Ok(CapsuleControl {
                    record: Arc::new(record),
                    visibility,
                    #[cfg(feature = "storage")]
                    catalog,
                    #[cfg(feature = "storage")]
                    catalog_origin: None,
                })
            })
            .collect()
    }

    #[cfg(any(feature = "storage", test))]
    fn capsule_pack_directories(&self) -> Result<Vec<Vec<PackMemberDescriptor>>> {
        let mut directories = vec![Vec::new(); self.capsules.len()];
        for member in &self.git_packs {
            let position = self
                .capsules
                .partition_point(|capsule| capsule.capsule_range.end <= member.pack().offset());
            let capsule = self
                .capsules
                .get(position)
                .ok_or_else(|| corrupt("Git pack has no owning capsule"))?;
            let relative = |section: &PackRange| -> Result<PackRange> {
                let offset = section
                    .offset()
                    .checked_sub(capsule.capsule_range.start)
                    .ok_or_else(|| corrupt("Git section starts before its owning capsule"))?;
                if section
                    .offset()
                    .checked_add(section.length())
                    .is_none_or(|end| end > capsule.capsule_range.end)
                {
                    return Err(corrupt("Git section escapes its owning capsule"));
                }
                PackRange::from_parts(offset, section.length(), section.blake3().to_owned())
            };
            // Physical run descriptors stay run-relative. Logical controls own
            // only their capsule's members, normalized to its immutable bytes.
            directories[position].push(PackMemberDescriptor::new(
                relative(member.pack())?,
                relative(member.index())?,
                relative(member.reverse_index())?,
                relative(member.locator())?,
                member.git_checksum(),
                member.object_count(),
                member.external_delta_bases().to_vec(),
            )?);
        }
        Ok(directories)
    }
}

impl CapsuleControl {
    /// Return the immutable capsule identity.
    #[must_use]
    pub fn hash(&self) -> &str {
        &self.record.hash
    }

    /// Return the transaction identity.
    #[must_use]
    pub fn transaction_id(&self) -> &str {
        &self.record.transaction_id
    }

    /// Return the capsule base root identity.
    #[must_use]
    pub fn base_root_digest(&self) -> &str {
        &self.record.base_root_digest
    }

    /// Return the authenticated transaction.
    pub fn transaction(&self) -> &CapsuleTransaction {
        &self.record.transaction
    }

    /// Return already materialized visibility, distinguishing cold data from absence.
    pub fn visibility_delta(&self) -> Result<Option<&CapsuleVisibilityDelta>> {
        match &self.visibility {
            None => Ok(None),
            #[cfg(not(any(feature = "storage", test)))]
            Some(never) => match *never {},
            #[cfg(any(feature = "storage", test))]
            Some(ControlVisibility::Complete(delta)) => Ok(Some(delta)),
            #[cfg(feature = "storage")]
            Some(ControlVisibility::Paged(_)) => Err(corrupt(
                "visibility is paged; complete inspection must materialize it",
            )),
        }
    }

    /// Whether this control advertises visibility evidence, loaded or paged.
    pub fn has_visibility(&self) -> bool {
        self.visibility.is_some()
    }

    #[cfg(feature = "storage")]
    /// Return captured paged evidence without materializing its OID sets.
    pub fn paged_visibility(
        &self,
    ) -> Option<&std::sync::Arc<super::visibility::CapsuleVisibilityReader>> {
        match &self.visibility {
            Some(ControlVisibility::Paged(reader)) => Some(reader),
            _ => None,
        }
    }

    #[cfg(feature = "storage")]
    /// Read small evidence whole with its first page. Use this where every edit of the
    /// transaction is needed.
    pub fn coalesce_transition(&mut self, remaining: &mut u64) {
        if let Some(ControlVisibility::Paged(reader)) = &mut self.visibility
            && let Some(reader) = Arc::get_mut(reader)
        {
            reader.coalesce_transition(remaining);
        }
    }

    #[cfg(feature = "storage")]
    /// Validate captured scalar visibility bindings without loading object sets.
    ///
    /// Returns `None` when visibility is absent. Present visibility must be paged;
    /// missing, extra or mismatched ref headers return a corruption error.
    pub async fn paged_visibility_headers(
        &self,
        store: &crab_storage::Store,
    ) -> Result<
        Option<(
            Arc<super::CapsuleVisibilityReader>,
            Vec<Option<super::VisibilityEditHeader>>,
        )>,
    > {
        let corrupt = |reason: &str| MetadataError::CorruptObject {
            path: "capsule Git visibility".to_owned(),
            reason: reason.to_owned(),
        };
        let Some(reader) = self.paged_visibility() else {
            if self.has_visibility() {
                return Err(corrupt("Git control is not paged"));
            }
            return Ok(None);
        };
        let edits = self.transaction().edits();
        let live = edits.iter().filter(|edit| edit.new_oid().is_some()).count();
        if reader.ref_count() as usize != live {
            return Err(corrupt(
                "visibility evidence has missing or uncommitted refs",
            ));
        }
        let names = edits.iter().map(|edit| edit.ref_name()).collect::<Vec<_>>();
        let headers = reader.headers(store, &names).await?;
        for (edit, header) in edits.iter().zip(&headers) {
            let old = edit.expected_old();
            match (edit.new_oid(), header) {
                (None, None) => {}
                (Some(new), Some(header))
                    if header.new_oid() == new
                        && (old.is_none()
                            || header.old_oid() == old
                            || header.borrowed_base(old).is_some()) => {}
                _ => return Err(corrupt("visibility evidence differs from its ref edit")),
            }
        }
        Ok(Some((reader.clone(), headers)))
    }

    #[cfg(feature = "storage")]
    /// Materialize captured visibility for bulk operations without recapturing ref state.
    pub async fn materialize_visibility(&self, store: &crab_storage::Store) -> Result<Self> {
        let mut control = self.clone();
        if let Some(ControlVisibility::Paged(reader)) = &self.visibility {
            control.visibility = Some(ControlVisibility::Complete(
                reader.materialize(store).await?,
            ));
        }
        Ok(control)
    }

    #[cfg(feature = "storage")]
    /// Materialize catalog bytes only for explicit bulk inspection of this captured control.
    pub async fn materialize_catalog(
        &self,
        store: &crab_storage::Store,
    ) -> Result<Option<PointerCatalog>> {
        if let Some(catalog) = &self.catalog {
            return Ok(Some(catalog.clone()));
        }
        let Some((path, range)) = self.catalog_origin.as_deref() else {
            return Ok(None);
        };
        let end = range
            .offset()
            .checked_add(range.length())
            .ok_or_else(|| corrupt("catalog materialization range overflows"))?;
        store
            .read_retained(path, range.offset()..end, |bytes| async move {
                verify_control_section(Some(range), Some(&bytes), "catalog")?;
                PointerCatalog::decode_delta(&bytes).map(Some)
            })
            .await
    }

    /// Report the presence of an authenticated catalog delta without loading its body.
    #[must_use]
    pub fn has_catalog_delta(&self) -> bool {
        self.record.catalog.is_some()
    }

    /// Return this capsule's authenticated pack directory with capsule-relative ranges.
    pub fn git_packs(&self) -> &[PackMemberDescriptor] {
        &self.record.git_packs
    }
}

impl CapsuleControlLocation {
    /// Return the immutable capsule identity.
    #[must_use]
    pub fn hash(&self) -> &str {
        &self.hash
    }

    /// Return the transaction section range.
    #[must_use]
    pub fn transaction(&self) -> &PackRange {
        &self.transaction
    }

    /// Return the authenticated transaction identity.
    #[must_use]
    pub fn transaction_id(&self) -> &str {
        &self.transaction_id
    }

    /// Return the authenticated base-root identity.
    #[must_use]
    pub fn base_root_digest(&self) -> &str {
        &self.base_root_digest
    }

    /// Return the optional visibility section range.
    #[must_use]
    pub fn visibility(&self) -> Option<&PackRange> {
        self.visibility.as_ref()
    }

    /// Return the optional pointer catalog section range.
    #[must_use]
    pub fn catalog(&self) -> Option<&PackRange> {
        self.catalog.as_ref()
    }

    #[cfg(any(feature = "storage", test))]
    pub(crate) fn detached_controls(
        &self,
    ) -> impl Iterator<Item = (String, CapsuleSectionKind, PackRange)> + '_ {
        self.visibility
            .as_ref()
            .map(|range| {
                (
                    self.hash.clone(),
                    CapsuleSectionKind::VisibilityDelta,
                    range.clone(),
                )
            })
            .into_iter()
            .chain(self.catalog.as_ref().map(|range| {
                (
                    self.hash.clone(),
                    CapsuleSectionKind::CatalogDelta,
                    range.clone(),
                )
            }))
    }
}

impl CapsuleRun {
    /// Wrap one verified push capsule as a level-zero run.
    pub fn leaf(capsule: Capsule) -> Result<Self> {
        Self::encode(0, vec![capsule], None, Default::default(), None)
    }

    /// Wrap one verified push capsule with its exact Git object admission.
    pub fn leaf_with_member_oids(
        capsule: Capsule,
        member_oids: Vec<Vec<[u8; 20]>>,
    ) -> Result<Self> {
        let member_count = capsule.git_packs().len();
        let admission = CapsuleRunAdmission::from_member_oids(&member_oids, member_count)?;
        Self::encode(0, vec![capsule], Some(admission), Default::default(), None)
    }

    /// Bind the previous ref pages to this leaf's authenticated footer.
    pub fn linked_leaf(
        capsule: Capsule,
        members: Option<Vec<Vec<[u8; 20]>>>,
        history: super::RefHistory,
        bundle: Option<RunBundle>,
    ) -> Result<Self> {
        let admission = members
            .map(|oids| CapsuleRunAdmission::from_member_oids(&oids, capsule.git_packs().len()))
            .transpose()?;
        Self::encode(0, vec![capsule], admission, history, bundle)
    }

    /// Check the page selected by a ref successor before publishing or repairing it.
    pub fn ref_history(&self) -> &super::RefHistory {
        &self.footer.history
    }

    /// Compact ordered adjacent runs without changing their capsule bytes.
    ///
    /// Requires at least two runs and a bounded total capsule count.
    pub fn compact(runs: Vec<Self>) -> Result<Self> {
        if runs.len() < 2 {
            return Err(contract_error("capsule compaction requires multiple runs"));
        }
        Self::linked(runs, Default::default())
    }

    /// Join ordered adjacent runs and bind the previous ref pages to the result.
    ///
    /// This keeps the capsule bytes, but neither pages nor bundles of the runs.
    pub fn linked(runs: Vec<Self>, history: super::RefHistory) -> Result<Self> {
        let count = runs
            .iter()
            .try_fold(0_usize, |count, run| count.checked_add(run.capsules.len()))
            .ok_or_else(|| contract_error("capsule run count overflowed"))?;
        if count > MAX_CAPSULES_PER_RUN {
            return Err(contract_error(
                "joined capsule run exceeds the capsule-count bound",
            ));
        }
        let level = level_for_count(count)?;
        validate_level_count(level, count)?;
        // Ref-only runs prove an empty contribution. Any unproven pack-bearing
        // member disqualifies the whole join, even across a mixed-level carry.
        let complete = runs
            .iter()
            .all(|run| run.admission.is_some() || run.git_packs.is_empty());
        let mut admission = complete.then(|| CapsuleRunAdmission {
            members: BTreeMap::new(),
        });
        let mut capsules = Vec::with_capacity(count);
        let mut member_offset = 0_usize;
        for run in runs {
            if let (Some(merged), Some(next)) = (admission.as_mut(), run.admission) {
                merged.append(Arc::unwrap_or_clone(next), member_offset)?;
            }
            member_offset = member_offset
                .checked_add(run.git_packs.len())
                .ok_or_else(|| contract_error("capsule run member count overflowed"))?;
            capsules.extend(run.capsules);
        }
        Self::encode(level, capsules, admission, history, None)
    }

    fn encode(
        level: u8,
        capsules: Vec<Capsule>,
        admission: Option<CapsuleRunAdmission>,
        history: super::RefHistory,
        bundle: Option<RunBundle>,
    ) -> Result<Self> {
        let RunMetadata {
            capacity,
            metadata,
            footer,
            footer_length,
            git_packs,
            admission,
            ..
        } = encode_metadata(level, &capsules, admission, history, bundle)?;
        let (capsules, bytes) = if capsules.len() == 1 {
            let capsule = capsules
                .into_iter()
                .next()
                .ok_or_else(|| contract_error("capsule run has no capsule"))?;
            let (capsule, bytes) = capsule.append_bytes(&metadata)?;
            (vec![capsule], bytes)
        } else {
            let mut body = Vec::with_capacity(capacity);
            for capsule in &capsules {
                body.extend_from_slice(capsule.bytes());
            }
            body.extend_from_slice(&metadata);
            let bytes = Bytes::from(body);
            let capsules = capsules
                .into_iter()
                .zip(&footer.capsules)
                .map(|(capsule, location)| {
                    let start = location.offset as usize;
                    capsule.relocate(bytes.slice(start..start + location.length as usize))
                })
                .collect::<Result<Vec<_>>>()?;
            (capsules, bytes)
        };
        drop(metadata);
        Ok(Self {
            hash: blake3::hash(&bytes).to_hex().to_string(),
            bytes,
            footer,
            footer_length,
            capsules,
            git_packs,
            admission: admission.map(Arc::new),
        })
    }

    /// Decode and verify a run plus every complete capsule it contains.
    pub fn decode(bytes: Bytes) -> Result<Self> {
        if bytes.len() < RUN_TRAILER_BYTES {
            return Err(corrupt("capsule run is shorter than its trailer"));
        }
        let trailer_start = bytes.len() - RUN_TRAILER_BYTES;
        if &bytes[bytes.len() - RUN_MAGIC.len()..] != RUN_MAGIC {
            return Err(corrupt("capsule run magic is invalid"));
        }
        let footer_length = u64::from_be_bytes(
            bytes[trailer_start..trailer_start + 8]
                .try_into()
                .map_err(|_| corrupt("capsule run footer length is truncated"))?,
        );
        let footer_length = usize::try_from(footer_length)
            .map_err(|_| corrupt("capsule run footer length cannot be represented"))?;
        if footer_length > MAX_RUN_FOOTER_BYTES || footer_length > trailer_start {
            return Err(corrupt("capsule run footer length is out of bounds"));
        }
        let footer_start = trailer_start - footer_length;
        let footer_bytes = &bytes[footer_start..trailer_start];
        if blake3::hash(footer_bytes).as_bytes() != &bytes[trailer_start + 8..trailer_start + 40] {
            return Err(corrupt("capsule run footer hash does not match"));
        }
        let footer: CapsuleRunFooter = serde_json::from_slice(footer_bytes)
            .map_err(|source| corrupt(format!("capsule run footer is invalid JSON: {source}")))?;
        if footer.version != RUN_VERSION {
            return Err(corrupt("capsule run footer version is unsupported"));
        }
        validate_level_count(footer.level, footer.capsules.len())
            .map_err(|error| corrupt(error.to_string()))?;
        let mut expected_offset = 0_u64;
        let mut capsules = Vec::with_capacity(footer.capsules.len());
        for location in &footer.capsules {
            validate_location(location, expected_offset)?;
            let end = location
                .offset
                .checked_add(location.length)
                .ok_or_else(|| corrupt("capsule run range overflowed"))?;
            let start = usize::try_from(location.offset)
                .map_err(|_| corrupt("capsule run offset cannot be represented"))?;
            let end_usize = usize::try_from(end)
                .map_err(|_| corrupt("capsule run end cannot be represented"))?;
            if bytes.get(start..end_usize).is_none() {
                return Err(corrupt("capsule run range is out of bounds"));
            }
            let capsule = Capsule::decode(bytes.slice(start..end_usize))?;
            if capsule.hash() != location.hash
                || capsule.transaction_id() != location.transaction_id
                || capsule.base_root_digest() != location.base_root_digest
            {
                return Err(corrupt("capsule does not match its run descriptor"));
            }
            validate_control_descriptors(&capsule, location)?;
            validate_control_bundle(&capsule, location)?;
            capsules.push(capsule);
            expected_offset = end;
        }
        let expected_packs = pack_members(&capsules, &footer.capsules)?;
        if expected_packs != footer.git_packs {
            return Err(corrupt(
                "capsule run Git pack directory does not match its capsules",
            ));
        }
        let pool_end = validate_index_pool(&footer, expected_offset, footer_start as u64)?;
        if let Some(pool) = &footer.index_pool {
            let pool_bytes = bytes
                .get(expected_offset as usize..pool_end as usize)
                .ok_or_else(|| corrupt("capsule run index pool is out of bounds"))?;
            if blake3::hash(pool_bytes).to_hex().as_str() != pool.hash {
                return Err(corrupt("capsule run index pool hash does not match"));
            }
            for range in git_index_ranges(&expected_packs, Some(pool))? {
                let index = bytes
                    .get(range.offset() as usize..(range.offset() + range.length()) as usize)
                    .ok_or_else(|| corrupt("capsule run pooled index is out of bounds"))?;
                if blake3::hash(index).to_hex().as_str() != range.blake3() {
                    return Err(corrupt(
                        "capsule run pooled index does not match its capsule",
                    ));
                }
            }
        }
        let visibility_end = visibility_pool::validate(&footer, pool_end, footer_start as u64)?;
        visibility_pool::verify(&bytes, &footer)?;
        expected_offset = validate_catalog(&footer, visibility_end, footer_start as u64)?;
        if let (Some(range), Some(pages)) = (&footer.catalog, &footer.catalog_pages) {
            let body = bytes
                .get(range.offset as usize..expected_offset as usize)
                .ok_or_else(|| corrupt("run catalog is outside its object"))?;
            if blake3::hash(body).to_hex().as_str() != range.hash {
                return Err(corrupt("run catalog hash differs"));
            }
            pages.verify(body, &capsules)?;
        }
        expected_offset = bundle::validate(&footer, expected_offset, footer_start as u64)?;
        if let Some(range) = &footer.bundle {
            bundle::section(&bytes, range)?;
        }
        if footer.admission.is_some() != footer.admission_pages.is_some() {
            return Err(corrupt(
                "capsule run admission descriptor presence differs from its body",
            ));
        }
        let admission = if let Some(admission) = footer.admission.as_ref() {
            validate_body_range(admission, expected_offset, footer_start as u64)?;
            let end = admission
                .offset
                .checked_add(admission.length)
                .ok_or_else(|| corrupt("capsule run admission range overflowed"))?;
            let start = usize::try_from(admission.offset)
                .map_err(|_| corrupt("capsule run admission offset cannot be represented"))?;
            let end = usize::try_from(end)
                .map_err(|_| corrupt("capsule run admission end cannot be represented"))?;
            let bytes = bytes
                .get(start..end)
                .ok_or_else(|| corrupt("capsule run admission range is out of bounds"))?;
            if blake3::hash(bytes).to_hex().as_str() != admission.hash {
                return Err(corrupt("capsule run admission hash does not match"));
            }
            expected_offset = end as u64;
            if footer.admission_pages.as_ref() != Some(&AdmissionPages::decode(bytes)?) {
                return Err(corrupt(
                    "capsule run admission descriptor differs from its footer",
                ));
            }
            Some(Arc::new(CapsuleRunAdmission::decode(
                bytes,
                expected_packs.len(),
            )?))
        } else {
            None
        };
        if expected_offset != footer_start as u64 {
            return Err(corrupt("capsule runs do not cover the complete body"));
        }
        let hash = blake3::hash(&bytes).to_hex().to_string();
        Ok(Self {
            bytes,
            hash,
            footer,
            footer_length: u64::try_from(footer_length)
                .map_err(|_| corrupt("capsule run footer length cannot be represented"))?,
            capsules,
            git_packs: expected_packs,
            admission,
        })
    }

    /// Return the complete encoded run bytes.
    #[must_use]
    pub fn bytes(&self) -> &Bytes {
        &self.bytes
    }

    /// Recover the authenticated control view from an already verified complete run.
    #[cfg(any(feature = "storage", test))]
    pub fn verified_controls(&self) -> Result<(CapsuleRunControl, Vec<CapsuleControl>)> {
        let pointer = super::CapsulePointer::new(
            self.hash(),
            self.bytes.len() as u64,
            self.control_offset(),
            self.control_size(),
            self.footer_hash(),
            self.level(),
            self.transaction_ids(),
            self.newest_base_root_digest(),
        )?;
        let footer_start = self.bytes.len() - RUN_TRAILER_BYTES - self.footer_length as usize;
        let mut control =
            CapsuleRunControl::decode_footer(self.bytes.slice(footer_start..), &pointer)?;
        // Complete runs already authenticated every admission byte. Share that
        // immutable proof instead of decoding and rebuilding its pages again.
        control.admission = self.admission.clone();
        let mut detached = BTreeMap::new();
        for (hash, kind, range) in control
            .capsule_locations()
            .iter()
            .flat_map(CapsuleControlLocation::detached_controls)
        {
            let start = usize::try_from(range.offset()).map_err(|_| {
                corrupt("capsule run detached control offset cannot be represented")
            })?;
            let end = range
                .offset()
                .checked_add(range.length())
                .and_then(|end| usize::try_from(end).ok())
                .ok_or_else(|| corrupt("capsule run detached control end cannot be represented"))?;
            let bytes = self
                .bytes
                .get(start..end)
                .ok_or_else(|| corrupt("capsule run detached control is out of bounds"))?;
            if blake3::hash(bytes).to_hex().as_str() != range.blake3() {
                return Err(corrupt("capsule run detached control hash does not match"));
            }
            detached.insert((hash, kind), self.bytes.slice(start..end));
        }
        let capsules = control.materialize_capsules_with_external_controls(&detached)?;
        Ok((control, capsules))
    }

    #[cfg(feature = "storage")]
    /// Capture catalog lookup sources from this already verified run.
    pub fn catalog_source(
        &self,
        layout: &crab_storage::StoreLayout<crab_storage::Store>,
    ) -> Result<Option<RunCatalogSource>> {
        self.footer
            .catalog
            .as_ref()
            .zip(self.footer.catalog_pages.as_ref())
            .map(|(range, pages)| {
                let capsules = self
                    .footer
                    .capsules
                    .iter()
                    .map(|capsule| {
                        (
                            capsule.hash.clone(),
                            capsule
                                .catalog
                                .as_ref()
                                .map(|range| range.offset..range.offset + range.length),
                        )
                    })
                    .collect();
                RunCatalogSource::new(layout, &self.hash, range, pages.clone(), capsules)
            })
            .transpose()
    }

    /// Return the BLAKE3 object identity of the run.
    #[must_use]
    pub fn hash(&self) -> &str {
        &self.hash
    }

    /// Return the size class `ceil(log2(capsule_count))`; singleton runs use zero.
    #[must_use]
    pub fn level(&self) -> u8 {
        self.footer.level
    }

    /// Return complete verified capsules in publication order.
    #[must_use]
    pub fn capsules(&self) -> &[Capsule] {
        &self.capsules
    }

    /// Return the authenticated pack-member directory for this run.
    #[must_use]
    pub fn git_packs(&self) -> &[PackMemberDescriptor] {
        &self.git_packs
    }

    /// Return the exact object-to-member admission sidecar, when present.
    #[must_use]
    pub fn admission(&self) -> Option<&CapsuleRunAdmission> {
        self.admission.as_deref()
    }

    /// Return authenticated lookup-index ranges in pack-member order.
    pub fn git_index_ranges(&self) -> Result<Vec<PackRange>> {
        git_index_ranges(&self.git_packs, self.footer.index_pool.as_ref())
    }

    /// Return the absolute byte range of one nested capsule.
    pub fn capsule_range(&self, index: usize) -> Result<(u64, u64)> {
        let location = self
            .footer
            .capsules
            .get(index)
            .ok_or_else(|| corrupt("capsule run index is out of bounds"))?;
        Ok((location.offset, location.length))
    }

    /// Return the offset at which the authenticated run control suffix starts.
    #[must_use]
    pub fn control_offset(&self) -> u64 {
        self.footer.admission.as_ref().map_or_else(
            || self.bytes.len() as u64 - RUN_TRAILER_BYTES as u64 - self.footer_length,
            |range| range.offset,
        )
    }

    /// Return the authenticated control suffix length.
    #[must_use]
    pub fn control_size(&self) -> u64 {
        self.bytes.len() as u64 - self.control_offset()
    }

    /// Return the BLAKE3 hash of the authenticated run footer.
    #[must_use]
    pub fn footer_hash(&self) -> String {
        let footer_end = self.bytes.len() - RUN_TRAILER_BYTES;
        let offset = footer_end - self.footer_length as usize;
        blake3::hash(&self.bytes[offset..footer_end])
            .to_hex()
            .to_string()
    }

    /// Return transaction identities in publication order.
    #[must_use]
    pub fn transaction_ids(&self) -> Vec<String> {
        self.footer
            .capsules
            .iter()
            .map(|capsule| capsule.transaction_id.clone())
            .collect()
    }

    /// Return the base root digest of the newest capsule in the run.
    #[must_use]
    pub fn newest_base_root_digest(&self) -> &str {
        self.footer
            .capsules
            .last()
            .map_or("", |capsule| capsule.base_root_digest.as_str())
    }
}

/// A level-zero run around one streamed capsule, encoded without its pack bytes.
///
/// The run's wire bytes are [`Self::prefix`], the streamed pack, then
/// [`Self::suffix`]. They are byte-identical to
/// [`CapsuleRun::leaf_with_member_oids`] over the equivalent complete capsule.
#[derive(Debug, Clone)]
pub struct StreamedLeafRun {
    prefix: Bytes,
    pack_length: u64,
    suffix: Bytes,
    size: u64,
    hash: String,
    footer: CapsuleRunFooter,
    footer_length: u64,
    footer_hash: String,
    git_packs: Vec<PackMemberDescriptor>,
    admission: Option<Arc<CapsuleRunAdmission>>,
}

impl StreamedLeafRun {
    /// Wrap one streamed capsule with its exact Git object admission.
    pub fn build(capsule: DetachedPackCapsule, member_oids: Vec<Vec<[u8; 20]>>) -> Result<Self> {
        Self::with_history(capsule, member_oids, Default::default())
    }

    /// Bind the predecessor pages before hashing the streamed run's suffix.
    pub fn with_history(
        capsule: DetachedPackCapsule,
        member_oids: Vec<Vec<[u8; 20]>>,
        history: super::RefHistory,
    ) -> Result<Self> {
        let admission =
            CapsuleRunAdmission::from_member_oids(&member_oids, capsule.git_packs().len())?;
        let RunMetadata {
            metadata,
            footer,
            footer_length,
            footer_hash,
            git_packs,
            admission,
            ..
        } = encode_metadata(
            0,
            std::slice::from_ref(&capsule),
            Some(admission),
            history,
            None,
        )?;
        let mut hasher = capsule.hasher().clone();
        hasher.update(&metadata);
        let mut suffix = Vec::with_capacity(capsule.suffix_bytes().len() + metadata.len());
        suffix.extend_from_slice(capsule.suffix_bytes());
        suffix.extend_from_slice(&metadata);
        Ok(Self {
            prefix: capsule.prefix_bytes().clone(),
            pack_length: capsule.pack_length(),
            suffix: Bytes::from(suffix),
            size: capsule.len() + metadata.len() as u64,
            hash: hasher.finalize().to_hex().to_string(),
            footer,
            footer_length,
            footer_hash,
            git_packs,
            admission: admission.map(Arc::new),
        })
    }

    /// Return the predecessor pages authenticated by this run.
    pub fn ref_history(&self) -> &super::RefHistory {
        &self.footer.history
    }

    /// Bytes preceding the streamed pack.
    #[must_use]
    pub fn prefix(&self) -> &Bytes {
        &self.prefix
    }

    /// Length of the streamed pack bytes that follow [`Self::prefix`].
    #[must_use]
    pub fn pack_length(&self) -> u64 {
        self.pack_length
    }

    /// Bytes following the streamed pack, through the run trailer.
    #[must_use]
    pub fn suffix(&self) -> &Bytes {
        &self.suffix
    }

    /// Return the complete run length.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Return the BLAKE3 object identity of the complete run.
    #[must_use]
    pub fn hash(&self) -> &str {
        &self.hash
    }

    /// Return the run size class; a streamed run is always a leaf.
    #[must_use]
    pub fn level(&self) -> u8 {
        self.footer.level
    }

    /// Return the authenticated pack-member directory for this run.
    #[must_use]
    pub fn git_packs(&self) -> &[PackMemberDescriptor] {
        &self.git_packs
    }

    /// Return the exact object-to-member admission sidecar.
    #[must_use]
    pub fn admission(&self) -> Option<&CapsuleRunAdmission> {
        self.admission.as_deref()
    }

    /// Return the offset at which the authenticated run control suffix starts.
    #[must_use]
    pub fn control_offset(&self) -> u64 {
        self.footer.admission.as_ref().map_or_else(
            || self.size - RUN_TRAILER_BYTES as u64 - self.footer_length,
            |range| range.offset,
        )
    }

    /// Return the authenticated control suffix length.
    #[must_use]
    pub fn control_size(&self) -> u64 {
        self.size - self.control_offset()
    }

    /// Return the BLAKE3 hash of the authenticated run footer.
    #[must_use]
    pub fn footer_hash(&self) -> String {
        self.footer_hash.clone()
    }

    /// Return the run's transaction identity.
    #[must_use]
    pub fn transaction_ids(&self) -> Vec<String> {
        self.footer
            .capsules
            .iter()
            .map(|capsule| capsule.transaction_id.clone())
            .collect()
    }

    /// Return the base root digest of the run's capsule.
    #[must_use]
    pub fn newest_base_root_digest(&self) -> &str {
        self.footer
            .capsules
            .last()
            .map_or("", |capsule| capsule.base_root_digest.as_str())
    }
}

/// Run metadata after its capsules: optional pools, sidecars, footer and trailer.
struct RunMetadata {
    capacity: usize,
    metadata: Vec<u8>,
    footer: CapsuleRunFooter,
    footer_length: u64,
    footer_hash: String,
    git_packs: Vec<PackMemberDescriptor>,
    admission: Option<CapsuleRunAdmission>,
}

fn encode_metadata<C: CapsuleSource>(
    level: u8,
    capsules: &[C],
    admission: Option<CapsuleRunAdmission>,
    history: super::RefHistory,
    bundle: Option<RunBundle>,
) -> Result<RunMetadata> {
    validate_level_count(level, capsules.len())?;
    let mut capsule_bytes = 0_usize;
    let mut locations = Vec::with_capacity(capsules.len());
    for capsule in capsules {
        let offset = u64::try_from(capsule_bytes)
            .map_err(|_| contract_error("capsule run offset cannot be represented"))?;
        let length = capsule.byte_len();
        capsule_bytes = usize::try_from(length)
            .ok()
            .and_then(|length| capsule_bytes.checked_add(length))
            .ok_or_else(|| contract_error("capsule run payload length overflowed"))?;
        let transaction = section_location(capsule, offset, CapsuleSectionKind::RefTransaction)?
            .ok_or_else(|| contract_error("capsule run transaction section is missing"))?;
        let visibility = section_location(capsule, offset, CapsuleSectionKind::VisibilityDelta)?;
        let catalog = section_location(capsule, offset, CapsuleSectionKind::CatalogDelta)?;
        // OID pages stay in the capsule section; only their authenticated
        // descriptor belongs in the footer, independent of current table size.
        let visibility_pages =
            section_bytes_for_kind(capsule, CapsuleSectionKind::VisibilityDelta)?
                .map(|bytes| super::visibility::VisibilityPages::decode(&bytes))
                .transpose()?;
        locations.push(RunCapsuleLocation {
            offset,
            length,
            hash: capsule.hash().to_owned(),
            transaction_id: capsule.transaction_id().to_owned(),
            base_root_digest: capsule.base_root_digest().to_owned(),
            transaction,
            visibility,
            catalog,
            control: RunControlSections {
                transaction: capsule.section_bytes(0)?.to_vec(),
                visibility_pages,
            },
        });
    }
    let capsule_end = u64::try_from(capsule_bytes)
        .map_err(|_| contract_error("capsule run payload length cannot be represented"))?;
    let git_packs = pack_members(capsules, &locations)?;
    // Assemble only the metadata suffix until the complete wire size is
    // known. Growing a buffer that already holds large packs duplicates
    // those packs transiently and can exceed the command's memory bound.
    let mut metadata = Vec::new();
    // Preserve canonical capsule sections for recovery and whole-member
    // installation. A compacted run duplicates only its indexes here so
    // ordinary lookups do not range-read across every intervening pack.
    let index_pool = if level > 0 && !git_packs.is_empty() {
        let offset = metadata.len();
        let sections = capsules.iter().flat_map(|capsule| {
            capsule
                .git_packs()
                .iter()
                .map(move |pack| capsule.section_bytes(pack.index_section()))
        });
        for (member, section) in git_packs.iter().zip(sections) {
            let start = usize::try_from(member.index().offset())
                .map_err(|_| contract_error("capsule run index offset overflows"))?;
            let length = usize::try_from(member.index().length())
                .map_err(|_| contract_error("capsule run index length overflows"))?;
            let end = start
                .checked_add(length)
                .filter(|end| *end <= capsule_bytes)
                .ok_or_else(|| contract_error("capsule run index range is invalid"))?;
            let section = section?;
            if section.len() != end - start {
                return Err(contract_error("capsule run index section length differs"));
            }
            metadata.extend_from_slice(&section);
        }
        Some(RunSectionLocation {
            offset: checked_run_body_offset(capsule_end, offset)?,
            length: (metadata.len() - offset) as u64,
            hash: blake3::hash(&metadata[offset..]).to_hex().to_string(),
        })
    } else {
        None
    };
    let visibility_pool =
        visibility_pool::build(&mut metadata, capsule_end, level, capsules, &locations)?;
    let catalog = CatalogPages::build(capsules)?
        .map(|(bytes, descriptor)| {
            let range = RunSectionLocation {
                offset: checked_run_body_offset(capsule_end, metadata.len())?,
                length: bytes.len() as u64,
                hash: blake3::hash(&bytes).to_hex().to_string(),
            };
            metadata.extend_from_slice(&bytes);
            Ok::<_, MetadataError>((range, descriptor))
        })
        .transpose()?;
    let bundle = bundle
        .map(|bundle| bundle.append(&mut metadata, capsule_end))
        .transpose()?;
    let admission = admission
        .filter(|admission| !admission.members.is_empty())
        .map(|admission| {
            if admission.members.values().flatten().any(|member| {
                usize::try_from(*member)
                    .ok()
                    .is_none_or(|member| member >= git_packs.len())
            }) {
                return Err(contract_error(
                    "capsule run admission references an absent pack member",
                ));
            }
            let bytes = admission.encode(git_packs.len())?;
            let offset = checked_run_body_offset(capsule_end, metadata.len())?;
            let length = u64::try_from(bytes.len())
                .map_err(|_| contract_error("capsule run admission length overflowed"))?;
            metadata.extend_from_slice(&bytes);
            Ok((
                admission,
                RunSectionLocation {
                    offset,
                    length,
                    hash: blake3::hash(&bytes).to_hex().to_string(),
                },
            ))
        })
        .transpose()?;
    let footer = CapsuleRunFooter {
        bundle,
        history,
        version: RUN_VERSION,
        level,
        capsules: locations,
        git_packs: git_packs.clone(),
        index_pool,
        visibility_pool,
        catalog: catalog.as_ref().map(|(range, _)| range.clone()),
        catalog_pages: catalog.as_ref().map(|(_, descriptor)| descriptor.clone()),
        admission: admission.as_ref().map(|(_, range)| range.clone()),
        admission_pages: admission
            .as_ref()
            .map(|(_, range)| {
                let start = range
                    .offset
                    .checked_sub(capsule_end)
                    .and_then(|start| usize::try_from(start).ok())
                    .ok_or_else(|| contract_error("capsule run admission offset overflowed"))?;
                let end = usize::try_from(range.length)
                    .ok()
                    .and_then(|length| start.checked_add(length))
                    .ok_or_else(|| contract_error("capsule run admission length overflowed"))?;
                let bytes = metadata.get(start..end).ok_or_else(|| {
                    contract_error("capsule run admission is outside its metadata")
                })?;
                AdmissionPages::decode(bytes)
            })
            .transpose()?,
    };
    let footer_bytes = serde_json::to_vec(&footer).map_err(|source| {
        MetadataError::Internal(format!("capsule run serialization failed: {source}"))
    })?;
    if footer_bytes.len() > MAX_RUN_FOOTER_BYTES {
        return Err(contract_error(format!(
            "capsule run footer exceeds {MAX_RUN_FOOTER_BYTES} bytes"
        )));
    }
    // Keep the wire layout checks shared with downloaded runs. Payload and
    // page commitments already come from verified capsules and their builders.
    let body_end = checked_run_body_offset(capsule_end, metadata.len())?;
    let index_end = validate_index_pool(&footer, capsule_end, body_end)?;
    let visibility_end = visibility_pool::validate(&footer, index_end, body_end)?;
    let catalog_end = validate_catalog(&footer, visibility_end, body_end)?;
    let bundle_end = bundle::validate(&footer, catalog_end, body_end)?;
    if let Some(range) = &footer.admission {
        validate_body_range(range, bundle_end, body_end)?;
    } else if bundle_end != body_end {
        return Err(corrupt("capsule runs do not cover the complete body"));
    }
    let footer_length = u64::try_from(footer_bytes.len())
        .map_err(|_| contract_error("capsule run footer length cannot be represented"))?;
    let capacity = capsule_bytes
        .checked_add(metadata.len())
        .and_then(|bytes| bytes.checked_add(footer_bytes.len()))
        .and_then(|bytes| bytes.checked_add(RUN_TRAILER_BYTES))
        .ok_or_else(|| contract_error("capsule run encoded length overflowed"))?;
    metadata.reserve_exact(footer_bytes.len() + RUN_TRAILER_BYTES);
    metadata.extend_from_slice(&footer_bytes);
    metadata.extend_from_slice(&footer_length.to_be_bytes());
    metadata.extend_from_slice(blake3::hash(&footer_bytes).as_bytes());
    metadata.extend_from_slice(RUN_MAGIC);
    Ok(RunMetadata {
        capacity,
        metadata,
        footer,
        footer_length,
        footer_hash: blake3::hash(&footer_bytes).to_hex().to_string(),
        git_packs,
        admission: admission.map(|(admission, _)| admission),
    })
}

pub(super) fn validate_level_count(level: u8, count: usize) -> Result<()> {
    if level_for_count(count)? != level {
        return Err(contract_error(
            "capsule run level does not match its bounded size class",
        ));
    }
    Ok(())
}

fn level_for_count(count: usize) -> Result<u8> {
    if count == 0 || count > MAX_CAPSULES_PER_RUN {
        return Err(contract_error("capsule run count is outside its bound"));
    }
    u8::try_from(usize::BITS - (count - 1).leading_zeros())
        .map_err(|_| contract_error("capsule run level cannot be represented"))
}

fn checked_run_body_offset(prefix: u64, bytes: usize) -> Result<u64> {
    u64::try_from(bytes)
        .ok()
        .and_then(|bytes| prefix.checked_add(bytes))
        .ok_or_else(|| contract_error("capsule run body offset overflowed"))
}

fn pack_members<C: CapsuleSource>(
    capsules: &[C],
    locations: &[RunCapsuleLocation],
) -> Result<Vec<PackMemberDescriptor>> {
    if capsules.len() != locations.len() {
        return Err(corrupt(
            "capsule run pack directory has a capsule count mismatch",
        ));
    }
    let mut members = Vec::new();
    for (capsule, location) in capsules.iter().zip(locations) {
        for descriptor in capsule.git_packs() {
            let range = |section: u32| -> Result<PackRange> {
                let section_index = usize::try_from(section)
                    .map_err(|_| corrupt("capsule section index cannot be represented"))?;
                let section_location = capsule
                    .sections()
                    .get(section_index)
                    .ok_or_else(|| corrupt("capsule section index is out of bounds"))?;
                let offset = location
                    .offset
                    .checked_add(section_location.offset())
                    .ok_or_else(|| corrupt("capsule run pack range overflowed"))?;
                // Capsule owns immutable bytes verified by its decoder. Moving
                // their range preserves the authenticated section commitment.
                PackRange::from_parts(offset, section_location.length(), section_location.blake3())
            };
            members.push(PackMemberDescriptor::new(
                range(descriptor.pack_section())?,
                range(descriptor.index_section())?,
                range(descriptor.reverse_index_section())?,
                range(descriptor.locator_section())?,
                descriptor.git_checksum(),
                descriptor.object_count(),
                descriptor.external_delta_bases().to_vec(),
            )?);
        }
    }
    Ok(members)
}

fn validate_location(location: &RunCapsuleLocation, expected_offset: u64) -> Result<()> {
    validate_content_hash(
        &location.hash,
        "capsule run capsule hash",
        "capsule-protocol capsule run",
    )?;
    validate_content_hash(
        &location.transaction_id,
        "capsule run transaction id",
        "capsule-protocol capsule run",
    )?;
    validate_content_hash(
        &location.base_root_digest,
        "capsule run base root digest",
        "capsule-protocol capsule run",
    )?;
    if location.length == 0 || location.offset != expected_offset {
        return Err(corrupt(
            "capsule run entries must be non-empty and contiguous",
        ));
    }
    Ok(())
}

fn section_location<C: CapsuleSource>(
    capsule: &C,
    run_offset: u64,
    kind: CapsuleSectionKind,
) -> Result<Option<RunSectionLocation>> {
    let mut found = None;
    for section in capsule
        .sections()
        .iter()
        .filter(|section| section.kind() == kind)
    {
        if found.is_some() {
            return Err(corrupt(format!("capsule has duplicate {kind:?} sections")));
        }
        found = Some(RunSectionLocation {
            offset: run_offset
                .checked_add(section.offset())
                .ok_or_else(|| corrupt("capsule run section offset overflowed"))?,
            length: section.length(),
            hash: section.blake3().to_owned(),
        });
    }
    Ok(found)
}

fn section_bytes_for_kind<C: CapsuleSource>(
    capsule: &C,
    kind: CapsuleSectionKind,
) -> Result<Option<Bytes>> {
    let mut sections = capsule
        .sections()
        .iter()
        .enumerate()
        .filter(|(_, section)| section.kind() == kind);
    let Some((index, _)) = sections.next() else {
        return Ok(None);
    };
    if sections.next().is_some() {
        return Err(corrupt(format!("capsule has duplicate {kind:?} sections")));
    }
    let index =
        u32::try_from(index).map_err(|_| corrupt("capsule section index cannot be represented"))?;
    capsule.section_bytes(index).map(Some)
}

fn validate_control_descriptors(capsule: &Capsule, location: &RunCapsuleLocation) -> Result<()> {
    let expected = section_location(capsule, location.offset, CapsuleSectionKind::RefTransaction)?
        .ok_or_else(|| corrupt("capsule run transaction section is missing"))?;
    if location.transaction != expected {
        return Err(corrupt(
            "capsule run transaction control range does not match capsule",
        ));
    }
    for (kind, declared) in [
        (
            CapsuleSectionKind::VisibilityDelta,
            location.visibility.as_ref(),
        ),
        (CapsuleSectionKind::CatalogDelta, location.catalog.as_ref()),
    ] {
        if let Some(declared) = declared {
            let expected = section_location(capsule, location.offset, kind)?
                .ok_or_else(|| corrupt("capsule run optional control section is missing"))?;
            if declared != &expected {
                return Err(corrupt(
                    "capsule run optional control range does not match capsule",
                ));
            }
        }
    }
    Ok(())
}

fn validate_control_bundle(capsule: &Capsule, location: &RunCapsuleLocation) -> Result<()> {
    let transaction = capsule.section_bytes(0)?;
    let transaction_range = PackRange::from_parts(
        location.transaction.offset,
        location.transaction.length,
        location.transaction.hash.clone(),
    )?;
    verify_control_section(Some(&transaction_range), Some(&transaction), "transaction")?;
    let embedded_transaction = Bytes::from(location.control.transaction.clone());
    verify_control_section(
        Some(&transaction_range),
        Some(&embedded_transaction),
        "transaction",
    )?;
    let visibility = section_bytes_for_kind(capsule, CapsuleSectionKind::VisibilityDelta)?;
    let catalog = section_bytes_for_kind(capsule, CapsuleSectionKind::CatalogDelta)?;
    let visibility_range = location
        .visibility
        .as_ref()
        .map(|range| PackRange::from_parts(range.offset, range.length, range.hash.clone()))
        .transpose()?;
    let catalog_range = location
        .catalog
        .as_ref()
        .map(|range| PackRange::from_parts(range.offset, range.length, range.hash.clone()))
        .transpose()?;
    verify_control_section(visibility_range.as_ref(), visibility.as_ref(), "visibility")?;
    verify_control_section(catalog_range.as_ref(), catalog.as_ref(), "catalog")?;
    if visibility
        .as_ref()
        .map(|bytes| super::visibility::VisibilityPages::decode(bytes))
        .transpose()?
        != location.control.visibility_pages
    {
        return Err(corrupt(
            "visibility page descriptor differs from its capsule",
        ));
    }
    Ok(())
}

fn validate_control_range(
    range: &RunSectionLocation,
    control_offset: u64,
    object_size: u64,
) -> Result<()> {
    validate_content_hash(
        &range.hash,
        "capsule run control section hash",
        "capsule-protocol capsule run",
    )?;
    let end = range
        .offset
        .checked_add(range.length)
        .ok_or_else(|| corrupt("capsule run control range overflowed"))?;
    if range.offset >= control_offset || end > control_offset || end > object_size {
        return Err(corrupt("capsule run control range is outside the body"));
    }
    Ok(())
}

fn git_index_ranges(
    members: &[PackMemberDescriptor],
    pool: Option<&RunSectionLocation>,
) -> Result<Vec<PackRange>> {
    let Some(pool) = pool else {
        return Ok(members
            .iter()
            .map(|member| member.index().clone())
            .collect());
    };
    let mut offset = pool.offset;
    members
        .iter()
        .map(|member| {
            let index = member.index();
            let range = PackRange::from_parts(offset, index.length(), index.blake3())?;
            offset = offset
                .checked_add(index.length())
                .ok_or_else(|| corrupt("capsule run pooled index range overflows"))?;
            Ok(range)
        })
        .collect()
}

fn validate_index_pool(
    footer: &CapsuleRunFooter,
    capsule_end: u64,
    control_offset: u64,
) -> Result<u64> {
    let required = footer.level > 0 && !footer.git_packs.is_empty();
    if required != footer.index_pool.is_some() {
        return Err(corrupt(
            "capsule run index pool does not match its level and members",
        ));
    }
    let Some(pool) = footer.index_pool.as_ref() else {
        return Ok(capsule_end);
    };
    let end = footer
        .visibility_pool
        .as_ref()
        .or(footer.catalog.as_ref())
        .or(footer.admission.as_ref())
        .map_or(control_offset, |range| range.offset);
    validate_body_range(pool, capsule_end, end)?;
    let length = footer.git_packs.iter().try_fold(0_u64, |total, member| {
        total
            .checked_add(member.index().length())
            .ok_or_else(|| corrupt("capsule run index pool length overflows"))
    })?;
    if pool.length != length {
        return Err(corrupt(
            "capsule run index pool length does not match its members",
        ));
    }
    Ok(end)
}

fn validate_catalog(footer: &CapsuleRunFooter, offset: u64, control_offset: u64) -> Result<u64> {
    CatalogPages::validate_presence(footer.catalog_pages.as_ref(), &footer.capsules)?;
    match (&footer.catalog, &footer.catalog_pages) {
        (None, None) => Ok(offset),
        (Some(range), Some(pages)) => {
            let end = footer
                .admission
                .as_ref()
                .map_or(control_offset, |range| range.offset);
            validate_body_range(range, offset, end)?;
            pages.validate_region(range.length, footer.capsules.len())?;
            Ok(end)
        }
        _ => Err(corrupt("run catalog section and page roots differ")),
    }
}

fn validate_body_range(
    range: &RunSectionLocation,
    expected_offset: u64,
    body_end: u64,
) -> Result<()> {
    validate_content_hash(
        &range.hash,
        "capsule run sidecar hash",
        "capsule-protocol capsule run",
    )?;
    if range.offset != expected_offset {
        return Err(corrupt(
            "capsule run sidecar is not contiguous with its predecessor",
        ));
    }
    let end = range
        .offset
        .checked_add(range.length)
        .ok_or_else(|| corrupt("capsule run sidecar range overflowed"))?;
    if range.length == 0 || end != body_end {
        return Err(corrupt(
            "capsule run sidecar does not cover its body interval",
        ));
    }
    Ok(())
}

fn verify_control_section(
    expected: Option<&PackRange>,
    actual: Option<&Bytes>,
    label: &str,
) -> Result<()> {
    match (expected, actual) {
        (Some(expected), Some(actual))
            if blake3::hash(actual).to_hex().as_str() == expected.blake3() =>
        {
            Ok(())
        }
        (None, None) => Ok(()),
        (Some(_), Some(_)) => Err(corrupt(format!(
            "capsule run {label} control section hash does not match"
        ))),
        (Some(_), None) | (None, Some(_)) => Err(corrupt(format!(
            "capsule run {label} control section presence does not match"
        ))),
    }
}

fn contract_error(reason: impl Into<String>) -> MetadataError {
    MetadataError::CapsuleContract {
        record: "capsule run",
        reason: reason.into(),
    }
}

fn corrupt(reason: impl Into<String>) -> MetadataError {
    MetadataError::CorruptObject {
        path: "capsule-protocol capsule run".to_owned(),
        reason: reason.into(),
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, clippy::expect_used, reason = "test assertions")]
mod tests;
