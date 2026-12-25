//! Immutable protocol records whose copies share one allocation.

use std::{ops::Deref, sync::Arc};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// One decoded record. It encodes exactly as the record itself.
///
/// Every captured state of a repository holds the descriptors of all its runs, so
/// copying one must not copy its hashes.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Shared<T: Eq>(Arc<T>);

impl<T: Eq> Shared<T> {
    pub(super) fn new(record: T) -> Self {
        Self(Arc::new(record))
    }

    #[cfg(test)]
    pub(super) fn edit(&mut self) -> &mut T
    where
        T: Clone,
    {
        Arc::make_mut(&mut self.0)
    }
}

impl<T: Eq> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T: Eq> Deref for Shared<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Eq + Serialize> Serialize for Shared<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        T::serialize(self, serializer)
    }
}

impl<'de, T: Eq + Deserialize<'de>> Deserialize<'de> for Shared<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        T::deserialize(deserializer).map(Self::new)
    }
}
