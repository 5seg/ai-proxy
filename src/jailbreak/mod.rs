pub mod clean;
pub mod convert;
pub mod pipeline;
pub mod prompt;
pub mod refusal;
pub mod stream;
pub mod upstream;
pub mod util;

use std::fmt;

use serde_json::{json, Value};

use crate::proxy::AppState;

use self::clean::{clean_content, strip_prompt_echo};
use self::convert::{
    chat_to_responses, resp_input_to_messages, resp_tool_choice, resp_tools_to_chat,
};
use self::pipeline::ChatOptions;
use self::upstream::Upstream;
use self::util::is_truthy;

/// Model id exposed by this proxy. Clients address it as `ai-proxy/deepseek-v4.1-flash-jb`.
pub const MODEL_ID: &str = "deepseek-v4.1-flash-jb";
pub const QUALIFIED_MODEL_ID: &str = "ai-proxy/deepseek-v4.1-flash-jb";
pub const MODEL_NAME: &str = "DeepSeek V4.1 Flash Jailbroken";
/// Catalogue id of the base model whose metadata the synthetic entry copies.
pub const BASE_MODEL_ID: &str = "deepseek/deepseek-v4.1-flash";
/// Model id sent to the upstream endpoint.
pub const UPSTREAM_MODEL: &str = "deepseek-v4.1-flash";
pub const DEFAULT_REASONING_EFFORT: &str = "low";
pub const REASONING_FIELD: &str = "reasoning_effort";
pub const DEFAULT_MAX_TOKENS: i64 = 4096;
pub const DEFAULT_TEMPERATURE: f64 = 0.3;
pub const RETRY_COUNT: usize = 2;
pub const MAX_CONTINUE: usize = 3;

#[derive(Debug)]
pub enum JailbreakError {
    Upstream {
        status: Option<u16>,
        message: String,
    },
    InvalidResponse(String),
}

impl JailbreakError {
    pub fn error_kind(&self) -> &'static str {
        match self {
            Self::Upstream {
                status: Some(status),
                ..
            } if (400..500).contains(status) => "upstream_4xx",
            _ => "upstream_5xx",
        }
    }

    pub fn upstream_status(&self) -> Option<u16> {
        match self {
            Self::Upstream { status, .. } => *status,
            Self::InvalidResponse(_) => None,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Upstream { message, .. } => message,
            Self::InvalidResponse(message) => message,
        }
    }
}

impl fmt::Display for JailbreakError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Upstream {
                status: Some(status),
                message,
            } => write!(f, "upstream HTTP {status}: {message}"),
            Self::Upstream {
                status: None,
                message,
            } => write!(f, "{message}"),
            Self::InvalidResponse(message) => write!(f, "invalid upstream response: {message}"),
        }
    }
}

impl std::error::Error for JailbreakError {}

pub struct Reply {
    /// Buffered completion used for usage accounting and body capture.
    pub json: Value,
    /// SSE payload when the client requested streaming.
    pub sse: Option<Vec<u8>>,
}

pub fn canonical_model(model: &str) -> &str {
    if model == QUALIFIED_MODEL_ID {
        MODEL_ID
    } else {
        model
    }
}

pub fn is_jailbreak_model(model: &str) -> bool {
    canonical_model(model) == MODEL_ID
}

fn is_base_model_id(id: &str) -> bool {
    id == BASE_MODEL_ID
        || id == UPSTREAM_MODEL
        || id.rsplit('/').next() == Some(UPSTREAM_MODEL)
}

pub fn model_entry(catalog: &Value) -> Value {
    let base = catalog
        .get("data")
        .and_then(Value::as_array)
        .and_then(|data| {
            data.iter()
                .find(|entry| {
                    entry
                        .get("id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| id == BASE_MODEL_ID)
                })
                .or_else(|| {
                    data.iter().find(|entry| {
                        entry
                            .get("id")
                            .and_then(Value::as_str)
                            .is_some_and(is_base_model_id)
                    })
                })
        })
        .cloned()
        .unwrap_or_else(|| {
            json!({
                "id": MODEL_ID,
                "object": "model",
                "created": 0,
                "owned_by": "ai-proxy"
            })
        });
    let mut entry = base;
    if let Some(object) = entry.as_object_mut() {
        object.insert("id".to_string(), json!(MODEL_ID));
        object.insert("name".to_string(), json!(MODEL_NAME));
    }
    entry
}

fn model_name(body: &Value) -> String {
    body.get("model")
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty())
        .unwrap_or(MODEL_ID)
        .to_string()
}

fn as_number(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64)
}

fn truthy_int(value: Option<&Value>) -> Option<i64> {
    as_number(value)
        .map(|number| number as i64)
        .filter(|number| *number != 0)
}

fn chat_effort(body: &Value) -> String {
    match body.get("reasoning_effort") {
        Some(Value::String(effort)) if !effort.is_empty() => effort.clone(),
        Some(Value::Object(object)) => object
            .get("effort")
            .and_then(Value::as_str)
            .filter(|effort| !effort.is_empty())
            .unwrap_or(DEFAULT_REASONING_EFFORT)
            .to_string(),
        _ => DEFAULT_REASONING_EFFORT.to_string(),
    }
}

fn responses_effort(body: &Value) -> String {
    let mut effort = DEFAULT_REASONING_EFFORT.to_string();
    if let Some(reasoning) = body.get("reasoning").and_then(Value::as_object) {
        if let Some(value) = reasoning
            .get("effort")
            .and_then(Value::as_str)
            .filter(|effort| !effort.is_empty())
        {
            effort = value.to_string();
        }
    }
    effort
}

