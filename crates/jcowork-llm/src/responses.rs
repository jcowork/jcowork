//! Stateless OpenAI Responses API adapter. Keep tool call_id distinct from item IDs.
use crate::provider::*;
use anyhow::{bail, ensure, Context, Result};
use futures::{Stream, StreamExt};
use serde_json::{json, Value};

pub fn request(
    model: &str,
    messages: &[ChatMessage],
    tools: &[ToolDefinition],
    stream: bool,
) -> Value {
    let mut input = vec![];
    for m in messages {
        if m.role == "tool" {
            input.push(
                json!({"type":"function_call_output","call_id":m.tool_call_id,"output":m.content}),
            );
            continue;
        }
        if m.role == "assistant" {
            if let Some(raw) = m
                .reasoning_content
                .as_deref()
                .and_then(|s| s.strip_prefix("responses:"))
            {
                if let Ok(items) = serde_json::from_str::<Vec<Value>>(raw) {
                    input.extend(items.into_iter().filter(|v| {
                        v["type"] == "reasoning" && v["encrypted_content"].is_string()
                    }));
                }
            }
        }
        if let Some(images) = m.images.as_ref().filter(|imgs| !imgs.is_empty()) {
            let mut content = vec![json!({"type":"input_text","text":m.content})];
            content.extend(
                images
                    .iter()
                    .map(|url| json!({"type":"input_image","image_url":url})),
            );
            input.push(json!({"role":m.role,"content":content}));
        } else if !m.content.is_empty() {
            input.push(json!({"role":m.role,"content":m.content}));
        }
        for call in m.tool_calls.iter().flatten() {
            input.push(json!({"type":"function_call","call_id":call.id,"name":call.function.name,"arguments":call.function.arguments}));
        }
    }
    let mut body = json!({"model":model,"input":input,"stream":stream,"store":false,"include":["reasoning.encrypted_content"]});
    if !tools.is_empty() {
        body["tools"]=Value::Array(tools.iter().map(|t|json!({"type":"function","name":t.function.name,"description":t.function.description,"parameters":t.function.parameters,"strict":false})).collect());
    }
    body
}
fn string(v: &Value, k: &str) -> Result<String> {
    Ok(v[k]
        .as_str()
        .with_context(|| format!("Responses 缺少 {k}"))?
        .into())
}
pub fn parse(v: &Value) -> Result<ChatResponse> {
    ensure!(
        v["error"].is_null()
            && !matches!(
                v["status"].as_str(),
                Some("failed" | "incomplete" | "cancelled")
            ),
        "Responses 请求未完成：{} {}",
        v["error"]["message"],
        v["incomplete_details"]["reason"]
    );
    let mut text = String::new();
    let mut calls = vec![];
    let mut reasoning = vec![];
    for item in v["output"].as_array().context("Responses 缺少 output")? {
        match item["type"].as_str() {
            Some("function_call") => calls.push(ToolCall {
                id: string(item, "call_id")?,
                r#type: "function".into(),
                function: FunctionCall {
                    name: string(item, "name")?,
                    arguments: string(item, "arguments")?,
                },
            }),
            Some("message") => {
                for part in item["content"].as_array().into_iter().flatten() {
                    if let Some(s) = part["text"].as_str().or_else(|| part["refusal"].as_str()) {
                        text.push_str(s)
                    }
                }
            }
            Some("reasoning") if item["encrypted_content"].is_string() => reasoning.push(item),
            _ => (),
        }
    }
    let tokens = |k: &str| v["usage"][k].as_i64().unwrap_or_default() as i32;
    Ok(ChatResponse {
        message: ChatMessage {
            role: "assistant".into(),
            content: text,
            tool_calls: (!calls.is_empty()).then_some(calls),
            tool_call_id: None,
            images: None,
            reasoning_content: (!reasoning.is_empty())
                .then(|| format!("responses:{}", json!(reasoning))),
        },
        usage: Usage {
            prompt_tokens: tokens("input_tokens"),
            completion_tokens: tokens("output_tokens"),
            total_tokens: tokens("total_tokens"),
        },
    })
}

