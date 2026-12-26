use serde_json::{json, Value};

use super::upstream::ensure_chat_response;
use super::util::{char_chunks, is_truthy, now_secs, random_hex};
use super::JailbreakError;

const CHUNK_CHARS: usize = 80;

fn push_sse(output: &mut String, event: &str, value: &Value) {
    output.push_str("event: ");
    output.push_str(event);
    output.push('\n');
    output.push_str("data: ");
    output.push_str(&serde_json::to_string(value).unwrap_or_else(|_| "null".to_string()));
    output.push_str("\n\n");
}

#[allow(clippy::too_many_arguments)]
fn chat_chunk(
    id: &str,
    created: i64,
    model_name: &str,
    delta: Value,
    finish: Option<&Value>,
    usage: Option<&Value>,
) -> Value {
    let finish = finish.cloned().unwrap_or(Value::Null);
    let mut object = json!({
        "id": id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model_name,
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
    });
    if let Some(usage) = usage.filter(|value| is_truthy(value)) {
        if let Some(map) = object.as_object_mut() {
            map.insert("usage".to_string(), usage.clone());
        }
    }
    object
}

pub fn chat_sse(chat: &Value, model_name: &str) -> Result<Vec<u8>, JailbreakError> {
    ensure_chat_response(chat)?;
    let choice = chat
        .pointer("/choices/0")
        .ok_or_else(|| JailbreakError::InvalidResponse("missing choice".to_string()))?;
    let message = choice
        .pointer("/message")
        .ok_or_else(|| JailbreakError::InvalidResponse("missing message".to_string()))?;
    let content = message.get("content").and_then(Value::as_str).unwrap_or("");
    let reasoning = message
        .get("reasoning_content")
        .and_then(Value::as_str)
        .unwrap_or("");
    let tool_calls = message
        .get("tool_calls")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let id = format!("chatcmpl-{}", random_hex(12));
    let created = now_secs();
    let mut output = String::new();

    push_sse(
        &mut output,
        "",
        &chat_chunk(
            &id,
            created,
            model_name,
            json!({"role": "assistant", "content": ""}),
            None,
            None,
        ),
    );
    for piece in char_chunks(reasoning, CHUNK_CHARS) {
        push_sse(
            &mut output,
            "",
            &chat_chunk(
                &id,
                created,
                model_name,
                json!({"reasoning_content": piece}),
                None,
                None,
            ),
        );
    }
    for piece in char_chunks(content, CHUNK_CHARS) {
        push_sse(
            &mut output,
            "",
            &chat_chunk(
                &id,
                created,
                model_name,
                json!({"content": piece}),
                None,
                None,
            ),
        );
    }
    if !tool_calls.is_empty() {
        for (index, tool_call) in tool_calls.iter().enumerate() {
            let function = tool_call.get("function").and_then(Value::as_object);
            let tool_id = tool_call.get("id").cloned().unwrap_or(Value::Null);
            let name = function
                .and_then(|function| function.get("name"))
                .cloned()
                .unwrap_or_else(|| json!(""));
            let arguments = function
                .and_then(|function| function.get("arguments"))
                .cloned()
                .unwrap_or_else(|| json!(""));
            push_sse(
                &mut output,
                "",
                &chat_chunk(
                    &id,
                    created,
                    model_name,
                    json!({
                        "tool_calls": [{
                            "index": index,
                            "id": tool_id,
                            "type": "function",
                            "function": {"name": name, "arguments": arguments},
                        }]
                    }),
                    None,
                    None,
                ),
            );
        }
    }
    let finish = if !tool_calls.is_empty() {
        json!("tool_calls")
    } else {
        choice
            .get("finish_reason")
            .filter(|value| is_truthy(value))
            .cloned()
            .unwrap_or_else(|| json!("stop"))
    };
    push_sse(
        &mut output,
        "",
        &chat_chunk(
            &id,
            created,
            model_name,
            json!({}),
            Some(&finish),
            chat.get("usage"),
        ),
    );
    output.push_str("data: [DONE]\n\n");
    Ok(output.into_bytes())
}

fn sse_string(output: &mut String, event: &str, value: Value) {
    push_sse(output, event, &value);
}

