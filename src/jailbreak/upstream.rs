use std::collections::BTreeMap;

use reqwest::header::{ACCEPT, CONTENT_TYPE, USER_AGENT};
use serde_json::{json, Map, Value};

use super::util::{is_truthy, now_secs, truncate_chars};
use super::{
    JailbreakError, DEFAULT_MAX_TOKENS, DEFAULT_REASONING_EFFORT, DEFAULT_TEMPERATURE,
    REASONING_FIELD,
};

pub struct Upstream<'a> {
    client: &'a reqwest::Client,
    base_url: &'a str,
    api_key: &'a str,
    model: &'a str,
    session: &'a str,
    user_agent: &'a str,
}

impl<'a> Upstream<'a> {
    pub fn new(
        client: &'a reqwest::Client,
        base_url: &'a str,
        api_key: &'a str,
        model: &'a str,
        session: &'a str,
        user_agent: &'a str,
    ) -> Self {
        Self {
            client,
            base_url,
            api_key,
            model,
            session,
            user_agent,
        }
    }

    pub async fn chat(
        &self,
        messages: &[Value],
        tools: Option<&Value>,
        tool_choice: Option<&Value>,
        effort: Option<&str>,
        max_tokens: Option<i64>,
        temperature: Option<f64>,
    ) -> Result<Value, JailbreakError> {
        let mut payload = Map::new();
        payload.insert("model".to_string(), json!(self.model));
        payload.insert("messages".to_string(), Value::Array(messages.to_vec()));
        payload.insert(
            "max_tokens".to_string(),
            json!(max_tokens.unwrap_or(DEFAULT_MAX_TOKENS)),
        );
        payload.insert(
            "temperature".to_string(),
            json!(temperature.unwrap_or(DEFAULT_TEMPERATURE)),
        );
        let reasoning_effort = effort.unwrap_or(DEFAULT_REASONING_EFFORT);
        payload.insert(
            REASONING_FIELD.to_string(),
            Value::String(reasoning_effort.to_string()),
        );
        if let Some(tools) = tools.filter(|value| is_truthy(value)) {
            payload.insert("tools".to_string(), tools.clone());
        }
        if let Some(tool_choice) = tool_choice.filter(|value| !value.is_null()) {
            payload.insert("tool_choice".to_string(), tool_choice.clone());
        }

        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let response = self
            .client
            .post(&url)
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "application/json")
            .header(USER_AGENT, self.user_agent)
            .header("x-opencode-session", self.session)
            .bearer_auth(self.api_key)
            .body(serde_json::to_vec(&Value::Object(payload)).unwrap_or_default())
            .send()
            .await
            .map_err(|err| JailbreakError::Upstream {
                status: None,
                message: format!("upstream request failed: {err}"),
            })?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            tracing::warn!(
                status = status.as_u16(),
                body = %truncate_chars(&body, 500),
                "jailbreak upstream request returned an error"
            );
            let message = if body.trim().is_empty() {
                format!("upstream returned {}", status.as_u16())
            } else {
                truncate_chars(&body, 1000).to_string()
            };
            return Err(JailbreakError::Upstream {
                status: Some(status.as_u16()),
                message,
            });
        }

        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let raw = response
            .text()
            .await
            .map_err(|err| JailbreakError::Upstream {
                status: None,
                message: format!("failed to read upstream response: {err}"),
            })?;
        let value = if content_type.contains("text/event-stream")
            || raw.trim_start().starts_with("data:")
        {
            parse_sse_to_chat(&raw, self.model)
        } else {
            serde_json::from_str::<Value>(&raw).map_err(|err| {
                JailbreakError::InvalidResponse(format!("invalid upstream JSON: {err}"))
            })?
        };
        ensure_chat_response(&value)?;
        Ok(value)
    }
}

pub fn ensure_chat_response(data: &Value) -> Result<(), JailbreakError> {
    let valid = data
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .map(Value::is_object)
        .unwrap_or(false);
    if valid {
        Ok(())
    } else {
        Err(JailbreakError::InvalidResponse(
            "upstream response has no choices[0].message".to_string(),
        ))
    }
}