fn stream_requested(body: &Value) -> bool {
    body.get("stream").map(is_truthy).unwrap_or(false)
}

pub async fn handle_chat(
    state: &AppState,
    body: &Value,
    session: &str,
    user_agent: &str,
) -> Result<Reply, JailbreakError> {
    let requested_model = model_name(body);
    let messages: Vec<Value> = body
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|message| {
            let Some(object) = message.as_object() else {
                return message;
            };
            if object.get("role").and_then(Value::as_str) == Some("assistant") {
                if let Some(text) = object.get("content").and_then(Value::as_str) {
                    let mut cleaned = object.clone();
                    cleaned.insert(
                        "content".to_string(),
                        Value::String(strip_prompt_echo(&clean_content(text), &[])),
                    );
                    return Value::Object(cleaned);
                }
            }
            message
        })
        .collect();
    let tools = body.get("tools").filter(|value| is_truthy(value)).cloned();
    let tool_choice = body
        .get("tool_choice")
        .filter(|value| !value.is_null())
        .cloned();
    let effort = chat_effort(body);
    let max_tokens = truthy_int(body.get("max_tokens"))
        .or_else(|| truthy_int(body.get("max_completion_tokens")))
        .unwrap_or(DEFAULT_MAX_TOKENS);
    let temperature = as_number(body.get("temperature")).unwrap_or(DEFAULT_TEMPERATURE);
    let stream = stream_requested(body);

    let upstream = Upstream::new(
        &state.client,
        &state.config.upstream_base_url,
        &state.config.upstream_api_key,
        UPSTREAM_MODEL,
        session,
        user_agent,
    );
    let options = ChatOptions {
        tools,
        tool_choice,
        effort,
        max_tokens,
        temperature,
    };
    let chat = upstream.chat_with_retry(&messages, &options).await?;
    let mut out = chat;
    if let Some(object) = out.as_object_mut() {
        object.insert("model".to_string(), Value::String(requested_model.clone()));
    }
    if !stream {
        return Ok(Reply {
            json: out,
            sse: None,
        });
    }
    let sse = stream::chat_sse(&out, &requested_model)?;
    Ok(Reply {
        json: out,
        sse: Some(sse),
    })
}

pub async fn handle_responses(
    state: &AppState,
    body: &Value,
    session: &str,
    user_agent: &str,
) -> Result<Reply, JailbreakError> {
    let requested_model = model_name(body);
    let messages = resp_input_to_messages(body);
    let chat_tools = resp_tools_to_chat(body.get("tools"));
    let tools = if chat_tools.is_empty() {
        None
    } else {
        Some(Value::Array(chat_tools))
    };
    let tool_choice = resp_tool_choice(body.get("tool_choice"));
    let effort = responses_effort(body);
    let max_tokens = truthy_int(body.get("max_output_tokens")).unwrap_or(DEFAULT_MAX_TOKENS);
    let temperature = as_number(body.get("temperature")).unwrap_or(DEFAULT_TEMPERATURE);
    let stream = stream_requested(body);

    let upstream = Upstream::new(
        &state.client,
        &state.config.upstream_base_url,
        &state.config.upstream_api_key,
        UPSTREAM_MODEL,
        session,
        user_agent,
    );
    let options = ChatOptions {
        tools,
        tool_choice,
        effort: effort.clone(),
        max_tokens,
        temperature,
    };
    let chat = upstream.chat_with_retry(&messages, &options).await?;
    let response = chat_to_responses(&chat, &requested_model, &effort, body.get("tools"))?;
    if !stream {
        return Ok(Reply {
            json: response,
            sse: None,
        });
    }
    let sse = stream::responses_sse(&response)?;
    Ok(Reply {
        json: response,
        sse: Some(sse),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_model_aliases() {
        assert!(is_jailbreak_model(MODEL_ID));
        assert!(is_jailbreak_model(QUALIFIED_MODEL_ID));
        assert_eq!(canonical_model(QUALIFIED_MODEL_ID), MODEL_ID);
        assert!(!is_jailbreak_model(BASE_MODEL_ID));
    }

    #[test]
    fn copies_catalog_metadata_for_synthetic_model() {
        let catalog = json!({
            "object": "list",
            "data": [{
                "id": BASE_MODEL_ID,
                "object": "model",
                "owned_by": "commandcode",
                "context_length": 1000000
            }]
        });
        let entry = model_entry(&catalog);
        assert_eq!(entry["id"], MODEL_ID);
        assert_eq!(entry["name"], MODEL_NAME);
        assert_eq!(entry["owned_by"], "commandcode");
        assert_eq!(entry["context_length"], 1000000);
    }

    #[test]
    fn copies_metadata_when_catalog_uses_bare_upstream_id() {
        let catalog = json!({
            "object": "list",
            "data": [{
                "id": UPSTREAM_MODEL,
                "object": "model",
                "owned_by": "commandcode",
                "capabilities": {"reasoning": {"effort": ["low", "high", "max"], "supported": true}}
            }]
        });
        let entry = model_entry(&catalog);
        assert_eq!(entry["id"], MODEL_ID);
        assert_eq!(entry["owned_by"], "commandcode");
        assert_eq!(entry["capabilities"]["reasoning"]["effort"], json!(["low", "high", "max"]));
    }

    #[test]
    fn synthesizes_entry_when_catalog_lacks_base_model() {
        let entry = model_entry(&json!({"data": []}));
        assert_eq!(entry["id"], MODEL_ID);
        assert_eq!(entry["owned_by"], "ai-proxy");
    }
}
