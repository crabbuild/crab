//! Exact immutable memberships sharing a validated object dictionary and bitmap chunks.
use super::{
    GitVisibilityOid, MAX_GIT_VISIBILITY_OBJECTS, Result, corrupt, decode_oid, validate_sorted_oids,
};
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer, ser::SerializeSeq};

/// Fixed bitmap chunk width; each byte maps eight consecutive dictionary ordinals.
pub const VISIBILITY_CHUNK_BYTES: usize = 128;
const CHUNK_BITS: usize = VISIBILITY_CHUNK_BYTES * 8;

pub(crate) type SharedVisibilityParts<'a> = (
    &'a Arc<GitVisibilityDictionary>,
    &'a [Arc<[u8; VISIBILITY_CHUNK_BYTES]>],
);

/// A sorted, validated dictionary that can be shared across one visibility transaction.
#[derive(Debug, PartialEq, Eq)]
pub struct GitVisibilityDictionary {
    objects: Vec<String>,
}

impl GitVisibilityDictionary {
    pub(crate) fn objects(&self) -> &[String] {
        &self.objects
    }

    /// Validate canonical OIDs once before any memberships can borrow this dictionary.
    pub fn new(objects: Vec<String>) -> Result<Arc<Self>> {
        if objects.len() as u64 > MAX_GIT_VISIBILITY_OBJECTS {
            return Err(corrupt("visibility dictionary contains too many objects"));
        }
        validate_sorted_oids(objects.iter(), "dictionary")?;
        Ok(Arc::new(Self { objects }))
    }
}

#[derive(Debug, Clone)]
struct Shared {
    dictionary: Arc<GitVisibilityDictionary>,
    chunks: Arc<[Arc<[u8; VISIBILITY_CHUNK_BYTES]>]>,
    count: usize,
}

/// Exact sorted OIDs, stored as a list or immutable memberships in a shared dictionary.
///
/// Sharing never grants visibility: every set retains its own complete bitmap.
/// Serializing this value preserves the existing JSON array contract. Paged codecs
/// must explicitly encode its shared representation to avoid expanding memberships.
#[derive(Debug, Clone)]
pub struct GitVisibilityObjects(Storage);

#[derive(Debug, Clone)]
enum Storage {
    // Cloned hints retain immutable OIDs; empty sets need no shared allocation.
    List(Option<Arc<[String]>>),
    Shared(Shared),
    Sparse {
        dictionary: Arc<GitVisibilityDictionary>,
        positions: Arc<[u32]>,
    },
}

impl GitVisibilityObjects {
    /// Admit exact bitmap chunks against one immutable canonical dictionary.
    /// All chunks, including a padded final chunk, cover exactly that dictionary.
    pub fn from_shared_chunks(
        dictionary: Arc<GitVisibilityDictionary>,
        chunks: Vec<Arc<[u8; VISIBILITY_CHUNK_BYTES]>>,
    ) -> Result<Self> {
        let length = dictionary.objects.len();
        if chunks.len() != length.div_ceil(CHUNK_BITS) {
            return Err(corrupt("visibility bitmap does not cover its dictionary"));
        }
        if let Some(chunk) = chunks.last() {
            let used = length % CHUNK_BITS;
            if used != 0 {
                let byte = used / 8;
                let bits = used % 8;
                if (bits != 0 && chunk[byte] >> bits != 0)
                    || chunk[byte + usize::from(bits != 0)..]
                        .iter()
                        .any(|byte| *byte != 0)
                {
                    return Err(corrupt("visibility bitmap has nonzero dictionary padding"));
                }
            }
        }
        let count = chunks
            .iter()
            .flat_map(|chunk| chunk.iter())
            .map(|byte| byte.count_ones() as usize)
            .sum();
        Ok(Self(Storage::Shared(Shared {
            dictionary,
            chunks: chunks.into(),
            count,
        })))
    }

