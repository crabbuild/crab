//! Assemble one private provider response. Only cumulative answer text may
//! leave this module before the gateway validates the entire decision.
use super::gateway::Rejection;
use crate::AgentProvider;
use serde_json::{Value, json};

const MAX_FRAME: usize = 128 * 1024;

pub(super) async fn read(
    mut response: reqwest::Response,
    provider: AgentProvider,
    mut publish: impl FnMut(&str),
) -> Result<Value, Rejection> {
    let content = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .ok_or(Rejection::ContentType)?
        .split(';')
        .next()
        .ok_or(Rejection::ContentType)?
        .trim();
    // A complete JSON decision in the same HTTP response still goes through
    // the original metering and disclosure checks. Never retry a paid POST.
    if content.eq_ignore_ascii_case("application/json") {
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(Rejection::transport)? {
            if bytes.len() + chunk.len() > MAX_FRAME {
                return Err(Rejection::ResponseLimit);
            }
            bytes.extend_from_slice(&chunk);
        }
        return serde_json::from_slice(&bytes).map_err(|_| Rejection::InvalidJson);
    }
    if !content.eq_ignore_ascii_case("text/event-stream") {
        return Err(Rejection::ContentType);
    }
    let mut stream = Stream::default();
    while let Some(chunk) = response.chunk().await.map_err(Rejection::transport)? {
        stream
            .push(&chunk, provider, &mut publish)
            .ok_or_else(|| Rejection::InvalidFrame {
                text: !stream.decision.text.is_empty(),
                tool: !stream.decision.block.is_null(),
                stopped: stream.decision.stopped,
            })?;
    }
    stream.finish().ok_or(Rejection::IncompleteStream)
}

#[derive(Default)]
struct Stream {
    bytes: usize,
    frame: Vec<u8>,
    decision: Decision,
}

impl Stream {
    fn push(
        &mut self,
        chunk: &[u8],
        provider: AgentProvider,
        publish: &mut impl FnMut(&str),
    ) -> Option<()> {
        self.bytes += chunk.len();
        // The wire budget also covers repeated event envelopes and pings.
        if self.bytes > 2 * 1024 * 1024 {
            return None;
        }
        for line in chunk.split_inclusive(|b| *b == b'\n') {
            if self.frame.len() + line.len() > MAX_FRAME {
                return None;
            }
            self.frame.extend_from_slice(line);
            if !self.frame.ends_with(b"\n\n") && !self.frame.ends_with(b"\n\r\n") {
                continue;
            }
            let mut data = String::new();
            for field in std::str::from_utf8(&self.frame).ok()?.lines() {
                if let Some(value) = field.strip_prefix("data:") {
                    if !data.is_empty() {
                        data.push('\n');
                    }
                    data.push_str(value.trim_start());
                } else if !field.is_empty()
                    && !field.starts_with(':')
                    && !field.starts_with("event:")
                {
                    return None;
                }
            }
            self.frame.clear();
            if data.is_empty() {
                continue;
            }
            let previous = self.decision.text.len();
            self.decision.accept(provider, &data)?;
            if self.decision.text.len() > 24 * 1024 || self.decision.arguments.len() > 4096 {
                return None;
            }
            if self.decision.text.len() > previous
                && (self.decision.block.is_null()
                    || !matches!(provider, AgentProvider::DeepSeekFlash))
            {
                publish(&self.decision.text);
            }
        }
        Some(())
    }

    fn finish(self) -> Option<Value> {
        let body = self.decision.body;
        (self.frame.is_empty() && self.decision.done && body.to_string().len() <= MAX_FRAME)
            .then_some(body)
    }
}

#[derive(Default)]
struct Decision {
    text: String,
    arguments: String,
    body: Value,
    block: Value,
    stopped: bool,
    done: bool,
}

impl Decision {
    fn accept(&mut self, provider: AgentProvider, data: &str) -> Option<()> {
        if self.done {
            return None;
        }
        if matches!(provider, AgentProvider::DeepSeekFlash) && data == "[DONE]" {
            self.done = self.stopped && self.body["usage"].is_object();
            return self.done.then_some(());
        }
        let event: Value = serde_json::from_str(data).ok()?;
        if !event["error"].is_null() {
            return None;
        }
        match provider {
            AgentProvider::DeepSeekFlash => self.deepseek(&event),
            AgentProvider::Gpt53Codex => self.codex(event),
            AgentProvider::ClaudeSonnet46 => self.claude(&event),
        }
    }