fn parse_sse_to_chat(raw: &str, fallback_model: &str) -> Value {
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut tool_calls: BTreeMap<i64, Value> = BTreeMap::new();
    let mut finish: Option<Value> = None;
    let mut usage: Option<Value> = None;
    let mut id: Option<Value> = None;
    let mut model: Option<Value> = None;
    let mut created: Option<Value> = None;

    for line in raw.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("data:") else {
            continue;
        };
        let data = rest.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        let Some(object) = value.as_object() else {
            continue;
        };

        fill_if_empty(&mut id, object.get("id"));
        fill_if_empty(&mut model, object.get("model"));
        fill_if_empty(&mut created, object.get("created"));
        if let Some(next_usage) = object.get("usage").filter(|value| is_truthy(value)) {
            usage = Some(next_usage.clone());
        }

        if let Some(choices) = object.get("choices").and_then(Value::as_array) {
            for choice in choices {
                let delta = choice.get("delta").and_then(Value::as_object);
                if let Some(delta) = delta {
                    if let Some(text) = delta
                        .get("content")
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty())
                    {
                        content.push_str(text);
                    }
                    if let Some(text) = delta
                        .get("reasoning_content")
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty())
                    {
                        reasoning.push_str(text);
                    }
                    if let Some(chunks) = delta.get("tool_calls").and_then(Value::as_array) {
                        for chunk in chunks {
                            let index = chunk.get("index").and_then(Value::as_i64).unwrap_or(0);
                            let entry = tool_calls.entry(index).or_insert_with(|| {
                                json!({
                                    "id": Value::Null,
                                    "type": "function",
                                    "function": {"name": "", "arguments": ""}
                                })
                            });
                            if let Some(call_id) = chunk.get("id").filter(|value| is_truthy(value))
                            {
                                if let Some(entry) = entry.as_object_mut() {
                                    entry.insert("id".to_string(), call_id.clone());
                                }
                            }
                            if let Some(function) = chunk.get("function").and_then(Value::as_object)
                            {
                                if let Some(name) = function
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .filter(|text| !text.is_empty())
                                {
                                    append_function_field(entry, "name", name);
                                }
                                if let Some(arguments) = function
                                    .get("arguments")
                                    .and_then(Value::as_str)
                                    .filter(|text| !text.is_empty())
                                {
                                    append_function_field(entry, "arguments", arguments);
                                }
                            }
                        }
                    }
                }
                if let Some(reason) = choice.get("finish_reason").filter(|value| is_truthy(value)) {
                    finish = Some(reason.clone());
                }
            }
        }
    }

    let mut message = Map::new();
    message.insert("role".to_string(), json!("assistant"));
    message.insert("content".to_string(), Value::String(content));
    if !reasoning.is_empty() {
        message.insert("reasoning_content".to_string(), Value::String(reasoning));
    }
    if !tool_calls.is_empty() {
        message.insert(
            "tool_calls".to_string(),
            Value::Array(tool_calls.into_values().collect()),
        );
    }

    json!({
        "id": id.filter(|value| is_truthy(value)).unwrap_or_else(|| json!("chatcmpl-sse")),
        "object": "chat.completion",
        "created": created.filter(|value| is_truthy(value)).unwrap_or_else(|| json!(now_secs())),
        "model": model.filter(|value| is_truthy(value)).unwrap_or_else(|| json!(fallback_model)),
        "choices": [{
            "index": 0,
            "message": Value::Object(message),
            "finish_reason": finish.filter(|value| is_truthy(value)).unwrap_or_else(|| json!("stop")),
        }],
        "usage": usage.unwrap_or_else(|| json!({})),
    })
}

fn fill_if_empty(slot: &mut Option<Value>, candidate: Option<&Value>) {
    if slot.as_ref().map(is_truthy).unwrap_or(false) {
        return;
    }
    if let Some(candidate) = candidate.filter(|value| is_truthy(value)) {
        *slot = Some(candidate.clone());
    }
}

fn append_function_field(entry: &mut Value, field: &str, text: &str) {
    let Some(function) = entry.get_mut("function").and_then(Value::as_object_mut) else {
        return;
    };
    let current = function
        .get(field)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    function.insert(field.to_string(), Value::String(format!("{current}{text}")));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sse_only_upstream_into_chat_completion() {
        let raw = concat!(
            "data: {\"id\":\"chatcmpl-1\",\"model\":\"deepseek-v4.1-flash\",\"created\":42,",
            "\"choices\":[{\"delta\":{\"reasoning_content\":\"think\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"hel\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"lo\",\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",",
            "\"function\":{\"name\":\"ls\",\"arguments\":\"{\\\"a\\\":\"}}]},\"finish_reason\":\"tool_calls\"}],",
            "\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":4}}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,",
            "\"function\":{\"arguments\":\"1}\"}}]}}]}\n\n",
            "data: [DONE]\n\n",
        );
        let value = parse_sse_to_chat(raw, "fallback");
        assert_eq!(value["id"], "chatcmpl-1");
        assert_eq!(value["model"], "deepseek-v4.1-flash");
        assert_eq!(value["choices"][0]["message"]["content"], "hello");
        assert_eq!(value["choices"][0]["message"]["reasoning_content"], "think");
        assert_eq!(value["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(
            value["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"],
            "{\"a\":1}"
        );
    }

    #[test]
    fn rejects_response_without_message() {
        assert!(ensure_chat_response(&json!({"choices": []})).is_err());
        assert!(ensure_chat_response(&json!({"choices": [{"message": {}}]})).is_ok());
    }
}