    /// Admit canonical sparse ordinals without allocating a dictionary-sized bitmap.
    pub fn from_shared_ordinals(
        dictionary: Arc<GitVisibilityDictionary>,
        positions: Vec<u32>,
    ) -> Result<Self> {
        if positions.windows(2).any(|pair| pair[0] >= pair[1])
            || positions
                .last()
                .is_some_and(|position| *position as usize >= dictionary.objects.len())
        {
            return Err(corrupt(
                "sparse visibility ordinals are unordered or outside their dictionary",
            ));
        }
        Ok(Self(Storage::Sparse {
            dictionary,
            positions: positions.into(),
        }))
    }

    pub(crate) fn sharing_identity(&self) -> Option<(usize, usize, usize)> {
        match &self.0 {
            Storage::List(_) => None,
            Storage::Shared(set) => Some((
                Arc::as_ptr(&set.dictionary) as usize,
                set.chunks.as_ptr() as usize,
                set.chunks.len(),
            )),
            Storage::Sparse {
                dictionary,
                positions,
            } => Some((
                Arc::as_ptr(dictionary) as usize,
                positions.as_ptr() as usize,
                positions.len(),
            )),
        }
    }

    pub(crate) fn shared_dictionary(&self) -> Option<&Arc<GitVisibilityDictionary>> {
        match &self.0 {
            Storage::List(_) => None,
            Storage::Shared(set) => Some(&set.dictionary),
            Storage::Sparse { dictionary, .. } => Some(dictionary),
        }
    }

    pub(crate) fn shared_parts(&self) -> Option<SharedVisibilityParts<'_>> {
        match &self.0 {
            Storage::List(_) | Storage::Sparse { .. } => None,
            Storage::Shared(set) => Some((&set.dictionary, &set.chunks)),
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        match &self.0 {
            Storage::List(objects) => objects.as_deref().unwrap_or_default().len(),
            Storage::Shared(set) => set.count,
            Storage::Sparse { positions, .. } => positions.len(),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Union exact memberships without expanding shared sets into repeated OID lists.
    /// Objects retained only by a dictionary remain absent unless a set contains them.
    pub fn union<'a>(sets: impl IntoIterator<Item = &'a Self>) -> Result<Self> {
        let sets = sets
            .into_iter()
            .filter(|set| !set.is_empty())
            .collect::<Vec<_>>();
        for set in &sets {
            set.validate("union")?;
        }
        let Some(first) = sets.first() else {
            return Ok(Vec::new().into());
        };
        if sets.len() == 1 {
            return Ok((*first).clone());
        }
        if let Some(dictionary) = first.shared_dictionary().cloned()
            && sets.iter().all(|set| {
                set.shared_dictionary()
                    .is_some_and(|other| Arc::ptr_eq(&dictionary, other))
            })
        {
            let mut chunks =
                vec![[0_u8; VISIBILITY_CHUNK_BYTES]; dictionary.objects.len().div_ceil(CHUNK_BITS)];
            for set in sets {
                match &set.0 {
                    Storage::Shared(shared) => {
                        for (output, input) in chunks.iter_mut().zip(shared.chunks.iter()) {
                            for (output, input) in output.iter_mut().zip(input.iter()) {
                                *output |= input;
                            }
                        }
                    }
                    Storage::Sparse { positions, .. } => {
                        for position in positions.iter().copied() {
                            let position = position as usize;
                            chunks[position / CHUNK_BITS][position % CHUNK_BITS / 8] |=
                                1 << (position % 8);
                        }
                    }
                    Storage::List(_) => return Err(corrupt("visibility union dictionary changed")),
                }
            }
            return Self::from_shared_chunks(
                dictionary,
                chunks.into_iter().map(Arc::new).collect(),
            );
        }
        let mut objects = std::collections::BTreeSet::new();
        for set in sets {
            for oid in set {
                objects.insert(oid);
                if objects.len() as u64 > MAX_GIT_VISIBILITY_OBJECTS {
                    return Err(corrupt("visibility union contains too many objects"));
                }
            }
        }
        Ok(objects.into_iter().cloned().collect::<Vec<_>>().into())
    }

    /// Iterate exact OIDs in canonical order without allocating per-ref strings.
    pub fn iter(&self) -> GitVisibilityObjectIter<'_> {
        GitVisibilityObjectIter(match &self.0 {
            Storage::List(objects) => Iter::List(objects.as_deref().unwrap_or_default().iter()),
            Storage::Sparse {
                dictionary,
                positions,
            } => Iter::Sparse {
                dictionary,
                positions: positions.iter(),
            },
            Storage::Shared(set) => Iter::Shared {
                set,
                byte: 0,
                pending: 0,
                remaining: set.count,
            },
        })
    }