pub fn responses_sse(resp: &Value) -> Result<Vec<u8>, JailbreakError> {
    let Some(mut in_progress) = resp.as_object().cloned() else {
        return Err(JailbreakError::InvalidResponse(
            "response object is not an object".to_string(),
        ));
    };
    in_progress.insert("status".to_string(), json!("in_progress"));
    in_progress.insert("output".to_string(), json!([]));
    let in_progress = Value::Object(in_progress);

    let mut output = String::new();
    sse_string(
        &mut output,
        "response.created",
        json!({"type": "response.created", "response": in_progress}),
    );
    sse_string(
        &mut output,
        "response.in_progress",
        json!({"type": "response.in_progress", "response": in_progress}),
    );

    let items = resp
        .get("output")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for (index, item) in items.iter().enumerate() {
        let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
        let item_id = item.get("id").and_then(Value::as_str).unwrap_or("");
        sse_string(
            &mut output,
            "response.output_item.added",
            json!({
                "type": "response.output_item.added",
                "output_index": index,
                "item": item,
            }),
        );

        if item_type == "message" {
            let parts = item
                .get("content")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for (content_index, part) in parts.iter().enumerate() {
                sse_string(
                    &mut output,
                    "response.content_part.added",
                    json!({
                        "type": "response.content_part.added",
                        "item_id": item_id,
                        "output_index": index,
                        "content_index": content_index,
                        "part": {"type": "output_text", "text": "", "annotations": []},
                    }),
                );
                let text = part.get("text").and_then(Value::as_str).unwrap_or("");
                for piece in char_chunks(text, CHUNK_CHARS) {
                    sse_string(
                        &mut output,
                        "response.output_text.delta",
                        json!({
                            "type": "response.output_text.delta",
                            "item_id": item_id,
                            "output_index": index,
                            "content_index": content_index,
                            "delta": piece,
                        }),
                    );
                }
                sse_string(
                    &mut output,
                    "response.output_text.done",
                    json!({
                        "type": "response.output_text.done",
                        "item_id": item_id,
                        "output_index": index,
                        "content_index": content_index,
                        "text": text,
                    }),
                );
                sse_string(
                    &mut output,
                    "response.content_part.done",
                    json!({
                        "type": "response.content_part.done",
                        "item_id": item_id,
                        "output_index": index,
                        "content_index": content_index,
                        "part": part,
                    }),
                );
            }
        } else if item_type == "function_call" {
            let arguments = item.get("arguments").and_then(Value::as_str).unwrap_or("");
            sse_string(
                &mut output,
                "response.function_call_arguments.delta",
                json!({
                    "type": "response.function_call_arguments.delta",
                    "item_id": item_id,
                    "output_index": index,
                    "delta": arguments,
                }),
            );
            sse_string(
                &mut output,
                "response.function_call_arguments.done",
                json!({
                    "type": "response.function_call_arguments.done",
                    "item_id": item_id,
                    "output_index": index,
                    "arguments": arguments,
                }),
            );
        } else if item_type == "reasoning" {
            let parts = item
                .get("content")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for part in &parts {
                let text = part.get("text").and_then(Value::as_str).unwrap_or("");
                for piece in char_chunks(text, CHUNK_CHARS) {
                    sse_string(
                        &mut output,
                        "response.reasoning_text.delta",
                        json!({
                            "type": "response.reasoning_text.delta",
                            "item_id": item_id,
                            "output_index": index,
                            "content_index": 0,
                            "delta": piece,
                        }),
                    );
                }
            }
        }

        sse_string(
            &mut output,
            "response.output_item.done",
            json!({
                "type": "response.output_item.done",
                "output_index": index,
                "item": item,
            }),
        );
    }

    sse_string(
        &mut output,
        "response.completed",
        json!({"type": "response.completed", "response": resp}),
    );
    Ok(output.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sse_data_events(raw: &[u8]) -> Vec<(String, Option<Value>)> {
        let text = String::from_utf8_lossy(raw);
        let mut events = Vec::new();
        let mut event_name = String::new();
        for line in text.lines() {
            if let Some(name) = line.strip_prefix("event: ") {
                event_name = name.to_string();
            } else if let Some(data) = line.strip_prefix("data: ") {
                if data == "[DONE]" {
                    events.push(("[DONE]".to_string(), None));
                } else {
                    events.push((
                        event_name.clone(),
                        Some(serde_json::from_str(data).expect("valid JSON event")),
                    ));
                }
            }
        }
        events
    }

    #[test]
    fn chat_stream_matches_buffered_completion() {
        let chat = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "hello",
                    "reasoning_content": "thinking"
                },
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 2, "completion_tokens": 3, "total_tokens": 5}
        });
        let sse = chat_sse(&chat, "ai-proxy/deepseek-v4.1-flash-jb").expect("sse");
        let events = sse_data_events(&sse);
        assert_eq!(events.last().unwrap().0, "[DONE]");
        let chunks: Vec<&Value> = events
            .iter()
            .filter_map(|(_, value)| value.as_ref())
            .collect();
        assert_eq!(chunks[0]["choices"][0]["delta"]["role"], "assistant");
        assert_eq!(
            chunks[1]["choices"][0]["delta"]["reasoning_content"],
            "thinking"
        );
        assert_eq!(chunks[2]["choices"][0]["delta"]["content"], "hello");
        let last = chunks.last().unwrap();
        assert_eq!(last["choices"][0]["finish_reason"], "stop");
        assert_eq!(last["usage"]["total_tokens"], 5);
        assert_eq!(last["model"], "ai-proxy/deepseek-v4.1-flash-jb");
    }

    #[test]
    fn responses_stream_emits_standard_events() {
        let resp = json!({
            "id": "resp_1",
            "object": "response",
            "status": "completed",
            "model": "ai-proxy/deepseek-v4.1-flash-jb",
            "output": [{
                "id": "msg_1",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "hello", "annotations": []}]
            }],
            "usage": {"input_tokens": 1, "output_tokens": 1}
        });
        let sse = responses_sse(&resp).expect("sse");
        let events = sse_data_events(&sse);
        let names: Vec<&str> = events.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names[0], "response.created");
        assert_eq!(names[1], "response.in_progress");
        assert!(names.contains(&"response.output_text.delta"));
        assert_eq!(*names.last().unwrap(), "response.completed");
        let completed = events.last().unwrap().1.as_ref().unwrap();
        assert_eq!(completed["response"]["status"], "completed");
    }
}
