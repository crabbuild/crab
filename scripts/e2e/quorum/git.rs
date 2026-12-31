// Qualify a bounded, single-repository push through the same buffered fetch
// boundary as Crab. The test stores a small Git pack with its ref transaction.
use super::super::Result;
use super::authority::Authority;
use cellule::sdk::{Context, Output, Request, Storage};
use futures_util::TryStreamExt;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Error;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    Initialize,
    Open,
    Load {
        sequence: u64,
    },
    Append {
        epoch: u64,
        authority: Authority,
        push: Push,
    },
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Push {
    sequence: u64,
    edits: BTreeMap<String, Edit>,
    pack: String,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    old: Option<String>,
    new: String,
}

fn append(
    tx: &Storage,
    activation: &str,
    epoch: u64,
    authority: Authority,
    push: Push,
) -> Result<Value> {
    let key = format!("git/receipt/{}", push.sequence);
    let receipt = serde_json::to_value(&push)?;
    // A committed reply can be recovered even if the old leader and grant
    // have gone away. Only an identical request may reuse that receipt.
    if let Some(saved) = tx.get_json(&key)? {
        return Ok(if saved == receipt {
            json!("replay")
        } else {
            json!("collision")
        });
    }
    let owner = tx
        .get_json("git/owner")?
        .ok_or_else(|| Error::other("missing owner"))?;
    if owner["activation"] != activation || owner["epoch"].as_u64() != Some(epoch) {
        return Ok(json!("stale_owner"));
    }
    if !authority.can_append() {
        return Ok(json!("expired"));
    }
    let last = tx
        .get_json("git/last")?
        .ok_or_else(|| Error::other("repository not initialized"))?;
    if last.as_u64().and_then(|n| n.checked_add(1)) != Some(push.sequence)
        || push.edits.is_empty()
        || push.pack.is_empty()
    {
        return Ok(json!("invalid_push"));
    }
    for (name, edit) in &push.edits {
        if !(name.starts_with("refs/heads/") || name.starts_with("refs/tags/"))
            || edit.new.len() != 40
            || !edit.new.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Ok(json!("invalid_ref"));
        }
        if tx.get_json(name)? != edit.old.as_ref().map(|s| json!(s)) {
            return Ok(json!("stale_ref"));
        }
    }
    for (name, edit) in push.edits {
        tx.put_json(&name, &json!(edit.new))?;
    }
    tx.put_json(&key, &receipt)?;
    tx.put_json("git/last", &json!(push.sequence))?;
    if !authority.is_current() {
        return Err(Error::other("grant expired during append").into());
    }
    Ok(json!("applied"))
}

pub(super) async fn fetch(ctx: Context, request: Request, activation: &str) -> Result<Output> {
    let bytes = ctx
        .take_body(request.body)?
        .try_concat()
        .await
        .map_err(Error::other)?;
    let op: Operation = serde_json::from_slice(&bytes)?;
    let identity = ctx
        .identity()
        .ok_or_else(|| Error::other("missing cell identity"))?;
    ctx.invocation_authority()?;
    let storage = ctx.storage()?;
    let reply = storage.transaction_sync(|tx| {
        match op {
            Operation::Initialize => {
                let (rest, _, _) = tx.sql_ingest(include_str!("schema.sql"))?;
                if !rest.trim().is_empty() {
                    return Err(Error::other("incomplete repository schema").into());
                }
                let insert = "INSERT INTO repository_identity(singleton, repository_uuid) VALUES (1, zeroblob(16))";
                Storage::sql(tx, insert, &[])?;
                tx.put_json("git/last", &json!(0))?;
                Ok(json!("initialized"))
            }
            Operation::Open => {
                let last = tx.get_json("git/last")?.ok_or_else(|| Error::other("repository not initialized"))?;
                // A Raft route can survive a leader change. Crab retires older
                // Git sessions by ordering epochs, so allocate one per activation.
                let mut owner = tx.get_json("git/owner")?.unwrap_or(json!({"epoch":0}));
                if owner["activation"] != activation {
                    let epoch = owner["epoch"].as_u64().and_then(|n| n.checked_add(1))
                        .ok_or_else(|| Error::other("invalid owner generation"))?;
                    owner = json!({"activation":activation,"epoch":epoch});
                    tx.put_json("git/owner", &owner)?;
                }
                Ok(json!({
                    "route":identity.epoch, "epoch":owner["epoch"],
                    "authority":Authority::begin(), "last":last,
                }))
            }
            Operation::Load { sequence } => {
                Ok(tx.get_json(&format!("git/receipt/{sequence}"))?.unwrap_or(Value::Null))
            }
            Operation::Append { epoch, authority, push } => {
                append(tx, activation, epoch, authority, push)
            }
        }
    })?;
    Ok(Output::Http(
        cellule::sdk::http::Response::new(200, serde_json::to_vec(&reply)?, vec![])
            .into_http(&ctx)?,
    ))
}