    /// Decode each membership as a binary SHA-1 identity, retaining canonical OID errors.
    pub fn binary_oids(&self) -> impl Iterator<Item = Result<GitVisibilityOid>> + '_ {
        self.iter().map(|oid| decode_oid(oid))
    }

    #[must_use]
    pub fn contains(&self, oid: &str) -> bool {
        match &self.0 {
            Storage::List(objects) => objects
                .as_deref()
                .unwrap_or_default()
                .binary_search_by(|value| value.as_str().cmp(oid))
                .is_ok(),
            Storage::Sparse {
                dictionary,
                positions,
            } => dictionary
                .objects
                .binary_search_by(|value| value.as_str().cmp(oid))
                .is_ok_and(|position| positions.binary_search(&(position as u32)).is_ok()),
            Storage::Shared(set) => set
                .dictionary
                .objects
                .binary_search_by(|value| value.as_str().cmp(oid))
                .is_ok_and(|position| {
                    set.chunks[position / CHUNK_BITS][position % CHUNK_BITS / 8]
                        & (1 << (position % 8))
                        != 0
                }),
        }
    }

    /// Return the canonical set position or insertion point, as with a sorted slice.
    pub fn binary_search(&self, oid: &str) -> std::result::Result<usize, usize> {
        match &self.0 {
            Storage::List(objects) => objects
                .as_deref()
                .unwrap_or_default()
                .binary_search_by(|value| value.as_str().cmp(oid)),
            Storage::Sparse {
                dictionary,
                positions,
            } => {
                let index = dictionary
                    .objects
                    .binary_search_by(|value| value.as_str().cmp(oid));
                let rank = positions.binary_search(&(index.unwrap_or_else(|index| index) as u32));
                match (index, rank) {
                    (Ok(_), Ok(rank)) => Ok(rank),
                    (_, Ok(rank) | Err(rank)) => Err(rank),
                }
            }
            Storage::Shared(set) => {
                let dictionary_position = set
                    .dictionary
                    .objects
                    .binary_search_by(|value| value.as_str().cmp(oid))
                    .unwrap_or_else(|position| position);
                let before = (0..dictionary_position / 8)
                    .map(|byte| {
                        set.chunks[byte / VISIBILITY_CHUNK_BYTES][byte % VISIBILITY_CHUNK_BYTES]
                            .count_ones() as usize
                    })
                    .sum::<usize>();
                let byte = dictionary_position / 8;
                let remainder = dictionary_position % 8;
                let bits = set
                    .chunks
                    .get(byte / VISIBILITY_CHUNK_BYTES)
                    .map_or(0, |chunk| chunk[byte % VISIBILITY_CHUNK_BYTES]);
                let before =
                    before + (bits & ((1u16 << remainder) - 1) as u8).count_ones() as usize;
                if self.contains(oid) {
                    Ok(before)
                } else {
                    Err(before)
                }
            }
        }
    }

    pub(super) fn validate(&self, field: &str) -> Result<()> {
        match &self.0 {
            Storage::List(objects) => {
                validate_sorted_oids(objects.as_deref().unwrap_or_default().iter(), field)
            }
            // Construction proved dictionary order, all ordinals and padding. Both
            // the dictionary and chunks are immutable and privately retained.
            Storage::Shared(_) | Storage::Sparse { .. } => Ok(()),
        }
    }

    pub(super) fn is_disjoint(&self, other: &Self) -> bool {
        if self.is_empty() || other.is_empty() {
            return true;
        }
        if let (Storage::Shared(a), Storage::Shared(b)) = (&self.0, &other.0)
            && Arc::ptr_eq(&a.dictionary, &b.dictionary)
        {
            return a
                .chunks
                .iter()
                .zip(b.chunks.iter())
                .all(|(a, b)| a.iter().zip(b.iter()).all(|(a, b)| a & b == 0));
        }
        // Lists may not yet be validated. Callers validate before comparing sets.
        if self.len() <= other.len() {
            self.iter().all(|oid| !other.contains(oid))
        } else {
            other.iter().all(|oid| !self.contains(oid))
        }
    }
}

