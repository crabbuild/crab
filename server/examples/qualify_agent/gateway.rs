//! Bounded Chat Completions subset shared by the loopback fixture and the
//! explicitly selected live test. Only the Rust parent sees a credential.
use super::{Error, Result};
use futures_util::TryStreamExt;
use serde_json::{Value, json};
use std::io;
use tokio_util::io::StreamReader;

pub enum Gateway {
    Live,
    Fixture(u16),
}

impl Gateway {
    pub fn model(&self) -> &'static str {
        match self {
            Self::Live => "deepseek-flash",
            Self::Fixture(_) => "fixture",
        }
    }

    // A lost reply can mean the provider already billed us. Only the
    // deterministic, unbilled loopback fixture may repeat an unsaved call.
    pub fn needs_reservation(&self, pending: Option<&str>, digest: &str) -> Result<bool> {
        match pending {
            None => Ok(true),
            Some(saved) if saved != digest => Err(Error::Invalid("request diverged on replay")),
            Some(_) if matches!(self, Self::Live) => Err(Error::Invalid(
                "unconfirmed provider charge, refusing replay",
            )),
            Some(_) => Ok(false),
        }
    }

    pub fn payload(&self, step: usize, context: &Value) -> Result<Value> {
        let choice = match step {
            0 => json!({"type":"function","function":{"name":"read"}}),
            2 => json!({"type":"function","function":{"name":"edit"}}),
            4 => json!("none"),
            _ => return Err(Error::Invalid("model budget exhausted")),
        };
        let roles = ["system", "user", "assistant", "tool", "assistant", "tool"];
        let messages = context["messages"]
            .as_array()
            .ok_or(Error::Invalid("missing messages"))?;
        if messages.len() != step + 2
            || messages
                .iter()
                .zip(roles)
                .any(|(m, role)| m["role"] != role)
            || context["tools"][0]["function"]["name"] != "read"
            || context["tools"][1]["function"]["name"] != "edit"
            || context["tools"].as_array().map(Vec::len) != Some(2)
        {
            return Err(Error::Invalid("unexpected model context"));
        }
        let payload = json!({
            "model":self.model(), "messages":messages, "tools":context["tools"],
            "tool_choice":choice,"thinking":{"type":"disabled"},"max_tokens":512,
            "stream":true,"stream_options":{"include_usage":true}
        });
        if serde_json::to_vec(&payload)?.len() > 8192 {
            return Err(Error::Invalid("model input limit exceeded"));
        }
        Ok(payload)
    }

    pub async fn request(
        &self,
        client: &reqwest::Client,
        step: usize,
        payload: &Value,
        preview: impl AsyncFnMut(&str) -> Result<()>,
    ) -> Result<Value> {
        let request = match self {
            Self::Fixture(port) => client.post(format!("http://127.0.0.1:{port}/chat/completions")),
            Self::Live => client
                .post("https://api.deepseek.com/chat/completions")
                .bearer_auth(
                    std::env::var("DEEPSEEK_API_KEY")
                        .map_err(|_| Error::Invalid("missing live key"))?,
                ),
        };
        let response = request.json(payload).send().await?.error_for_status()?;
        let mut stream = StreamReader::new(response.bytes_stream().map_err(io::Error::other));
        decode(&mut stream, step, preview).await
    }
}

