//! Cellar child lifecycle shared by the ActionRun alarm and live host probe.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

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

pub(super) fn command(step: Value, runner: Value, until: i64) -> Value {
    let input = json!({"step": step, "runner":runner, "until":until});
    json!([
        "/usr/bin/env",
        "-i",
        "PATH=/usr/bin:/bin",
        "HOME=/tmp/job",
        "TMPDIR=/tmp/job",
        "/probe/runtime/bin/node",
        "-e",
        include_str!("shell.cjs"),
        input.to_string()
    ])
}

// Never start a second generation after an ambiguous reply. If an
// allocation already exists the caller must reconcile its catalog state.
pub(super) fn open(context: &Context, name: &str) -> HandlerFuture<SandboxAllocation> {
    let context = context.clone();
    let name = name.to_owned();
    Box::pin(async move {
        let catalog = SandboxCatalog::open(&context)?;
        if let Some(current) = catalog.get(&context, &name)? {
            return Ok(current);
        }
        catalog
            .start_child(
                &context,
                &name,
                super::sandbox::BINDING,
                json!({"options":{"enable_internet":false}}),
            )
            .await
    })
}

// One managed execution per generation. A persisted intent without an
// observed launch remains uncertain until lease recovery retires the child.
pub(super) fn advance(
    context: &Context,
    child: SandboxAllocation,
    manifest: &str,
    cmd: Value,
) -> HandlerFuture<Option<Value>> {
    let ctx = context.clone();
    let input = execution(manifest);
    Box::pin(async move {
        let storage = ctx.storage()?;
        let catalog = SandboxCatalog::open(&ctx)?;
        let key = format!("actions/v1/command/{}", child.execution_scope);
        let Some(mut saved) = storage.get_json(&key)? else {
            storage.put_json(&key, &json!({"input":input,"cursor":0,"data":""}))?;
            storage.sync().await?;
            let mut request = input;
            request["cmd"] = cmd;
            catalog
                .execute_child(&ctx, &child, "container.execution.submit", request)
                .await?;
            return Ok(None);
        };
        if saved["input"] != input {
            return Err(std::io::Error::other("Actions execution identity changed").into());
        }
        let status = catalog
            .execute_child(&ctx, &child, "container.execution.observe", input.clone())
            .await?;
        if status["state"] != "terminated"
            || status["exit_code"] != 0
            || status["cancel_requested"] != false
        {
            return Ok(None);
        }
        let invalid = || std::io::Error::other("Invalid Actions observation");
        let mut data = STANDARD.decode(saved["data"].as_str().ok_or_else(invalid)?)?;
        let position = status["position"]
            .as_u64()
            .filter(|v| (1..=8).contains(v))
            .ok_or_else(invalid)?;
        let cursor = status["cursor"]
            .as_u64()
            .filter(|v| *v <= position)
            .ok_or_else(invalid)?;
        if cursor == position && saved["cursor"] == cursor {
            return Ok(Some(serde_json::from_slice(&data)?));
        }
        let sequence = cursor + 1;
        if saved["cursor"] == cursor {
            let mut request = input.clone();
            request["cursor"] = json!(cursor);
            let frame = catalog
                .execute_child(&ctx, &child, "container.execution.read", request)
                .await?;
            let bytes = STANDARD.decode(frame["data"].as_str().ok_or_else(invalid)?)?;
            let digest = format!("{:x}", Sha256::digest(&bytes));
            if frame["channel"] != "stdout"
                || frame["sequence"] != sequence
                || frame["chunk_digest"] != digest
                || data.len() + bytes.len() > 2048
            {
                return Err(invalid().into());
            }
            data.extend(bytes);
            saved["data"] = json!(STANDARD.encode(&data));
            saved["cursor"] = json!(sequence);
            saved["chunk_digest"] = json!(digest);
            // A lost acknowledgement must replay the same durable receipt.
            storage.put_json(&key, &saved)?;
            storage.sync().await?;
        }
        if saved["cursor"] != sequence || sequence > position {
            return Err(invalid().into());
        }
        let mut ack = input;
        ack["sequence"] = json!(sequence);
        ack["chunk_digest"] = saved["chunk_digest"].clone();
        ack["commit_digest"] = json!(format!("{:x}", Sha256::digest(serde_json::to_vec(&saved)?)));
        let receipt = catalog
            .execute_child(&ctx, &child, "container.execution.ack", ack)
            .await?;
        if receipt["sequence"] != sequence {
            return Err(invalid().into());
        }
        Ok(None)
    })
}