#[derive(Default)]
struct Decoder {
    bytes: Vec<u8>,
    text: String,
    done: bool,
}
impl Decoder {
    fn event(&mut self, v: Value, out: &mut Vec<Result<StreamChunk>>) -> Result<()> {
        match v["type"].as_str() {
            Some("response.output_text.delta" | "response.refusal.delta") => {
                let s = string(&v, "delta")?;
                self.text.push_str(&s);
                out.push(Ok(StreamChunk::Delta(s)));
            }
            Some("error" | "response.failed" | "response.incomplete" | "response.cancelled") => {
                bail!(
                    "Responses 请求未完成：{} {} {}",
                    v["message"],
                    v["response"]["error"]["message"],
                    v["response"]["incomplete_details"]["reason"]
                )
            }
            Some("response.completed") => {
                // Only dispatch complete function calls, never partial streamed arguments.
                let res = parse(&v["response"])?;
                if let Some(rest) = res
                    .message
                    .content
                    .strip_prefix(&self.text)
                    .filter(|s| !s.is_empty())
                {
                    out.push(Ok(StreamChunk::Delta(rest.into())));
                }
                if let Some(items) = res.message.reasoning_content {
                    out.push(Ok(StreamChunk::ReasoningDelta(items)))
                }
                for c in res.message.tool_calls.into_iter().flatten() {
                    out.push(Ok(StreamChunk::ToolCallDelta(
                        c.id,
                        c.function.name,
                        c.function.arguments,
                    )));
                }
                self.done = true;
                out.push(Ok(StreamChunk::Done(res.usage)));
            }
            _ => (),
        }
        Ok(())
    }
    fn feed(&mut self, data: &[u8], out: &mut Vec<Result<StreamChunk>>) -> Result<()> {
        self.bytes.extend_from_slice(data);
        let mut start = 0;
        while let Some(pos) = self.bytes[start..].iter().position(|b| *b == b'\n') {
            let end = start + pos;
            let line = std::str::from_utf8(&self.bytes[start..end])?.trim();
            start = end + 1;
            if let Some(payload) = line.strip_prefix("data:").map(str::trim) {
                if payload != "[DONE]" && !payload.is_empty() {
                    self.event(serde_json::from_str(payload)?, out)?;
                }
            }
            if self.done {
                break;
            }
        }
        self.bytes.drain(..start);
        Ok(())
    }
}
pub fn stream<S>(source: S) -> ChatStream
where
    S: Stream<Item = Result<bytes::Bytes, reqwest::Error>> + Send + 'static,
{
    let mut decoder = Decoder::default();
    Box::pin(
        source
            .map(Some)
            .chain(futures::stream::once(async { None }))
            .flat_map(move |chunk| {
                let mut out = vec![];
                if !decoder.done {
                    let result = match chunk {
                        Some(Ok(data)) => decoder.feed(&data, &mut out),
                        Some(Err(e)) => Err(e.into()),
                        None => decoder.feed(b"\n", &mut out).and_then(|_| {
                            if decoder.done {
                                Ok(())
                            } else {
                                bail!("Responses 数据流中断")
                            }
                        }),
                    };
                    if let Err(err) = result {
                        decoder.done = true;
                        out.push(Err(err))
                    }
                }
                futures::stream::iter(out)
            }),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn streaming_and_tool_round_trip() {
        let response = json!({"status":"completed","output":[
        {"type":"reasoning","encrypted_content":"opaque","summary":[]},
        {"type":"message","content":[{"type":"output_text","text":"你好"}]},
        {"type":"function_call","id":"different","call_id":"call1","name":"search","arguments":"{}"}],
        "usage":{"input_tokens":3,"output_tokens":2,"total_tokens":5}});
        let events = format!(
            "event: response.output_text.delta\r\ndata: {}\r\n\r\ndata: {}\n\n",
            json!({"type":"response.output_text.delta","delta":"你好"}),
            json!({"type":"response.completed","response":response})
        );
        let chunks = events
            .into_bytes()
            .into_iter()
            .map(|b| Ok(bytes::Bytes::from(vec![b])));
        let out = stream(futures::stream::iter(chunks))
            .collect::<Vec<_>>()
            .await;
        assert_eq!(out.len(), 4);
        assert!(matches!(&out[0],Ok(StreamChunk::Delta(s)) if s=="你好"));
        assert!(
            matches!(&out[2],Ok(StreamChunk::ToolCallDelta(id,name,args)) if id=="call1"&&name=="search"&&args=="{}")
        );
        assert!(matches!(&out[3],Ok(StreamChunk::Done(u)) if u.total_tokens==5));
        let m = parse(&response).unwrap().message;
        let mut result = m.clone();
        result.role = "tool".into();
        result.tool_call_id = Some("call1".into());
        result.content = "ok".into();
        let req = request("gpt-6.3-astra", &[m, result], &[], true);
        assert_eq!(req["input"][0]["type"], "reasoning");
        assert_eq!(req["input"][2]["call_id"], "call1");
        assert_eq!(req["input"][3]["type"], "function_call_output");
        assert_eq!(req["store"], false);
    }
}