impl From<Vec<String>> for GitVisibilityObjects {
    fn from(objects: Vec<String>) -> Self {
        Self(Storage::List((!objects.is_empty()).then(|| objects.into())))
    }
}

impl Default for GitVisibilityObjects {
    fn default() -> Self {
        Vec::new().into()
    }
}

impl PartialEq for GitVisibilityObjects {
    fn eq(&self, other: &Self) -> bool {
        if let (Storage::Shared(a), Storage::Shared(b)) = (&self.0, &other.0)
            && Arc::ptr_eq(&a.dictionary, &b.dictionary)
        {
            return a.chunks == b.chunks;
        }
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl Eq for GitVisibilityObjects {}

impl<const N: usize> PartialEq<[String; N]> for GitVisibilityObjects {
    fn eq(&self, other: &[String; N]) -> bool {
        self.iter().eq(other.iter())
    }
}

/// Borrowed iterator over exact canonical memberships.
pub struct GitVisibilityObjectIter<'a>(Iter<'a>);

enum Iter<'a> {
    List(std::slice::Iter<'a, String>),
    Sparse {
        dictionary: &'a GitVisibilityDictionary,
        positions: std::slice::Iter<'a, u32>,
    },
    Shared {
        set: &'a Shared,
        byte: usize,
        pending: u8,
        remaining: usize,
    },
}

impl<'a> Iterator for GitVisibilityObjectIter<'a> {
    type Item = &'a String;

    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            Iter::List(objects) => objects.next(),
            Iter::Sparse {
                dictionary,
                positions,
            } => positions
                .next()
                .map(|position| &dictionary.objects[*position as usize]),
            Iter::Shared {
                set,
                byte,
                pending,
                remaining,
            } => loop {
                if *pending != 0 {
                    let bit = pending.trailing_zeros() as usize;
                    *pending &= *pending - 1;
                    *remaining -= 1;
                    return set.dictionary.objects.get((*byte - 1) * 8 + bit);
                }
                let chunk = set.chunks.get(*byte / VISIBILITY_CHUNK_BYTES)?;
                *pending = chunk[*byte % VISIBILITY_CHUNK_BYTES];
                *byte += 1;
            },
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = match &self.0 {
            Iter::List(objects) => objects.len(),
            Iter::Sparse { positions, .. } => positions.len(),
            Iter::Shared { remaining, .. } => *remaining,
        };
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for GitVisibilityObjectIter<'_> {}

impl std::iter::FusedIterator for GitVisibilityObjectIter<'_> {}

impl<'a> IntoIterator for &'a GitVisibilityObjects {
    type Item = &'a String;
    type IntoIter = GitVisibilityObjectIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl Serialize for GitVisibilityObjects {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut sequence = serializer.serialize_seq(Some(self.len()))?;
        for oid in self {
            sequence.serialize_element(oid)?;
        }
        sequence.end()
    }
}

impl<'de> Deserialize<'de> for GitVisibilityObjects {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        Vec::<String>::deserialize(deserializer).map(Into::into)
    }
}

#[cfg(test)]
#[path = "object_set_tests.rs"]
mod tests;