    fn deepseek(&mut self, event: &Value) -> Option<()> {
        let choices = event["choices"].as_array()?;
        if !self.body["usage"].is_null() {
            return None;
        }
        if self.stopped {
            if !choices.is_empty() || !event["usage"].is_object() {
                return None;
            }
            self.body["usage"] = event["usage"].clone();
            return Some(());
        }
        let [choice] = choices.as_slice() else {
            return None;
        };
        let delta = &choice["delta"];
        if choice["index"] != 0 || !delta.is_object() || !delta["reasoning_content"].is_null() {
            return None;
        }
        if self.body.is_null() {
            if delta["role"] != "assistant" {
                return None;
            }
            self.body = json!({"choices":[{"message":{"role":"assistant"}}]});
        } else if !delta["role"].is_null() && delta["role"] != "assistant" {
            return None;
        }
        if !delta["content"].is_null() {
            let text = delta["content"].as_str()?;
            // A preamble may precede the first function delta. Once a call
            // starts, do not accept a second answer or preview its arguments.
            if !self.block.is_null() && !text.is_empty() {
                return None;
            }
            self.text.push_str(text);
        }
        if !delta["tool_calls"].is_null() {
            let [call] = delta["tool_calls"].as_array()?.as_slice() else {
                return None;
            };
            if call["index"] != 0 {
                return None;
            }
            if self.block.is_null() {
                if call["type"] != "function" {
                    return None;
                }
                self.block = json!({"type":"function","id":call["id"].as_str()?,
                    "function":{"name":call["function"]["name"].as_str()?}});
            } else if !call["id"].is_null()
                || !call["function"]["name"].is_null()
                || (!call["type"].is_null() && call["type"] != "function")
            {
                return None;
            }
            // The first delta may only identify the function.
            if !call["function"]["arguments"].is_null() {
                self.arguments
                    .push_str(call["function"]["arguments"].as_str()?);
            } else if call["id"].is_null() {
                return None;
            }
        }
        if !choice["finish_reason"].is_null() {
            self.stopped = true;
            self.body["choices"][0]["finish_reason"] = choice["finish_reason"].clone();
            let msg = &mut self.body["choices"][0]["message"];
            msg["content"] = json!(self.text);
            if !self.block.is_null() {
                self.block["function"]["arguments"] = json!(self.arguments);
                msg["tool_calls"] = json!([self.block]);
            }
            self.body["usage"] = event["usage"].clone();
        } else if !event["usage"].is_null() {
            return None;
        }
        Some(())
    }

    fn codex(&mut self, mut event: Value) -> Option<()> {
        match event["type"].as_str()? {
            "response.output_text.delta" if event["content_index"] == 0 => {
                self.text.push_str(event["delta"].as_str()?);
            }
            "response.completed" => {
                let body = event["response"].take();
                let item = body["output"].as_array()?.last()?;
                if (item["type"] == "message" && item["content"][0]["text"].as_str()? != self.text)
                    || (item["type"] != "message" && !self.text.is_empty())
                {
                    return None;
                }
                self.body = body;
                self.done = true;
            }
            // Encrypted reasoning and function arguments come exclusively from
            // the completed response, never from an intermediate event.
            "response.created"
            | "response.in_progress"
            | "response.queued"
            | "response.output_item.added"
            | "response.output_item.done"
            | "response.content_part.added"
            | "response.content_part.done"
            | "response.output_text.done"
            | "response.function_call_arguments.delta"
            | "response.function_call_arguments.done" => {}
            _ => return None,
        }
        Some(())
    }

    fn claude(&mut self, event: &Value) -> Option<()> {
        let kind = event["type"].as_str()?;
        if kind.starts_with("content_block_")
            && (self.body.is_null() || self.stopped || event["index"] != 0)
        {
            return None;
        }
        match kind {
            "ping" => {}
            "message_start" if self.body.is_null() => {
                let msg = &event["message"];
                if !msg["content"].as_array()?.is_empty()
                    || !msg["usage"].is_object()
                    || !msg["stop_reason"].is_null()
                {
                    return None;
                }
                self.body = msg.clone();
            }
            "content_block_start" if self.block.is_null() => {
                self.block = event["content_block"].clone();
                match self.block["type"].as_str()? {
                    "text" => self.text.push_str(self.block["text"].as_str()?),
                    "tool_use" if self.block["input"].as_object()?.is_empty() => {}
                    _ => return None,
                }
            }
            "content_block_delta" => {
                let delta = &event["delta"];
                match (self.block["type"].as_str()?, delta["type"].as_str()?) {
                    ("text", "text_delta") => self.text.push_str(delta["text"].as_str()?),
                    ("tool_use", "input_json_delta") => {
                        self.arguments.push_str(delta["partial_json"].as_str()?)
                    }
                    _ => return None,
                }
            }
            "content_block_stop" if !self.block.is_null() => {
                self.stopped = true;
                if self.block["type"] == "text" {
                    self.block["text"] = json!(self.text);
                } else if !self.arguments.is_empty() {
                    self.block["input"] = serde_json::from_str(&self.arguments).ok()?;
                }
                self.body["content"] = json!([self.block]);
            }
            "message_delta" if self.stopped && self.body["stop_reason"].is_null() => {
                self.body["stop_reason"] = json!(event["delta"]["stop_reason"].as_str()?);
                self.body["usage"]["output_tokens"] = event["usage"]["output_tokens"].clone();
                for field in [
                    "input_tokens",
                    "cache_read_input_tokens",
                    "cache_creation_input_tokens",
                ] {
                    // Nullable counters in message_delta leave the initial
                    // values intact. Never add cumulative usage twice.
                    let value = &event["usage"][field];
                    if !value.is_null() {
                        if !self.body["usage"][field].is_null()
                            && *value != self.body["usage"][field]
                        {
                            return None;
                        }
                        self.body["usage"][field] = value.clone();
                    }
                }
            }
            "message_stop" if !self.body["stop_reason"].is_null() => self.done = true,
            _ => return None,
        }
        Some(())
    }
}

#[cfg(test)]
#[path = "streaming_tests.rs"]
mod tests;
