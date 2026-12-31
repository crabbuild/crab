//! Native provider wire formats. Pi and the journal use the same single decision per step.
use super::gateway::{answer, call_part};
use crate::cells::agents::{CodexContinuation, Part};
use serde_json::{Value, json};

type Decision = (Part, u32, u32, Option<CodexContinuation>);

pub(super) fn codex_request(
    model: &str,
    messages: &[Value],
    schemas: &[Value],
    output: u32,
    continuations: &[CodexContinuation],
) -> Option<Value> {
    let (system, history) = messages.split_first()?;
    let mut input = Vec::new();
    let mut saved = continuations.iter();
    for message in history {
        if let Some(call) = message["tool_calls"].get(0) {
            // Pair encrypted reasoning with its original function item. Never
            // use a remote conversation ID to recover history outside Crab.
            let state = saved.next()?;
            if let Some((id, encrypted)) = &state.reasoning {
                input.push(
                    json!({"type":"reasoning","id":id,"summary":[],"encrypted_content":encrypted}),
                );
            }
            input.push(
                json!({"type":"function_call","id":state.item_id,"call_id":call["id"],
                "name":call["function"]["name"],"arguments":call["function"]["arguments"]}),
            );
        } else if message["role"] == "tool" {
            input.push(
                json!({"type":"function_call_output","call_id":message["tool_call_id"],
                "output":message["content"]}),
            );
        } else {
            input.push(message.clone());
        }
    }
    if saved.next().is_some() {
        return None;
    }
    let tools: Vec<_> = schemas
        .iter()
        .map(|schema| {
            // Optional tool arguments must remain optional in Responses.
            json!({"type":"function","name":schema["name"],"description":schema["description"],
            "parameters":schema["parameters"],"strict":false})
        })
        .collect();
    Some(
        json!({"model":model,"instructions":system["content"],"input":input,"tools":tools,
        "store":false,"parallel_tool_calls":false,"max_output_tokens":output,
        "reasoning":{"effort":"low"},"include":["reasoning.encrypted_content"]}),
    )
}

pub(super) fn claude_request(
    model: &str,
    messages: &[Value],
    schemas: &[Value],
    output: u32,
) -> Option<Value> {
    let (system, history) = messages.split_first()?;
    let mut input = Vec::new();
    for message in history {
        if let Some(call) = message["tool_calls"].get(0) {
            let arguments: Value =
                serde_json::from_str(call["function"]["arguments"].as_str()?).ok()?;
            input.push(
                json!({"role":"assistant","content":[{"type":"tool_use","id":call["id"],
                "name":call["function"]["name"],"input":arguments}]}),
            );
        } else if message["role"] == "tool" {
            input.push(json!({"role":"user","content":[{"type":"tool_result",
                "tool_use_id":message["tool_call_id"],"content":message["content"]}]}));
        } else {
            input.push(message.clone());
        }
    }
    let tools: Vec<_> = schemas.iter().map(|schema| {
        json!({"name":schema["name"],"description":schema["description"],"input_schema":schema["parameters"]})
    }).collect();
    Some(
        json!({"model":model,"system":system["content"],"messages":input,"tools":tools,
        "tool_choice":{"type":"auto","disable_parallel_tool_use":true},"max_tokens":output}),
    )
}

fn tokens(value: &Value) -> Option<u32> {
    u32::try_from(value.as_u64()?).ok()
}

fn item_id(item: &Value, prefix: &str) -> Option<String> {
    let id = item["id"].as_str()?;
    (id.starts_with(prefix) && id.len() <= 128 && !id.chars().any(char::is_control))
        .then(|| id.to_owned())
}

pub(super) fn codex_response(body: &Value) -> Option<Decision> {
    if body["status"] != "completed" || !body["error"].is_null() {
        return None;
    }
    let (reasoning, item) = match body["output"].as_array()?.as_slice() {
        [one] => (None, one),
        [r, one] if r["type"] == "reasoning" => {
            let encrypted = r["encrypted_content"].as_str()?;
            if encrypted.is_empty() || encrypted.len() > 16 * 1024 || !encrypted.is_ascii() {
                return None;
            }
            (Some((item_id(r, "rs_")?, encrypted.to_owned())), one)
        }
        _ => return None,
    };
    let input = tokens(&body["usage"]["input_tokens"])?;
    let output = tokens(&body["usage"]["output_tokens"])?;
    if item["status"] != "completed" {
        return None;
    }
    match item["type"].as_str()? {
        "message" if item["role"] == "assistant" => {
            let [block] = item["content"].as_array()?.as_slice() else {
                return None;
            };
            if block["type"] != "output_text" {
                return None;
            }
            Some((answer(&block["text"])?, input, output, None))
        }
        "function_call" => {
            let args = item["arguments"].as_str()?;
            if args.len() > 4096 {
                return None;
            }
            let part = call_part(
                item["call_id"].as_str()?,
                item["name"].as_str()?,
                serde_json::from_str(args).ok()?,
            )?;
            let state = CodexContinuation {
                item_id: item_id(item, "fc_")?,
                reasoning,
            };
            Some((part, input, output, Some(state)))
        }
        _ => None,
    }
}

pub(super) fn claude_response(body: &Value) -> Option<Decision> {
    if body["role"] != "assistant" || body["type"] != "message" {
        return None;
    }
    let [block] = body["content"].as_array()?.as_slice() else {
        return None;
    };
    let part = match (body["stop_reason"].as_str()?, block["type"].as_str()?) {
        ("end_turn", "text") => answer(&block["text"])?,
        ("tool_use", "tool_use") => call_part(
            block["id"].as_str()?,
            block["name"].as_str()?,
            block["input"].clone(),
        )?,
        _ => return None,
    };
    // Cache reads are a separate counter. Charge the full input ceiling.
    // This profile never requests cache creation or server-side tools.
    let usage = &body["usage"];
    let mut input = tokens(&usage["input_tokens"])?;
    if let Some(read) = usage.get("cache_read_input_tokens") {
        input = input.checked_add(tokens(read)?)?;
    }
    if let Some(created) = usage.get("cache_creation_input_tokens")
        && tokens(created)? != 0
    {
        return None;
    }
    Some((part, input, tokens(&usage["output_tokens"])?, None))
}
