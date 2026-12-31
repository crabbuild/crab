use super::*;
use crate::AgentProvider::{ClaudeSonnet46, DeepSeekFlash, Gpt53Codex};

const FIRST: &str = "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hello 🦀 \"}}]}\r\n\r\n";
const LAST: &str = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"world\"},\"finish_reason\":\"stop\"}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":4}}\n\ndata: [DONE]\n\n";

#[test]
fn split_unicode_previews_are_separate_from_terminal_usage() {
    let mut stream = Stream::default();
    let mut seen = vec![];
    for byte in format!(": ping\n\n{FIRST}{LAST}").bytes() {
        stream
            .push(&[byte], DeepSeekFlash, &mut |text| {
                seen.push(text.to_owned())
            })
            .unwrap();
    }
    assert_eq!(seen, ["Hello 🦀 ", "Hello 🦀 world"]);
    let body = stream.finish().unwrap();
    assert_eq!(body["choices"][0]["message"]["content"], "Hello 🦀 world");
    assert_eq!(body["usage"]["completion_tokens"], 4);
}

#[test]
fn bounded_single_decision_requires_matching_terminal_events() {
    for (provider, data) in [
        (DeepSeekFlash,FIRST.to_owned()),
        (DeepSeekFlash,format!("{FIRST}data: [DONE]\n\n")),
        (DeepSeekFlash,format!("{FIRST}{LAST}{FIRST}")),
        (DeepSeekFlash,format!("{FIRST}{LAST}data: ")),
        (DeepSeekFlash,format!("{FIRST}{}", LAST.replace("\"content\"","\"reasoning_content\""))),
        (DeepSeekFlash,format!("{FIRST}{}", LAST.replace("\"index\":0","\"index\":1"))),
        (DeepSeekFlash,"x".repeat(MAX_FRAME+1)),
        (Gpt53Codex, "data: {\"type\":\"response.output_text.delta\",\"content_index\":0,\"delta\":\"draft\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"message\",\"content\":[{\"text\":\"other\"}]}]}}\n\n".into()),
        (ClaudeSonnet46,"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n".into()),
    ] {
        let mut stream = Stream::default();
        assert!(stream.push(data.as_bytes(),provider,&mut |_|{}).and_then(|()|stream.finish()).is_none());
    }
}

#[test]
fn deepseek_preamble_allows_one_metered_tool_and_no_following_text() {
    let call = json!({"index":0,"type":"function","id":"call_1","function":{"name":"read_issue","arguments":"{\"number\":1}"}});
    let delta = json!({"choices":[{"index":0,"delta":{"tool_calls":[call]}}]});
    let prefix = format!("{FIRST}data: {delta}\n\n");
    let mut stream = Stream::default();
    let mut seen = vec![];
    stream
        .push(prefix.as_bytes(), DeepSeekFlash, &mut |text| {
            seen.push(text.to_owned())
        })
        .unwrap();
    assert_eq!(seen, ["Hello 🦀 "]);
    assert!(
        stream
            .push(LAST.as_bytes(), DeepSeekFlash, &mut |_| panic!())
            .is_none()
    );

    let end = json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":100,"completion_tokens":20}});
    let mut stream = Stream::default();
    let data = format!("{prefix}data: {end}\n\ndata: [DONE]\n\n");
    stream
        .push(data.as_bytes(), DeepSeekFlash, &mut |_| {})
        .unwrap();
    let body = stream.finish().unwrap();
    assert_eq!(body["usage"]["completion_tokens"], 20);
    assert_eq!(
        body["choices"][0]["message"]["tool_calls"][0]["function"],
        call["function"]
    );
}

#[test]
fn tool_arguments_are_assembled_without_a_preview() {
    let mut stream = Stream::default();
    for (chunk, finish) in [
        (
            json!({"role":"assistant","tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"read_file","arguments":"{"}}]}),
            Value::Null,
        ),
        (
            json!({"tool_calls":[{"index":0,"function":{"arguments":"}"}}]}),
            json!("tool_calls"),
        ),
    ] {
        let data = json!({"choices":[{"index":0,"delta":chunk,"finish_reason":finish}]});
        stream
            .push(
                format!("data: {data}\n\n").as_bytes(),
                DeepSeekFlash,
                &mut |_| panic!(),
            )
            .unwrap();
    }
    stream.push(b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":3}}\n\ndata: [DONE]\n\n", DeepSeekFlash, &mut |_|panic!()).unwrap();
    let body = stream.finish().unwrap();
    assert_eq!(
        body["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"],
        "{}"
    );
}
