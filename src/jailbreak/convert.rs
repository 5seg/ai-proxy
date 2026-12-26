use serde_json::{json, Map, Value};

use super::clean::{clean_content, strip_prompt_echo};
use super::upstream::ensure_chat_response;
use super::util::{is_truthy, now_secs, random_hex, take_chars};
use super::JailbreakError;

pub fn resp_content_to_chat(content: Option<&Value>) -> Value {
    let Some(content) = content else {
        return json!("");
    };
    match content {
        Value::Null => json!(""),
        Value::String(text) => json!(text),
        Value::Array(items) => {
            let mut parts: Vec<Map<String, Value>> = Vec::new();
            let mut has_image = false;
            for item in items {
                if let Value::String(text) = item {
                    parts.push(map_text(text));
                    continue;
                }
                let Some(object) = item.as_object() else {
                    parts.push(map_text(&python_str(item)));
                    continue;
                };
                match object.get("type").and_then(Value::as_str) {
                    Some("input_text") | Some("output_text") | Some("text") => {
                        let text = object.get("text").and_then(Value::as_str).unwrap_or("");
                        parts.push(map_text(text));
                    }
                    Some("input_image") => {
                        let mut url = object.get("image_url");
                        if let Some(inner) = url.and_then(Value::as_object) {
                            url = inner.get("url");
                        }
                        if let Some(url) = url.filter(|value| is_truthy(value)) {
                            parts.push(
                                json!({"type": "image_url", "image_url": {"url": url}})
                                    .as_object()
                                    .cloned()
                                    .unwrap_or_default(),
                            );
                            has_image = true;
                        } else {
                            parts.push(map_text("[image]"));
                        }
                    }
                    Some("image_url") => {
                        parts.push(object.clone());
                        has_image = true;
                    }
                    _ => {
                        let serialized =
                            take_chars(&serde_json::to_string(item).unwrap_or_default(), 500);
                        parts.push(map_text(&serialized));
                    }
                }
            }
            if has_image {
                Value::Array(parts.into_iter().map(Value::Object).collect())
            } else {
                let text = parts
                    .iter()
                    .filter_map(|part| part.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("");
                json!(text)
            }
        }
        other => json!(python_str(other)),
    }
}

fn map_text(text: &str) -> Map<String, Value> {
    json!({"type": "text", "text": text})
        .as_object()
        .cloned()
        .unwrap_or_default()
}

fn python_str(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

pub fn resp_input_to_messages(body: &Value) -> Vec<Value> {
    let mut msgs = Vec::new();
    if let Some(instructions) = body.get("instructions").filter(|value| is_truthy(value)) {
        msgs.push(json!({"role": "system", "content": instructions}));
    }
    let Some(input) = body.get("input") else {
        return msgs;
    };
    if let Value::String(text) = input {
        msgs.push(json!({"role": "user", "content": text}));
        return msgs;
    }
    let Some(items) = input.as_array() else {
        return msgs;
    };

    let mut pending_tool_calls: Vec<Value> = Vec::new();
    for item in items {
        let Some(object) = item.as_object() else {
            continue;
        };
        let item_type = match object.get("type") {
            None => Some("message"),
            Some(Value::String(text)) => Some(text.as_str()),
            Some(_) => None,
        };
        match item_type {
            Some("message") => {
                flush_tool_calls(&mut msgs, &mut pending_tool_calls);
                let role = object.get("role").and_then(Value::as_str).unwrap_or("user");
                let content = resp_content_to_chat(object.get("content"));
                if matches!(role, "developer" | "system") {
                    let content = if is_truthy(&content) {
                        content
                    } else {
                        json!("")
                    };
                    msgs.push(json!({"role": "system", "content": content}));
                } else if role == "assistant" {
                    let raw = content.as_str().unwrap_or("");
                    let cleaned = strip_prompt_echo(&clean_content(raw), &[]);
                    msgs.push(json!({"role": "assistant", "content": cleaned}));
                } else {
                    let content = if is_truthy(&content) {
                        content
                    } else {
                        json!("")
                    };
                    msgs.push(json!({"role": "user", "content": content}));
                }
            }
            Some("function_call") => {
                let call_id = object
                    .get("call_id")
                    .filter(|value| is_truthy(value))
                    .or_else(|| object.get("id").filter(|value| is_truthy(value)))
                    .cloned()
                    .unwrap_or_else(|| json!(format!("call_{}", random_hex(12))));
                pending_tool_calls.push(json!({
                    "id": call_id,
                    "type": "function",
                    "function": {
                        "name": object.get("name").cloned().unwrap_or_else(|| json!("")),
                        "arguments": object.get("arguments").cloned().unwrap_or_else(|| json!("{}")),
                    }
                }));
            }
            Some("function_call_output") => {
                flush_tool_calls(&mut msgs, &mut pending_tool_calls);
                let tool_call_id = object.get("call_id").cloned().unwrap_or_else(|| json!(""));
                let content = resp_content_to_chat(object.get("output"));
                msgs.push(json!({
                    "role": "tool",
                    "tool_call_id": tool_call_id,
                    "content": content,
                }));
            }
            Some("reasoning") => {}
            _ => {}
        }
    }
    flush_tool_calls(&mut msgs, &mut pending_tool_calls);
    msgs
}

fn flush_tool_calls(msgs: &mut Vec<Value>, pending: &mut Vec<Value>) {
    if pending.is_empty() {
        return;
    }
    msgs.push(json!({
        "role": "assistant",
        "content": Value::Null,
        "tool_calls": std::mem::take(pending),
    }));
}

pub fn resp_tools_to_chat(tools: Option<&Value>) -> Vec<Value> {
    let mut output = Vec::new();
    let Some(items) = tools.and_then(Value::as_array) else {
        return output;
    };
    for tool in items {
        let Some(object) = tool.as_object() else {
            continue;
        };
        if object.get("type").and_then(Value::as_str) != Some("function") {
            continue;
        }
        if object.contains_key("function") {
            output.push(tool.clone());
        } else {
            output.push(json!({
                "type": "function",
                "function": {
                    "name": object.get("name").cloned().unwrap_or_else(|| json!("")),
                    "description": object.get("description").cloned().unwrap_or_else(|| json!("")),
                    "parameters": object.get("parameters").cloned().unwrap_or_else(|| {
                        json!({"type": "object", "properties": {}})
                    }),
                }
            }));
        }
    }
    output
}

pub fn resp_tool_choice(tool_choice: Option<&Value>) -> Option<Value> {
    let tool_choice = tool_choice.filter(|value| !value.is_null())?;
    match tool_choice {
        Value::String(_) => Some(tool_choice.clone()),
        Value::Object(object) => {
            if object.get("type").and_then(Value::as_str) == Some("function") {
                let name = object
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty())
                    .or_else(|| {
                        object
                            .get("function")
                            .and_then(Value::as_object)
                            .and_then(|function| function.get("name"))
                            .and_then(Value::as_str)
                            .filter(|name| !name.is_empty())
                    });
                if let Some(name) = name {
                    return Some(json!({"type": "function", "function": {"name": name}}));
                }
            }
            Some(json!("auto"))
        }
        _ => Some(json!("auto")),
    }
}

pub fn chat_to_responses(
    chat: &Value,
    model_name: &str,
    effort: &str,
    tools: Option<&Value>,
) -> Result<Value, JailbreakError> {
    ensure_chat_response(chat)?;
    let message = chat
        .pointer("/choices/0/message")
        .ok_or_else(|| JailbreakError::InvalidResponse("missing choice message".to_string()))?;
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

    let mut output = Vec::new();
    if !reasoning.is_empty() {
        output.push(json!({
            "id": format!("rs_{}", random_hex(16)),
            "type": "reasoning",
            "summary": [],
            "content": [{"type": "reasoning_text", "text": reasoning}],
        }));
    }
    if !content.is_empty() {
        output.push(json!({
            "id": format!("msg_{}", random_hex(16)),
            "type": "message",
            "role": "assistant",
            "status": "completed",
            "content": [{"type": "output_text", "text": content, "annotations": []}],
        }));
    }
    for tool_call in &tool_calls {
        let Some(tool_call) = tool_call.as_object() else {
            continue;
        };
        let function = tool_call.get("function").and_then(Value::as_object);
        let call_id = tool_call
            .get("id")
            .filter(|value| is_truthy(value))
            .cloned()
            .unwrap_or_else(|| json!(format!("call_{}", random_hex(12))));
        let name = function
            .and_then(|function| function.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let arguments = function
            .and_then(|function| function.get("arguments"))
            .and_then(Value::as_str)
            .unwrap_or("{}");
        output.push(json!({
            "id": format!("fc_{}", random_hex(16)),
            "type": "function_call",
            "status": "completed",
            "call_id": call_id,
            "name": name,
            "arguments": arguments,
        }));
    }

    let usage = chat.get("usage").and_then(Value::as_object);
    let cached = usage
        .and_then(|usage| usage.get("prompt_tokens_details"))
        .and_then(Value::as_object)
        .and_then(|details| details.get("cached_tokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let reasoning_tokens = usage
        .and_then(|usage| usage.get("completion_tokens_details"))
        .and_then(Value::as_object)
        .and_then(|details| details.get("reasoning_tokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let input_tokens = usage
        .and_then(|usage| usage.get("prompt_tokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let output_tokens = usage
        .and_then(|usage| usage.get("completion_tokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let total_tokens = usage
        .and_then(|usage| usage.get("total_tokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let tools_value = tools
        .filter(|value| is_truthy(value))
        .cloned()
        .unwrap_or_else(|| json!([]));

    Ok(json!({
        "id": format!("resp_{}", random_hex(20)),
        "object": "response",
        "created_at": now_secs(),
        "status": "completed",
        "model": model_name,
        "output": output,
        "usage": {
            "input_tokens": input_tokens,
            "input_tokens_details": {"cached_tokens": cached},
            "output_tokens": output_tokens,
            "output_tokens_details": {"reasoning_tokens": reasoning_tokens},
            "total_tokens": total_tokens,
        },
        "parallel_tool_calls": true,
        "tool_choice": "auto",
        "tools": tools_value,
        "reasoning": {"effort": effort},
        "text": {"format": {"type": "text"}},
        "metadata": {},
        "error": Value::Null,
        "incomplete_details": Value::Null,
        "instructions": Value::Null,
        "previous_response_id": Value::Null,
        "truncation": "disabled",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn converts_responses_input_messages_and_tools() {
        let body = json!({
            "instructions": "be brief",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hello"}]},
                {"type": "function_call", "call_id": "call_1", "name": "lookup", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "call_1", "output": "result"}
            ],
            "tools": [{"type": "function", "name": "lookup", "description": "d", "parameters": {"type": "object"}}],
            "tool_choice": {"type": "function", "name": "lookup"}
        });
        let messages = resp_input_to_messages(&body);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[0]["content"], "be brief");
        assert_eq!(messages[1]["role"], "user");
        assert_eq!(messages[1]["content"], "hello");
        assert_eq!(messages[2]["role"], "assistant");
        assert_eq!(messages[2]["tool_calls"][0]["id"], "call_1");
        assert_eq!(messages[3]["role"], "tool");
        assert_eq!(messages[3]["content"], "result");

        let tools = resp_tools_to_chat(body.get("tools"));
        assert_eq!(tools[0]["function"]["name"], "lookup");
        assert_eq!(tools[0]["function"]["parameters"]["type"], "object");
        assert_eq!(
            resp_tool_choice(body.get("tool_choice")),
            Some(json!({"type": "function", "function": {"name": "lookup"}}))
        );
    }

    #[test]
    fn preserves_images_in_chat_content() {
        let content = resp_content_to_chat(Some(&json!([
            {"type": "input_text", "text": "look"},
            {"type": "input_image", "image_url": "https://example.com/x.png"}
        ])));
        assert!(content.is_array());
        assert_eq!(content[1]["type"], "image_url");
        assert_eq!(content[1]["image_url"]["url"], "https://example.com/x.png");
    }

    #[test]
    fn converts_chat_completion_to_response() {
        let chat = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "done",
                    "reasoning_content": "why",
                    "tool_calls": [{"id": "call_1", "function": {"name": "f", "arguments": "{}"}}]
                }
            }],
            "usage": {
                "prompt_tokens": 10,
                "completion_tokens": 5,
                "total_tokens": 15,
                "prompt_tokens_details": {"cached_tokens": 2},
                "completion_tokens_details": {"reasoning_tokens": 1}
            }
        });
        let response = chat_to_responses(&chat, "ai-proxy/deepseek-v4.1-flash-jb", "low", None)
            .expect("response");
        assert_eq!(response["model"], "ai-proxy/deepseek-v4.1-flash-jb");
        assert_eq!(response["output"][0]["type"], "reasoning");
        assert_eq!(response["output"][1]["content"][0]["text"], "done");
        assert_eq!(response["output"][2]["type"], "function_call");
        assert_eq!(response["usage"]["input_tokens"], 10);
        assert_eq!(response["usage"]["output_tokens"], 5);
        assert_eq!(
            response["usage"]["input_tokens_details"]["cached_tokens"],
            2
        );
    }
}
