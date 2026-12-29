//! Finds out what the decoded objects are, for a large pack with a second thread.

use std::{
    mem,
    sync::mpsc,
    thread::{self, Scope},
};

use super::{changes::Changes, resolve::Place, *};

/// The second thread gets objects in messages of about this size.
const MESSAGE: usize = if cfg!(test) { 2 << 10 } else { 256 << 10 };

/// Memory for objects that wait for the second thread. The one that decodes checks
/// what goes beyond it, so neither of the two ever waits for the other.
const MAX_SENT: usize = if cfg!(test) { 16 << 10 } else { 4 << 20 };

/// Changes of one directory that take more room than this are not worth keeping.
const LARGEST_CHANGES: usize = 16 << 10;

/// A decoded object.
pub(super) struct Unchecked {
    pub(super) place: Place,
    pub(super) data: Bytes,
    /// The tree that this one builds on, if its changes are of use.
    pub(super) base: Option<Bytes>,
}

/// What the bytes of an object tell.
pub(super) struct Checked {
    pub(super) place: Place,
    pub(super) oid: ObjectId,
    /// Missing if the object is against a rule.
    pub(super) node: Option<Node>,
    /// Wrong if the base is no valid tree, but validation then refuses the pack.
    pub(super) changes: Option<Changes>,
}

impl Unchecked {
    /// The memory that this object takes, which also tells how long its check takes.
    fn cost(&self) -> usize {
        size_of::<Self>() + self.data.len() + self.base.as_ref().map_or(0, Bytes::len)
    }

    fn check(self) -> Checked {
        let Self { place, data, base } = self;
        let node = Node::parse(place.kind, &data, |_| data.clone()).ok();
        let base = base.filter(|_| node.is_some());
        Checked {
            place,
            oid: object_id(place.kind, &data),
            node,
            changes: base.and_then(|base| Changes::between(&base, &data, LARGEST_CHANGES)),
        }
    }
}

/// Checks every object at once, or shares the work with a second thread.
#[derive(Default)]
pub(super) struct Checks(Option<Shared>);

struct Shared {
    objects: mpsc::Sender<(usize, Vec<Unchecked>)>,
    results: mpsc::Receiver<(usize, Vec<Checked>)>,
    /// The next message, and its cost.
    next: Vec<Unchecked>,
    cost: usize,
    /// The cost of all messages without a result.
    sent: usize,
}

impl Checks {
    /// Starts the second thread, which ends once the returned value is gone.
    pub(super) fn shared<'scope>(scope: &'scope Scope<'scope, '_>) -> io::Result<Self> {
        let (objects, inbox) = mpsc::channel::<(usize, Vec<Unchecked>)>();
        let (outbox, results) = mpsc::channel();
        thread::Builder::new().spawn_scoped(scope, move || {
            for (cost, message) in inbox {
                let checked = message.into_iter().map(Unchecked::check).collect();
                if outbox.send((cost, checked)).is_err() {
                    break;
                }
            }
        })?;
        Ok(Self(Some(Shared {
            objects,
            results,
            next: Vec::new(),
            cost: 0,
            sent: 0,
        })))
    }

    /// Takes a decoded object. Returns the objects whose check is done, in any order.
    pub(super) fn add(&mut self, object: Unchecked) -> Vec<Checked> {
        let Some(shared) = &mut self.0 else {
            return vec![object.check()];
        };
        shared.cost += object.cost();
        shared.next.push(object);
        if shared.cost < MESSAGE {
            return Vec::new();
        }
        let mut checked = Vec::new();
        for (cost, results) in shared.results.try_iter() {
            shared.sent -= cost;
            checked.extend(results);
        }
        let cost = mem::take(&mut shared.cost);
        let mut message = mem::take(&mut shared.next);
        if shared.sent + cost <= MAX_SENT {
            // Sending fails only after a panic, which the scope passes on.
            message = match shared.objects.send((cost, message)) {
                Ok(()) => Vec::new(),
                Err(mpsc::SendError((_, message))) => message,
            };
            shared.sent += cost;
        }
        checked.extend(message.into_iter().map(Unchecked::check));
        checked
    }

    /// Returns all other objects.
    pub(super) fn finish(self) -> Vec<Checked> {
        let Some(Shared {
            objects,
            results,
            next,
            ..
        }) = self.0
        else {
            return Vec::new();
        };
        drop(objects);
        let mut checked = next.into_iter().map(Unchecked::check).collect::<Vec<_>>();
        checked.extend(results.into_iter().flat_map(|(_, results)| results));
        checked
    }
}
