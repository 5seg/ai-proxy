use std::time::{SystemTime, UNIX_EPOCH};

use data_encoding::HEXLOWER;
use serde_json::Value;

/// Byte index of the `max`-th character, or the end of the string.
pub fn byte_index_chars(text: &str, max: usize) -> usize {
    text.char_indices()
        .nth(max)
        .map(|(index, _)| index)
        .unwrap_or(text.len())
}

pub fn truncate_chars(text: &str, max: usize) -> &str {
    &text[..byte_index_chars(text, max)]
}

pub fn take_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

pub fn suffix_chars(text: &str, max: usize) -> &str {
    let count = text.chars().count();
    if count <= max {
        return text;
    }
    let skip = count - max;
    let index = text
        .char_indices()
        .nth(skip)
        .map(|(index, _)| index)
        .unwrap_or(0);
    &text[index..]
}

pub fn char_chunks(text: &str, size: usize) -> Vec<&str> {
    if text.is_empty() || size == 0 {
        return Vec::new();
    }
    let mut chunks = Vec::new();
    let mut start = 0;
    let mut count = 0;
    for (index, _) in text.char_indices() {
        if count == size {
            chunks.push(&text[start..index]);
            start = index;
            count = 0;
        }
        count += 1;
    }
    if start < text.len() {
        chunks.push(&text[start..]);
    }
    chunks
}

pub fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

pub fn now_secs() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

pub fn random_hex(len: usize) -> String {
    let byte_len = len.div_ceil(2);
    let mut bytes = vec![0u8; byte_len];
    if getrandom::fill(&mut bytes).is_err() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let seed = format!("{}:{nanos}", std::process::id());
        let digest = blake3::hash(seed.as_bytes());
        return HEXLOWER.encode(digest.as_bytes())[..len].to_string();
    }
    HEXLOWER.encode(&bytes)[..len].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn char_helpers_respect_unicode_boundaries() {
        assert_eq!(truncate_chars("あいうえお", 3), "あいう");
        assert_eq!(take_chars("あいうえお", 2), "あい");
        assert_eq!(suffix_chars("あいうえお", 2), "えお");
        assert_eq!(char_chunks("あいうえお", 2), vec!["あい", "うえ", "お"]);
    }

    #[test]
    fn random_hex_has_requested_length() {
        let id = random_hex(20);
        assert_eq!(id.len(), 20);
        assert!(id.chars().all(|ch| ch.is_ascii_hexdigit()));
    }
}