async fn decode(
    stream: &mut (impl tokio::io::AsyncBufRead + Unpin),
    step: usize,
    mut preview: impl AsyncFnMut(&str) -> Result<()>,
) -> Result<Value> {
    let (mut text, mut name, mut id, mut arguments) =
        (String::new(), String::new(), String::new(), String::new());
    let mut usage = Value::Null;
    let mut reason = String::new();
    let mut remaining = 512 * 1024;
    loop {
        let line = super::line(stream, remaining).await?;
        remaining -= line.len() + 1;
        let line = line.strip_suffix(b"\r").unwrap_or(&line);
        if line.is_empty() || line.starts_with(b":") {
            continue;
        }
        let data = line
            .strip_prefix(b"data: ")
            .ok_or(Error::Invalid("invalid event"))?;
        if data == b"[DONE]" {
            break;
        }
        let event: Value = serde_json::from_slice(data)?;
        let Some(choices) = event["choices"].as_array() else {
            return Err(Error::Invalid("missing choices"));
        };
        if choices.len() != 1 || !reason.is_empty() {
            return Err(Error::Invalid("unexpected choice"));
        }
        let delta = &choices[0]["delta"];
        if let Some(part) = delta["content"].as_str().filter(|part| !part.is_empty()) {
            // A preview is observable before the checkpoint. It grants no authority.
            preview(part).await?;
            text.push_str(part);
        }
        if let Some(calls) = delta["tool_calls"].as_array() {
            if calls.len() != 1 || calls[0]["index"] != 0 {
                return Err(Error::Invalid("expected one call"));
            }
            let call = &calls[0];
            id.push_str(call["id"].as_str().unwrap_or_default());
            name.push_str(call["function"]["name"].as_str().unwrap_or_default());
            arguments.push_str(call["function"]["arguments"].as_str().unwrap_or_default());
        }
        if let Some(stop) = choices[0]["finish_reason"].as_str() {
            reason = stop.to_owned();
            // DeepSeek attaches usage to the final choice before [DONE].
            usage = event["usage"].clone();
        }
    }
    let tokens = |key: &str, max| {
        usage[key]
            .as_u64()
            .filter(|n| *n > 0 && *n <= max)
            .ok_or(Error::Invalid("invalid or missing usage"))
    };
    let input = tokens("prompt_tokens", 8192)?;
    let output = tokens("completion_tokens", 512)?;
    let part = match step {
        4 if reason == "stop"
            && !text.is_empty()
            && name.is_empty()
            && id.is_empty()
            && arguments.is_empty() =>
        {
            json!({"type":"text","text":text})
        }
        0 | 2
            if reason == "tool_calls"
                && !id.is_empty()
                && text.is_empty()
                && name == if step == 0 { "read" } else { "edit" } =>
        {
            let args: Value = serde_json::from_str(&arguments)?;
            json!({"type":"toolCall","name":name,"id":id,"arguments":args})
        }
        _ => return Err(Error::Invalid("unsupported model decision")),
    };
    Ok(json!({"input":input,"output":output,"content":[part]}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_does_not_repeat_an_unconfirmed_request() {
        assert!(
            Gateway::Live
                .needs_reservation(Some("same"), "same")
                .is_err()
        );
    }

    #[test]
    fn oversized_context_stops_before_dispatch() {
        let mut context = json!({"messages":[{"role":"system"},{"role":"user"}],
            "tools":[{"function":{"name":"read"}},{"function":{"name":"edit"}}]});
        assert!(Gateway::Live.payload(0, &context).is_ok());
        context["messages"][1]["content"] = Value::String("x".repeat(8192));
        assert!(Gateway::Live.payload(0, &context).is_err());
    }

    #[tokio::test]
    async fn incomplete_streams_never_release_a_decision() {
        let event = r#"data: {"choices":[{"delta":{"content":"ok"}}]}"#;
        let missing_usage =
            "data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\r\n\r\ndata: [DONE]";
        let missing_done = r#"data: {"choices":[{"finish_reason":"stop"}],"usage":{"prompt_tokens":2,"completion_tokens":1}}"#;
        for tail in [missing_usage, missing_done] {
            let body = format!("{event}\r\n\r\n{tail}\r\n");
            let mut preview = String::new();
            let result = decode(&mut body.as_bytes(), 4, async |part| {
                preview.push_str(part);
                Ok(())
            })
            .await;
            assert_eq!(preview, "ok");
            assert!(result.is_err());
        }
    }
}
