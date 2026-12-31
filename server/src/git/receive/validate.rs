use crab_git::{
    incoming_pack::ReceiveLimits,
    receive_plan::{GraphLimits, RefPolicy},
};

const MAX_GRAPH_STEPS: usize = 100_000_000;
const MAX_GRAPH_READ_BYTES: u64 = 64 * 1024 * 1024 * 1024;
const MAX_INCOMING_OBJECTS: u32 = 5_000_000;
const MAX_OBJECT_BYTES: usize = 128 * 1024 * 1024;
const MAX_INFLATED_BYTES: u64 = 64 * 1024 * 1024 * 1024;

pub(super) fn options(
    layout: crab_storage::StoreLayout<crab_storage::Store>,
    default_branch: Option<String>,
    max_ref_updates: usize,
    rewritable_refs: std::collections::BTreeSet<String>,
    inspect_visible_tip: Option<gix_hash::ObjectId>,
    linear_refs: std::collections::BTreeSet<String>,
) -> crab_remote::prepare::Options<impl Fn(&str) -> RefPolicy + Send + 'static> {
    crab_remote::prepare::Options {
        inspect_visible_tip,
        subtree: None,
        watched_directory: None,
        retained_tips: Default::default(),
        borrow_closures: false,
        history: None,
        layout,
        graph: GraphLimits {
            max_ref_updates,
            max_graph_steps: MAX_GRAPH_STEPS,
            max_object_bytes: MAX_OBJECT_BYTES,
            // A full-history create visits each unique object. This is a
            // streaming work budget; object data is not retained together.
            max_read_bytes: MAX_GRAPH_READ_BYTES,
        },
        pack: ReceiveLimits {
            max_pack_bytes: super::MAX_BODY,
            max_objects: MAX_INCOMING_OBJECTS,
            max_object_bytes: MAX_OBJECT_BYTES,
            max_inflated_bytes: MAX_INFLATED_BYTES,
            max_delta_depth: 128,
        },
        policy: move |name: &str| RefPolicy {
            allow_delete: default_branch.as_deref() != Some(name),
            allow_non_fast_forward: rewritable_refs.contains(name),
            inspect_linear_history: linear_refs.contains(name),
        },
    }
}

pub(super) fn map_error(error: crab_remote::prepare::Error) -> super::ReceiveError {
    use super::ReceiveError;
    use crab_remote::prepare::Error;
    match error {
        Error::Cancelled => ReceiveError::Cancelled,
        Error::Request(reason) => ReceiveError::Request(reason),
        Error::Content(_) => ReceiveError::Request("Prepared content rejected"),
        Error::ContentFormat(_) => ReceiveError::Request("Prepared content is corrupt"),
        Error::Pack(error) => ReceiveError::Pack(error),
        Error::Graph(error) => ReceiveError::Graph(error),
        Error::Prepare(error) => ReceiveError::Prepare(error),
        Error::Io(error) => ReceiveError::Io(error),
        Error::Serialization(error) => ReceiveError::Io(std::io::Error::other(error)),
        Error::Staging(error) => ReceiveError::Io(std::io::Error::other(error)),
        Error::Dependency(error) => ReceiveError::Dependency(error),
        Error::CapsuleRead(error) => ReceiveError::Read(error),
        Error::Write(error) => ReceiveError::Write(error),
        Error::Storage(error) => ReceiveError::Storage(error),
        Error::Metadata(error) => ReceiveError::Metadata(error),
        Error::Worker(error) => ReceiveError::Worker(error),
        Error::Remote(error) => ReceiveError::Remote(error),
        Error::Close { operation, close } => ReceiveError::Close {
            operation: Box::new(map_error(*operation)),
            close,
        },
    }
}
