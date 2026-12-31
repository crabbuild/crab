// Adapter for Cellule's tools/perf native hosts, built only for this experiment.
#[path = "authority.rs"]
mod authority;
#[path = "fixture.rs"]
mod fixture;
#[path = "git.rs"]
mod git;
pub use fixture::{class, entities, family, graph, identity, SCRIPT, VERSION};

use cellule::engine_api::{HttpResponse, RpcData};
use cellule::sdk::{consensus::RaftClass, *};
use futures_util::TryStreamExt;
use serde_json::{json, Value};
use std::{io::Error, sync::Arc};

struct Repository {
    activation: String,
}

impl Repository {
    fn activate() -> Arc<Self> {
        Arc::new(Self {
            activation: format!("{:032x}", rand::random::<u128>()),
        })
    }
}

impl Cell for Repository {
    fn invoke(self: Arc<Self>, context: Context, invocation: Invocation) -> HandlerFuture<Output> {
        Box::pin(async move {
            if let Invocation::Fetch(request) = invocation {
                return git::fetch(context, request, &self.activation).await;
            }
            let Invocation::CellRpc {
                method,
                args: RpcData::Json(raw),
            } = invocation
            else {
                return Err(Error::other("expected JSON cell RPC").into());
            };
            let args: Value = serde_json::from_str(&raw)?;
            let storage = context.storage()?;
            let result = match method.as_str() {
                "Read" => {
                    let key = args["key"]
                        .as_str()
                        .ok_or_else(|| Error::other("missing key"))?;
                    storage.get_json(key)?.unwrap_or(Value::Null)
                }
                "Append" => {
                    let group = args
                        .as_array()
                        .filter(|g| (1..=32).contains(&g.len()))
                        .ok_or_else(|| Error::other("invalid group"))?;
                    storage.transaction_sync(|tx| {
                        let mut outcomes = Vec::with_capacity(group.len());
                        for update in group {
                            let key = update["key"]
                                .as_str()
                                .filter(|key| key.starts_with("refs/heads/"))
                                .ok_or_else(|| Error::other("invalid branch"))?;
                            let id = update["id"]
                                .as_str()
                                .ok_or_else(|| Error::other("missing operation id"))?;
                            if !update["new"].is_string() || update.get("old").is_none() {
                                return Err(Error::other("invalid ref update").into());
                            }
                            let receipt = format!("log/{id}");
                            // A retry after a later update must never rewind the branch.
                            let outcome = if let Some(saved) = tx.get_json(&receipt)? {
                                if saved == *update {
                                    "replay"
                                } else {
                                    "collision"
                                }
                            } else if tx.get_json(key)?.unwrap_or(Value::Null) != update["old"] {
                                "stale"
                            } else {
                                tx.put_json(&receipt, update)?;
                                tx.put_json(key, &update["new"])?;
                                "applied"
                            };
                            outcomes.push(json!(outcome));
                        }
                        Ok(Value::Array(outcomes))
                    })?
                }
                _ => return Err(Error::other("unknown method").into()),
            };
            Ok(Output::Rpc(RpcData::Json(result.to_string())))
        })
    }
}

fn handle(context: Context, invocation: Invocation, token: String) -> HandlerFuture<Output> {
    Box::pin(async move {
        let Invocation::Fetch(mut request) = invocation else {
            return Err(Error::other("expected HTTP").into());
        };
        if !request
            .headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("authorization") && v == &token)
        {
            return Err(Error::other("unauthorized").into());
        }
        let raw = context
            .take_body(request.body)?
            .try_concat()
            .await
            .map_err(Error::other)?;
        let body = match request.url.rsplit('/').next() {
            Some("git") => {
                request.headers.clear();
                request.body = cellule::engine_api::RequestBody::Bytes(raw.into());
                let repo = context.exported_namespace(class("cell"))?.get_by_name("c0");
                return Ok(Output::Http(repo.fetch(&context, request).await?));
            }
            Some("ready") => json!({"entities":1}).to_string(),
            Some(operation @ ("write" | "read")) => {
                let method = if operation == "write" {
                    "Append"
                } else {
                    "Read"
                };
                let repo = context.exported_namespace(class("cell"))?.get_by_name("c0");
                let RpcData::Json(reply) = repo
                    .rpc(
                        &context,
                        method,
                        RpcData::Json(String::from_utf8(raw.to_vec())?),
                    )
                    .await?
                else {
                    return Err(Error::other("expected JSON reply").into());
                };
                reply
            }
            _ => return Err(Error::other("unknown operation").into()),
        };
        Ok(Output::Http(HttpResponse {
            status: 200,
            headers: vec![],
            body: body.into_bytes(),
            stream: None,
            websocket: None,
            write_position: None,
            observed_position: None,
        }))
    })
}

pub fn application(raft: bool) -> super::Result<Arc<dyn Application>> {
    let token = format!("Bearer {}", std::env::var("CELLULE_PERF_TOKEN")?);
    let registry = Registry::new(move |ctx, invocation| handle(ctx, invocation, token.clone()));
    let name = class("cell");
    let registry = if raft {
        let schema = RaftClass::new(name, 1, [111; 32])?
            .initializer([102; 32], |_, _| Ok(()))?
            .durable_callbacks()?
            .cell_fetch([113; 32])?
            .cell_rpc("Append", [105; 32])?
            .cell_rpc("Read", [104; 32])?;
        registry.raft_cell(schema, |_, _| Ok(Repository::activate()))?
    } else {
        registry.cell(name, |_, _| Ok(Repository::activate()))?
    };
    registry.validate_configuration(&fixture::options()?)?;
    Ok(Arc::new(registry))
}
