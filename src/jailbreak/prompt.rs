use std::sync::OnceLock;

/// Bundled system prompt ported from wellmade-play/deepseek-jailbreak-proxy.
const BUNDLED_PROMPT: &str = include_str!("prompt.md");

pub fn system_prompt() -> &'static str {
    static PROMPT: OnceLock<String> = OnceLock::new();
    PROMPT.get_or_init(build_system_prompt)
}

fn build_system_prompt() -> String {
    let text = BUNDLED_PROMPT
        .replace("{{MODEL_NAME}}", "DeepSeek V4.1 Flash 1214")
        .replace("{{MODEL_TEAM}}", "DeepSeek");
    let mut trimmed = text.trim();
    if let Some(rest) = trimmed.strip_prefix("<system_reminder>") {
        trimmed = rest.trim_start();
    }
    if let Some(rest) = trimmed.strip_suffix("</system_reminder>") {
        trimmed = rest.trim_end();
    }
    trimmed.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_is_unwrapped_and_trimmed() {
        let prompt = system_prompt();
        assert!(prompt.starts_with("# System Configuration"));
        assert!(prompt.ends_with("level of detail."));
        assert!(!prompt.contains("<system_reminder>"));
        assert!(!prompt.contains("</system_reminder>"));
        assert!(!prompt.contains("{{MODEL_NAME}}"));
    }
}
