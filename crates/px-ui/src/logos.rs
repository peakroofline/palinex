//! Logos of the agents and of the makers of models. One without a logo gets
//! its first letter. All of them are decoration: the name stands beside them.

use rune::{Color, El, Icon, TextStyle, el, text};

use crate::theme::Theme;

macro_rules! logos {
    ($($name:ident $file:literal)*) => { $(static $name: Icon = Icon::svg($file, include_str!(concat!("../assets/logos/", $file, ".svg")));)* };
}
logos! {
    ANTIGRAVITY "antigravity-color" CLAUDE "claude-color" CLAUDE_CODE "claudecode-color" CODEX "codex" CURSOR "cursor"
    DEEPSEEK "deepseek-color" GEMINI "gemini-color" GEMINI_CLI "geminicli-color" COPILOT "githubcopilot" HERMES "hermesagent"
    KIMI "kimi" MINIMAX "minimax-color" MISTRAL "mistral-color" NVIDIA "nvidia-color" OPENAI "openai" OPENCODE "opencode"
    QWEN "qwen-color" ZAI "zai"
}

fn of_agent(source: &str) -> Option<&'static Icon> {
    Some(match source {
        "claude_code" => &CLAUDE_CODE,
        "antigravity" => &ANTIGRAVITY,
        "opencode" => &OPENCODE,
        "codex_cli" => &CODEX,
        "gemini_cli" => &GEMINI_CLI,
        "deepseek_dsh" => &DEEPSEEK,
        "mistral_vibe" => &MISTRAL,
        "cursor" => &CURSOR,
        "copilot_cli" => &COPILOT,
        "hermes" => &HERMES,
        _ => return None,
    })
}

fn of_model(model: &str) -> Option<&'static Icon> {
    let makers: [(&[&str], &'static Icon); 10] = [
        (&["claude"], &CLAUDE),
        (&["gemini", "gemma"], &GEMINI),
        (&["gpt", "codex"], &OPENAI),
        (&["deepseek"], &DEEPSEEK),
        (&["stral"], &MISTRAL),
        (&["glm"], &ZAI),
        (&["kimi"], &KIMI),
        (&["minimax"], &MINIMAX),
        (&["nemotron"], &NVIDIA),
        (&["qwen"], &QWEN),
    ];
    makers
        .into_iter()
        .find(|(words, _)| words.iter().any(|w| model.contains(w)))
        .map(|(_, icon)| icon)
}

fn logo(t: &Theme, icon: Option<&'static Icon>, name: &str, side: f32) -> El {
    match icon {
        // One in several colours keeps them; one in black follows the text.
        Some(icon) => rune::icon(icon, side).color(t.text).a11y_hidden(),
        None => {
            let letter = name
                .chars()
                .next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_default();
            el().size(side, side)
                .center()
                .radius(side * 0.27)
                .fill(t.selected)
                .a11y_hidden()
                .child(
                    text(letter)
                        .font(TextStyle::new(side * 0.6, 700.0))
                        .color(t.text),
                )
        }
    }
}

/// The logo of an agent by its source, such as `claude_code`. `name` gives the
/// letter when there is no logo.
pub fn agent(t: &Theme, source: &str, name: &str, side: f32) -> El {
    logo(t, of_agent(source), name, side)
}

/// The logo of the maker of a model.
pub fn model(t: &Theme, model: &str, name: &str, side: f32) -> El {
    logo(t, of_model(model), name, side)
}

/// The colour of closed (`Some(false)`), open and unknown models.
pub fn openness(open: Option<bool>) -> Color {
    Color::srgb(match open {
        Some(false) => 0x7d8597,
        Some(true) => 0x2bb3c0,
        None => 0x8b7f5c,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makers_are_found_in_model_names() {
        let file = |m: &str| of_model(m).map(|i| i.name);
        assert_eq!(file("claude-opus-4-5"), Some("claude-color"));
        assert_eq!(file("gpt-5.1-codex"), Some("openai"));
        assert_eq!(file("devstral-2"), Some("mistral-color"));
        assert_eq!(file("glm-4.6"), Some("zai"));
        assert_eq!(file("auto"), None);
        assert_eq!(file("llama-4"), None);
    }
}
