//! Objects received with one ref batch, read by validation before the repository.
//!
//! The receiver parses each object once, while its bytes are at hand. A pushed
//! pack stays quarantined on local disk. A fetched pack can retain structure
//! alone, so validation and visibility planning need neither its bytes nor
//! local files.

use bytes::Bytes;

use super::*;
use crate::incoming_pack::Parsed;

/// Objects validation reads before the committed repository source.
///
/// Sealed: [`IncomingPack`] supplies a quarantined pack and [`VerifiedObjects`]
/// supplies structure parsed while a fetched pack streamed.
pub trait Received: private::Sealed {
    /// Every received object, in a stable order.
    fn objects(&self) -> impl Iterator<Item = (ObjectId, ReceivedEntry)> + '_;

    fn get(&self, oid: &ObjectId) -> Option<ReceivedEntry>;

    /// Require that a received object passes the receive rules and return its pointer.
    fn check(&self, oid: &ObjectId) -> Result<PointerKind>;

    /// Structure of a received object that passes the receive rules.
    fn load(&self, oid: &ObjectId) -> Result<Option<ReceivedObject>>;

    /// Bytes of a received object, if the receiver kept them.
    fn read(&self, oid: &ObjectId) -> Result<Option<BaseObject>>;

    /// Two received trees without the entries that both have, if the receiver knows
    /// the others. [`Self::load`] can take many times as long.
    fn difference(
        &self,
        _old: &ObjectId,
        _new: &ObjectId,
    ) -> Option<(ReceivedObject, ReceivedObject)> {
        None
    }
}

/// Facts the receiver verified about one object.
#[derive(Clone, Copy)]
pub struct ReceivedEntry {
    pub kind: Kind,
    pub size: usize,
    /// The authorized repository lookup supplied this object as a delta base.
    pub base: bool,
}

/// One received object as validation consumes it.
pub struct ReceivedObject(pub(super) Arc<Node>);

mod private {
    pub trait Sealed {}

    impl Sealed for crate::incoming_pack::IncomingPack {}

    impl Sealed for super::VerifiedObjects {}
}

impl From<&crate::incoming_pack::IncomingObject> for ReceivedEntry {
    fn from(object: &crate::incoming_pack::IncomingObject) -> Self {
        Self {
            kind: object.kind,
            size: object.size,
            base: object.base,
        }
    }
}

impl Received for IncomingPack {
    fn objects(&self) -> impl Iterator<Item = (ObjectId, ReceivedEntry)> + '_ {
        IncomingPack::objects(self).map(|object| (object.oid, object.into()))
    }

    fn get(&self, oid: &ObjectId) -> Option<ReceivedEntry> {
        self.object(oid).map(ReceivedEntry::from)
    }

    fn check(&self, oid: &ObjectId) -> Result<PointerKind> {
        if let Some(Parsed::Dropped) = self.object(oid).map(|object| &object.parsed) {
            return Ok(PointerKind::NotAPointer);
        }
        let object = Received::load(self, oid)?.ok_or(ReceivePlanError::Missing { oid: *oid })?;
        Ok(object.0.pointer.clone())
    }

    fn load(&self, oid: &ObjectId) -> Result<Option<ReceivedObject>> {
        let Some(object) = self.object(oid) else {
            return Ok(None);
        };
        let node = match &object.parsed {
            Parsed::Retained(node) => Arc::clone(node),
            Parsed::Dropped if object.kind == Kind::Tree => {
                Arc::new(Node::valid_tree(IncomingPack::read(self, object)?))
            }
            Parsed::Dropped | Parsed::Pending => {
                let data = IncomingPack::read(self, object)?;
                let node = Node::parse(object.kind, &data, |_| data.clone());
                Arc::new(node.map_err(|violation| ReceivePlanError::violation(*oid, violation))?)
            }
        };
        Ok(Some(ReceivedObject(node)))
    }

    fn read(&self, oid: &ObjectId) -> Result<Option<BaseObject>> {
        Ok(self.read_object(oid)?)
    }

    fn difference(
        &self,
        old: &ObjectId,
        new: &ObjectId,
    ) -> Option<(ReceivedObject, ReceivedObject)> {
        let (old, new) = IncomingPack::difference(self, old, new)?;
        Some((ReceivedObject(Arc::new(old)), ReceivedObject(Arc::new(new))))
    }
}

/// Parse a committed object after checking that its bytes have the identity asked for.
pub(super) fn parse(oid: ObjectId, object: &BaseObject) -> Result<Node> {
    if crate::incoming_pack::object_id(object.kind, &object.data) != oid {
        return Err(ReceivePlanError::Invalid {
            oid,
            reason: "object identity mismatch",
        });
    }
    Node::parse(object.kind, &object.data, Bytes::copy_from_slice)
        .map_err(|violation| ReceivePlanError::violation(oid, violation))
}

/// Structure of a fetched pack's objects, parsed once with the receive rules.
///
/// [`Self::add`] must receive the exact bytes each identity was computed from,
/// as [`crate::pack_stream::PackResolver`] supplies them. Bytes are not retained;
/// commits keep no message, so commit observers cannot run over these objects.
pub struct VerifiedObjects {
    objects: HashMap<ObjectId, Verified>,
    steps: usize,
    max_steps: usize,
}

struct Verified {
    node: Arc<Node>,
    size: usize,
}

impl VerifiedObjects {
    /// Retain at most `max_steps` objects and links.
    #[must_use]
    pub fn new(max_steps: usize) -> Self {
        Self {
            objects: HashMap::new(),
            steps: 0,
            max_steps,
        }
    }

    /// Check one object's syntax and retain its links, tree entries, and pointer.
    pub fn add(&mut self, oid: ObjectId, kind: Kind, data: &[u8]) -> Result<()> {
        if self.objects.contains_key(&oid) {
            return Ok(());
        }
        let node = Node::parse(kind, data, Bytes::copy_from_slice)
            .map_err(|violation| ReceivePlanError::violation(oid, violation))?;
        self.steps = self
            .steps
            .checked_add(1 + node.link_count())
            .filter(|steps| *steps <= self.max_steps)
            .ok_or(ReceivePlanError::Limit("graph steps"))?;
        self.objects.insert(
            oid,
            Verified {
                node: Arc::new(node),
                size: data.len(),
            },
        );
        Ok(())
    }

    /// Number of distinct objects.
    #[must_use]
    pub fn len(&self) -> usize {
        self.objects.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }
}

impl From<&Verified> for ReceivedEntry {
    fn from(verified: &Verified) -> Self {
        Self {
            kind: verified.node.kind,
            size: verified.size,
            base: false,
        }
    }
}

impl Received for VerifiedObjects {
    fn objects(&self) -> impl Iterator<Item = (ObjectId, ReceivedEntry)> + '_ {
        self.objects
            .iter()
            .map(|(oid, verified)| (*oid, verified.into()))
    }

    fn get(&self, oid: &ObjectId) -> Option<ReceivedEntry> {
        self.objects.get(oid).map(ReceivedEntry::from)
    }

    fn check(&self, oid: &ObjectId) -> Result<PointerKind> {
        self.objects
            .get(oid)
            .map(|verified| verified.node.pointer.clone())
            .ok_or(ReceivePlanError::Missing { oid: *oid })
    }

    fn load(&self, oid: &ObjectId) -> Result<Option<ReceivedObject>> {
        Ok(self
            .objects
            .get(oid)
            .map(|verified| ReceivedObject(Arc::clone(&verified.node))))
    }

    fn read(&self, _oid: &ObjectId) -> Result<Option<BaseObject>> {
        Ok(None)
    }
}
