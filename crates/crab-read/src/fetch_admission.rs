use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};

use crab_metadata::commit_graph::CommitGraphTraversal;
use crab_metadata::manifests::{Manifest, manifest_reachable_objects};

use crate::hidden_refs;

/// A single object request from a fetch batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchWant {
    pub sha: String,
    pub ref_name: String,
}

impl FetchWant {
    /// Creates a fetch-want request from a raw object id and ref target.
    #[must_use]
    pub fn new(sha: impl Into<String>, ref_name: impl Into<String>) -> Self {
        Self {
            sha: sha.into(),
            ref_name: ref_name.into(),
        }
    }
}

/// Upload-pack admission policy for raw object wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchAdmissionPolicy {
    pub allow_any_sha_in_want: bool,
    pub allow_tip_sha_in_want: bool,
    pub allow_reachable_sha_in_want: bool,
    pub transfer_hide_refs: Vec<String>,
}

impl Default for FetchAdmissionPolicy {
    fn default() -> Self {
        Self {
            allow_any_sha_in_want: false,
            allow_tip_sha_in_want: true,
            allow_reachable_sha_in_want: false,
            transfer_hide_refs: Vec::new(),
        }
    }
}

/// Reason a fetch want is denied by read-side admission policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchAdmissionReject {
    NotReachable { sha: String },
    NotAtTip { sha: String },
    NotAllowed { sha: String, reason: String },
}

/// Validates raw fetch wants against the manifest and upload-pack policy.
///
/// Hidden refs are removed from the advertised tip and reachable sets before
/// object admission is evaluated.
#[must_use]
pub fn validate_fetch_wants_with_manifest(
    wants: &[FetchWant],
    manifest: &Manifest,
    graph: Option<&dyn CommitGraphTraversal>,
    policy: &FetchAdmissionPolicy,
) -> Vec<(FetchWant, std::result::Result<(), FetchAdmissionReject>)> {
    let hidden_refs = hidden_refs::compile(&policy.transfer_hide_refs);
    let visible_manifest = visible_manifest(manifest, &hidden_refs, policy);
    let tip_set: HashSet<&str> = visible_manifest.refs.values().map(String::as_str).collect();
    let mut reachable_set: Option<HashSet<String>> = None;

    wants
        .iter()
        .map(|want| {
            if hidden_refs.is_match(&want.ref_name) {
                return (
                    want.clone(),
                    Err(FetchAdmissionReject::NotAllowed {
                        sha: want.sha.clone(),
                        reason: "hidden-ref target".to_owned(),
                    }),
                );
            }

            if policy.allow_any_sha_in_want {
                return (want.clone(), Ok(()));
            }

            if policy.allow_tip_sha_in_want && tip_set.contains(want.sha.as_str()) {
                return (want.clone(), Ok(()));
            }

            if policy.allow_reachable_sha_in_want {
                let set = reachable_set
                    .get_or_insert_with(|| manifest_reachable_objects(&visible_manifest, graph));
                if set.contains(&want.sha) {
                    return (want.clone(), Ok(()));
                }
                return (
                    want.clone(),
                    Err(FetchAdmissionReject::NotReachable {
                        sha: want.sha.clone(),
                    }),
                );
            }

            (
                want.clone(),
                Err(FetchAdmissionReject::NotAtTip {
                    sha: want.sha.clone(),
                }),
            )
        })
        .collect()
}

fn visible_manifest<'a>(
    manifest: &'a Manifest,
    hidden_refs: &globset::GlobSet,
    policy: &FetchAdmissionPolicy,
) -> Cow<'a, Manifest> {
    if policy.transfer_hide_refs.is_empty() {
        return Cow::Borrowed(manifest);
    }

    let visible_refs: BTreeMap<String, String> = manifest
        .refs
        .iter()
        .filter(|(name, _)| !hidden_refs.is_match(name.as_str()))
        .map(|(name, sha)| (name.clone(), sha.clone()))
        .collect();
    let mut manifest = manifest.clone();
    manifest.refs = visible_refs;
    Cow::Owned(manifest)
}

#[cfg(test)]
#[path = "fetch_admission_tests.rs"]
mod tests;
