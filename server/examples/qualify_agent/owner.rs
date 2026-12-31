//! The probe uses a separate native process so the harness can kill the
//! Cell owner independently of the Rust supervisor and Pi.
use cellule::{
    engine_api::{Compat, WorkerConfigOptions},
    fleet::LoadedDeployment,
    sdk::{
        Cell, Context, DeploymentGraph, HandlerFuture, Host, Invocation, Output, Registry,
        http::Response,
    },
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{io, sync::Arc};

const SCRIPT: &str = "crab-agent-probe";
const CLASS: &str = "ProbeSession";

#[derive(Serialize, Deserialize)]
pub struct Receipt {
    pub digest: String,
    pub result: Value,
}

#[derive(Serialize, Deserialize)]
pub struct Journal {
    pub receipts: Vec<Receipt>,
    pub pending: Option<String>,
    pub version: u32,
    pub text: String,
}

impl Default for Journal {
    fn default() -> Self {
        Self {
            receipts: vec![],
            pending: None,
            version: 0,
            text: "red".into(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Command {
    Reserve,
    Decision { response: Value },
    Tool { call: Value },
    Finish { answer: Value },
}

#[derive(Serialize, Deserialize)]
pub struct Request {
    pub position: usize,
    pub digest: String,
    pub command: Command,
}

impl Journal {
    // Only one synthetic file exists. The probe deliberately keeps its
    // version and the corresponding tool receipt in one Cell transaction.
    fn apply(&mut self, request: Request) -> Option<()> {
        let Request {
            position,
            digest,
            command,
        } = request;
        if position != self.receipts.len() {
            return None;
        }
        let result = match (position, command) {
            (0 | 2 | 4, Command::Reserve) if self.pending.is_none() => {
                self.pending = Some(digest);
                return Some(());
            }
            (0 | 2 | 4, Command::Decision { response })
                if self.pending.as_ref() == Some(&digest) =>
            {
                self.pending = None;
                response
            }
            (1 | 3, Command::Tool { call }) => {
                let mut expected = self.receipts.last()?.result["content"][0].clone();
                if expected.as_object_mut()?.remove("type")? != "toolCall" || expected != call {
                    return None;
                }
                let args = &call["arguments"];
                if args["path"] != "hello.txt" {
                    return None;
                }
                match position {
                    1 if call["name"] == "read" && args.as_object()?.len() == 1 => {}
                    3 if call["name"] == "edit"
                        && args.as_object()?.len() == 3
                        && args["version"] == self.version
                        && self.version == 0
                        && call["id"] != self.receipts.first()?.result["content"][0]["id"] =>
                    {
                        let replacement = args["text"].as_str()?;
                        if replacement.len() > 128 {
                            return None;
                        }
                        self.text = replacement.to_owned();
                        self.version += 1;
                    }
                    _ => return None,
                }
                json!({"text":self.text, "version":self.version})
            }
            (5, Command::Finish { answer })
                if self.version == 1
                    && answer == self.receipts.last()?.result["content"]
                    && answer[0]["type"] == "text" =>
            {
                answer
            }
            _ => return None,
        };
        self.receipts.push(Receipt { digest, result });
        Some(())
    }
}

struct Session;

impl Cell for Session {
    fn invoke(self: Arc<Self>, context: Context, event: Invocation) -> HandlerFuture<Output> {
        Box::pin(async move {
            let Invocation::Fetch(request) = event else {
                return Ok(Output::Done);
            };
            let storage = context.storage()?;
            let update = match request.method.as_str() {
                "GET" => None,
                "POST" => {
                    let mut stream = context.take_body(request.body)?;
                    let mut bytes = Vec::new();
                    while let Some(chunk) = stream.next().await {
                        let chunk = chunk.map_err(io::Error::other)?;
                        if bytes.len() + chunk.len() > 64 * 1024 {
                            return Err(io::Error::other("oversize probe command").into());
                        }
                        bytes.extend_from_slice(&chunk);
                    }
                    Some(serde_json::from_slice::<Request>(&bytes)?)
                }
                _ => {
                    return Ok(Output::Http(
                        Response::new(405, "", vec![]).into_http(&context)?,
                    ));
                }
            };
            let (status, body) = storage.transaction_sync(|tx| {
                let mut journal: Journal = match tx.get_json("journal")? {
                    Some(value) => serde_json::from_value(value)?,
                    None => Journal::default(),
                };
                if let Some(update) = update {
                    if journal.apply(update).is_none() {
                        return Ok((409, String::new()));
                    }
                    tx.put_json("journal", &serde_json::to_value(&journal)?)?;
                }
                Ok((200, serde_json::to_string(&journal)?))
            })?;
            // Cellar gates this HTTP reply on the bucket durability proof.
            Ok(Output::Http(
                Response::new(status, body, vec![]).into_http(&context)?,
            ))
        })
    }
}

pub fn run() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let graph = DeploymentGraph::single(LoadedDeployment {
        script_name: SCRIPT.into(),
        version: "v1".into(),
        prefix: format!("{SCRIPT}/v1"),
        options: WorkerConfigOptions {
            script_name: SCRIPT.into(),
            do_classes: vec![CLASS.to_owned()],
            bindings: vec![("SESSIONS".into(), CLASS.into())],
            stream_bindings: vec![],
            src: String::new(),
            sql_bindings: vec![],
            kv_bindings: vec![],
            blob_bindings: vec![],
            queue_bindings: vec![],
            queue_consumers: vec![],
            workflow_bindings: vec![],
            vars: vec![],
            node: String::new(),
            modules: vec![],
            compat: Compat::default(),
        },
        event_streams: vec![],
        native: None,
        asset_binding: None,
        loader_bindings: vec![],
        assets: None,
        services: vec![],
        crons: vec![],
        cron_revision: None,
        containers: vec![],
        fence_image: None,
        container_images: vec![],
    });
    Host::local(graph)
        .register(SCRIPT, "v1", || {
            let app = Registry::new(|context, event| {
                Box::pin(async move {
                    let Invocation::Fetch(request) = event else {
                        return Ok(Output::Done);
                    };
                    let url = url::Url::parse(&request.url)?;
                    let name = url.path().trim_start_matches('/');
                    uuid::Uuid::parse_str(name)?;
                    let session = context.namespace("SESSIONS")?.get_by_name(name);
                    Ok(Output::Http(session.fetch(&context, request).await?))
                })
            })
            .cell(CLASS, |_, _| Ok(Arc::new(Session)))?;
            Ok(Arc::new(app))
        })?
        .run()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_tool_call_cannot_be_replaced_or_repeated() {
        let mut journal = Journal::default();
        for (step, name, args) in [
            (0, "read", json!({"path":"hello.txt"})),
            (
                2,
                "edit",
                json!({"path":"hello.txt","version":0,"text":"blue"}),
            ),
        ] {
            let command = |position, command| Request {
                position,
                digest: "d".into(),
                command,
            };
            let response =
                json!({"content":[{"type":"toolCall","name":name,"id":name,"arguments":args}]});
            journal.apply(command(step, Command::Reserve)).unwrap();
            journal
                .apply(command(step, Command::Decision { response }))
                .unwrap();
            let tool = |args: Value| {
                command(
                    step + 1,
                    Command::Tool {
                        call: json!({"name":name,"id":name,"arguments":args}),
                    },
                )
            };
            assert!(journal.apply(tool(json!({}))).is_none());
            if step == 2 {
                journal.version = 1;
                assert!(journal.apply(tool(args.clone())).is_none());
                assert_eq!(journal.text, "red");
                journal.version = 0;
            }
            journal.apply(tool(args.clone())).unwrap();
            assert!(journal.apply(tool(args)).is_none());
        }
        assert_eq!((journal.version, journal.text.as_str()), (1, "blue"));
    }
}
