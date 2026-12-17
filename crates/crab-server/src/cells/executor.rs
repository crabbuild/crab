//! Cellar child retirement shared by the ActionRun alarm and live host probe.
use cellar::sdk::{
    Context, HandlerFuture,
    containers::{SandboxAllocation, SandboxAllocationState, SandboxCatalog},
};

// Both the parent and the ledger compare all immutable Cellar fields.
// A name can be reused after deletion and never identifies a generation alone.
pub(super) fn same_child(mut original: SandboxAllocation, current: &SandboxAllocation) -> bool {
    if current.revision < original.revision
        || (current.revision == original.revision && current.state != original.state)
    {
        return false;
    }
    original.revision = current.revision;
    original.state = current.state;
    original == *current
}

// Cellar permits one execution per child generation. Cancellation uses
// the same identity even when the submit reply never reached the parent.
pub(super) fn execution(manifest: &str) -> serde_json::Value {
    serde_json::json!({"execution_id":"job","manifest_digest":manifest})
}

pub(super) fn retire(
    context: &Context,
    original: SandboxAllocation,
    manifest: &str,
) -> HandlerFuture<Option<SandboxAllocation>> {
    let context = context.clone();
    let input = execution(manifest);
    Box::pin(async move {
        let catalog = SandboxCatalog::open(&context)?;
        let Some(child) = catalog
            .get(&context, &original.name)?
            .filter(|current| same_child(original.clone(), current))
        else {
            return Ok(None);
        };
        if child.state == SandboxAllocationState::Ready {
            // Cellar persists cancellation before signalling, fencing a late
            // submit. Even a lost cancel reply must not prevent destruction.
            let _ = catalog
                .execute_child(&context, &child, "container.execution.cancel", input)
                .await;
        }
        // A lost destroy reply can leave the target already deleted. Only
        // the exact catalog tombstone allows the parent to return its slot.
        let deleted = if child.state == SandboxAllocationState::Deleted {
            child
        } else {
            catalog.destroy_child(&context, &child).await?
        };
        Ok(
            (deleted.state == SandboxAllocationState::Deleted && same_child(original, &deleted))
                .then_some(deleted),
        )
    })
}
