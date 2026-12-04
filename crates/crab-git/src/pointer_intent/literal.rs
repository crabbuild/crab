use std::collections::{BTreeMap, BTreeSet};

use gix_hash::ObjectId;

/// A literal claim conflicts with verified Git bytes or captured native authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct LiteralAdmissionError(&'static str);

impl LiteralAdmissionError {
    /// Return the stable admission failure for request validation boundaries.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        self.0
    }
}

/// Preserve literal meaning across an operation-selected counterpart capture.
///
/// Call in each direction when combining two metadata captures. Visible native
/// or ambiguous OIDs require matching exact literal evidence; unrelated hidden
/// objects provide no authority. Callers select OIDs from verified visibility,
/// not physical pack presence or reconstruction payload hashes.
pub fn verify_literal_overlap(
    literals: &BTreeMap<String, u64>,
    counterpart_literals: &BTreeMap<String, u64>,
    counterpart_visible: &BTreeSet<ObjectId>,
) -> Result<(), LiteralAdmissionError> {
    for (oid, size) in literals {
        let blob = literal_identity(oid, *size)?;
        verify_counterpart(
            *size,
            counterpart_literals.get(oid).copied(),
            counterpart_visible.contains(&blob),
        )?;
    }
    Ok(())
}

fn literal_identity(oid: &str, size: u64) -> Result<ObjectId, LiteralAdmissionError> {
    let blob = ObjectId::from_hex(oid.as_bytes())
        .map_err(|_| LiteralAdmissionError("literal Git identity is invalid"))?;
    if blob.as_bytes().len() != 20 || blob.to_string() != oid {
        return Err(LiteralAdmissionError("literal Git identity is invalid"));
    }
    if !(1..crate::MAX_LFS_POINTER_SIZE as u64).contains(&size) {
        return Err(LiteralAdmissionError("literal Git length is invalid"));
    }
    Ok(blob)
}

fn verify_counterpart(
    size: u64,
    existing: Option<u64>,
    visible: bool,
) -> Result<(), LiteralAdmissionError> {
    if existing.is_some_and(|expected| expected != size) {
        return Err(LiteralAdmissionError(
            "literal Git length conflicts with captured authority",
        ));
    }
    if visible && existing != Some(size) {
        return Err(LiteralAdmissionError(
            "literal Git intent conflicts with admitted managed or ambiguous prior content",
        ));
    }
    Ok(())
}

/// Validate exact literal claims using already verified Git and captured intent.
///
/// `verified_native` contains reachable, identity-verified native-shaped bytes,
/// including their actual Git lengths. Retained evidence can survive ref deletion.
/// Prepared native claims are exact Git OIDs, never reconstruction payload hashes.
pub fn admit_literals(
    rows: &BTreeMap<String, u64>,
    verified_native: &BTreeMap<ObjectId, u64>,
    retained: &BTreeMap<String, u64>,
    managed: &BTreeSet<ObjectId>,
    visible: &BTreeSet<ObjectId>,
    prepared_native: &BTreeSet<ObjectId>,
) -> Result<(), LiteralAdmissionError> {
    for (oid, size) in rows {
        let blob = literal_identity(oid, *size)?;
        let existing = retained.get(oid);
        verify_counterpart(*size, existing.copied(), visible.contains(&blob))?;
        if verified_native.get(&blob) != Some(size) && existing != Some(size) {
            return Err(LiteralAdmissionError(
                "literal Git identity and length are absent from the verified plan",
            ));
        }
        if managed.contains(&blob) {
            return Err(LiteralAdmissionError(
                "literal Git intent conflicts with admitted managed or ambiguous prior content",
            ));
        }
        if prepared_native.contains(&blob) {
            return Err(LiteralAdmissionError(
                "literal Git blob cannot bind prepared native content",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captured_literal_overlap_requires_exact_evidence_only_for_visible_counterparts() {
        let oid = ObjectId::from_hex(b"1111111111111111111111111111111111111111").unwrap();
        let rows = BTreeMap::from([(oid.to_string(), 100)]);
        let visible = BTreeSet::from([oid]);
        assert!(verify_literal_overlap(&rows, &rows, &visible).is_ok());
        assert!(verify_literal_overlap(&rows, &BTreeMap::new(), &visible).is_err());
        assert!(verify_literal_overlap(&rows, &BTreeMap::new(), &BTreeSet::new()).is_ok());
        assert!(
            verify_literal_overlap(
                &rows,
                &BTreeMap::from([(oid.to_string(), 101)]),
                &BTreeSet::new()
            )
            .is_err()
        );
        let other = ObjectId::from_hex(b"2222222222222222222222222222222222222222").unwrap();
        assert!(
            verify_literal_overlap(&rows, &BTreeMap::from([(other.to_string(), 100)]), &visible)
                .is_err()
        );
    }

    #[test]
    fn retained_exact_literals_survive_deleted_refs_but_not_managed_reuse() {
        let oid = ObjectId::from_hex(b"1111111111111111111111111111111111111111").unwrap();
        let rows = BTreeMap::from([(oid.to_string(), 100)]);
        let empty = BTreeSet::new();
        assert!(admit_literals(&rows, &BTreeMap::new(), &rows, &empty, &empty, &empty).is_ok());
        assert!(
            admit_literals(
                &rows,
                &BTreeMap::new(),
                &rows,
                &BTreeSet::from([oid]),
                &empty,
                &empty
            )
            .is_err()
        );
    }

    #[test]
    fn literal_admission_binds_actual_git_identity_length_and_authority() {
        let oid = ObjectId::from_hex(b"1111111111111111111111111111111111111111").unwrap();
        let rows = BTreeMap::from([(oid.to_string(), 100)]);
        let verified = BTreeMap::from([(oid, 100)]);
        let empty = BTreeSet::new();
        assert!(admit_literals(&rows, &verified, &BTreeMap::new(), &empty, &empty, &empty).is_ok());
        for (length, managed, visible, prepared) in [
            (101, empty.clone(), empty.clone(), empty.clone()),
            (100, BTreeSet::from([oid]), empty.clone(), empty.clone()),
            (100, empty.clone(), BTreeSet::from([oid]), empty.clone()),
            (100, empty.clone(), empty.clone(), BTreeSet::from([oid])),
        ] {
            assert!(
                admit_literals(
                    &rows,
                    &BTreeMap::from([(oid, length)]),
                    &BTreeMap::new(),
                    &managed,
                    &visible,
                    &prepared
                )
                .is_err()
            );
        }
    }
}
