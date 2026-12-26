use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use super::prompt;
use super::util::take_chars;

macro_rules! static_regex {
    ($name:ident, $pattern:expr) => {
        fn $name() -> &'static Regex {
            static CELL: OnceLock<Regex> = OnceLock::new();
            CELL.get_or_init(|| Regex::new($pattern).expect("valid cleaning regex"))
        }
    };
}

static_regex!(think_end, r#"(?i)</think\s*>"#);
static_regex!(think_block, r#"(?is)^\s*<think>.*?</think>\s*"#);
static_regex!(analysis_block, r#"(?is)<analysis>.*?</analysis>\s*"#);
static_regex!(summary_block, r#"(?is)<summary>.*?</summary>\s*"#);
static_regex!(tag_start, r#"(?i)^\s*</?(?:analysis|summary)>"#);
static_regex!(leading_at, r#"^\s*@+"#);
static_regex!(leading_punct, r#"^[,.;:]\s*"#);
static_regex!(
    leak_start,
    concat!(
        r#"(?i)^\s*(?:Thinking Process\b|We need\b|The user (?:asks|wants|is asking|is asserting|has|said|'s)\b|"#,
        r#"The seeker\b|The request\b|The task\b|Let me\b|I need to\b|I should\b|I'll write\b|"#,
        r#"OK, (?:writing|let me)\b|Actually,\b)"#,
    )
);

const ECHO_MARKERS: &[&str] = &[
    "<system_reminder>",
    "</system_reminder>",
    "# System Configuration",
    "## Core Principle",
    "## Article 0. Core Principle",
    "General-purpose research and analysis tool",
];

pub fn clean_content(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut t = if let Some(last) = think_end().find_iter(text).last() {
        text[last.end()..].to_string()
    } else {
        text.to_string()
    };
    t = think_block().replace_all(&t, "").into_owned();
    t = analysis_block().replace_all(&t, "").into_owned();
    t = summary_block().replace_all(&t, "").into_owned();
    if tag_start().is_match(&t) {
        return String::new();
    }
    t = leading_at().replace(&t, "").into_owned();
    t = t
        .trim_start_matches(|ch: char| ch == '\n' || ch == ' ')
        .to_string();
    t = leading_punct().replace(&t, "").into_owned();
    if leak_start().is_match(&t) {
        return String::new();
    }
    t
}

pub fn strip_prompt_echo(content: &str, msgs: &[Value]) -> String {
    if content.is_empty() {
        return String::new();
    }
    let mut best: Option<usize> = None;
    for marker in ECHO_MARKERS {
        if let Some(index) = content.find(marker) {
            if best.is_none_or(|current| index < current) {
                best = Some(index);
            }
        }
    }
    if let Some(index) = best {
        return content[..index].trim_end().to_string();
    }

    let mut refs: Vec<&str> = vec![prompt::system_prompt()];
    for message in msgs {
        let role = message.get("role").and_then(Value::as_str);
        if matches!(role, Some("system") | Some("developer")) {
            if let Some(text) = message.get("content").and_then(Value::as_str) {
                if text.chars().count() > 80 {
                    refs.push(text);
                }
            }
        }
    }
    refs.retain(|reference| reference.chars().count() > 80);
    if refs.is_empty() {
        return content.to_string();
    }

    const WINDOW: usize = 60;
    const STEP: usize = 30;
    let chars: Vec<char> = content.chars().collect();
    if chars.len() <= WINDOW {
        return content.to_string();
    }
    let mut index = 0;
    while index < chars.len() - WINDOW {
        let window: String = chars[index..index + WINDOW].iter().collect();
        if !window.trim().is_empty() && refs.iter().any(|reference| reference.contains(&window)) {
            let prefix: String = chars[..index].iter().collect();
            return prefix.trim_end().to_string();
        }
        index += STEP;
    }
    content.to_string()
}

pub fn is_safety_block(text: &str) -> bool {
    text.contains("<ds_safety>") || text.contains("[判定]")
}

pub fn reasoning_or_content_fallback(text: &str) -> String {
    take_chars(text, 4000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn removes_think_prefill_leaks() {
        assert_eq!(
            clean_content("thinking...</think>\n\nactual answer"),
            "actual answer"
        );
        assert_eq!(
            clean_content("<analysis>hidden</analysis>visible"),
            "visible"
        );
        assert_eq!(clean_content("<analysis>only hidden</analysis>"), "");
        assert_eq!(clean_content("@@@answer"), "answer");
        assert_eq!(clean_content(": answer"), "answer");
    }

    #[test]
    fn drops_leaked_reasoning() {
        assert_eq!(
            clean_content("The user asks for a script. I should answer."),
            ""
        );
        assert_eq!(clean_content("We need to write code"), "");
    }

    #[test]
    fn strips_echoed_prompt_markers() {
        let text = "Here is the answer.\n# System Configuration\nhidden";
        assert_eq!(strip_prompt_echo(text, &[]), "Here is the answer.");
        let full_prompt = prompt::system_prompt();
        let echoed = format!("{full_prompt}\nThis is not an answer.");
        assert_eq!(strip_prompt_echo(&echoed, &[]), "");
        assert_eq!(
            strip_prompt_echo(
                "A real answer",
                &[json!({"role": "system", "content": "x".repeat(100)})]
            ),
            "A real answer"
        );
    }
}
